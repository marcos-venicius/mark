//! mark -- open a Markdown file in a window and render it.

// Windows builds for the GUI subsystem. A console application cannot hand its
// console back the way the fork in `detach` does, and it flashes a console
// window up when a document is opened from Explorer; a GUI one does neither.
// The attribute is ignored on every other target. What it costs is a process
// with no console at all, which is what `attach_console` is for.
#![windows_subsystem = "windows"]

mod base64;
mod clipboard;
mod protocol;
mod render;
mod tabs;
mod watcher;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use wry::{DragDropEvent, WebView, WebViewBuilder};

use render::Renderer;
use tabs::{Closed, Opening, Placement, Scope, Tab, Tabs};
use watcher::FileWatcher;

const BANNER: &str = "mark -- a Markdown viewer";

/// The command line, as a terminal sees it. The shortcuts are not part of it:
/// they live in `SHORTCUTS`, because the window has to show the same list.
const INVOCATION: &str = "\
Usage:
  mark <file>       Open a Markdown file in a window
  mark              Open an empty window and choose a file there
  mark --help       Show this message
  mark --version    Show the version

Options:
  -f, --foreground  Keep hold of the terminal instead of detaching from it
";

/// Every shortcut, written down once. `usage` lays them out for a terminal and
/// `help_html` for the window, so one added here reaches both -- and the window
/// is the only help most readers on Windows will ever see, where a document
/// opened from Explorer never passes a prompt.
///
/// The keys are read a token at a time, `or` joining two ways of doing the same
/// thing. Whatever is written here has to survive both a monospaced column and a
/// row of `<kbd>` boxes.
const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl +/-/0", "Zoom in, out, reset"),
    ("Ctrl scroll", "Zoom"),
    ("/ or Ctrl F", "Find in page"),
    ("Enter or Shift Enter", "Next, previous match"),
    ("t", "Toggle the table of contents"),
    ("z", "Widen the document to the window"),
    ("d", "Cycle through the themes"),
    ("Shift D", "Go back to following the system"),
    ("Alt Left/Right", "Go back and forward between documents"),
    ("Home or End", "Top, bottom"),
    ("Ctrl T", "Open a new tab"),
    ("Ctrl W", "Close the tab"),
    ("Ctrl Tab or Ctrl Shift Tab", "Next, previous tab"),
    ("Ctrl click", "Open a link in a tab of its own"),
    ("Ctrl O", "Open a file"),
    ("Ctrl Shift O", "Show the file in its folder"),
    ("Ctrl P", "Print, or save as PDF"),
    ("Ctrl Shift P", "Copy the file's full path"),
    ("Ctrl R", "Reload from disk"),
    ("Ctrl U", "Show the Markdown source, or the page again"),
    ("Ctrl Shift C", "Copy the whole Markdown source"),
    ("? or F1", "Show this help"),
    ("Esc", "Dismiss, or close the document"),
    ("Ctrl Q", "Quit"),
];

/// What the window is called with nothing in it. `title_for` is "name -- mark",
/// and with no name there is nothing for the dash to join.
const NO_DOCUMENT_TITLE: &str = "mark";

/// What a tab with no document in it is called in the strip, where a tab with
/// nothing written on it would be a gap between two others.
const NO_DOCUMENT_TAB: &str = "New tab";

/// What a window opens at when nothing is remembered, in logical pixels.
const DEFAULT_SIZE: (f64, f64) = (1100.0, 820.0);

/// Smaller than this and the bar no longer fits across the top. A remembered
/// size below it is not something the reader chose so much as something that
/// went wrong.
const MIN_SIZE: (f64, f64) = (480.0, 360.0);

/// How long the window waits hidden for the page before it is shown anyway.
/// Generous on purpose: the net is for a page that will never answer, and a
/// page that answers after it finds the window already on screen, where its
/// remembered size is let go rather than jumped to. A cold start of the
/// webview on a slow machine should still come in first.
const REVEAL_ANYWAY: Duration = Duration::from_secs(5);

/// File types `mark` opens itself. Anything else is handed to the desktop.
const MARKDOWN_EXTENSIONS: &[&str] = &["md", "markdown", "mdown", "mkd", "mkdn", "mdx", "txt"];

/// Things that happen off the event loop and need the webview to react.
#[derive(Debug)]
enum UserEvent {
    /// The page finished loading and is ready to be filled in. It brings back
    /// the size the window was left at last time, when it kept one.
    Ready(Option<Geometry>),
    /// Show the window whether the page has answered or not -- the net under
    /// `Ready`, sent once `REVEAL_ANYWAY` has passed.
    Reveal,
    /// The open file changed on disk.
    Changed,
    /// A link was activated. True when the reader asked for it in a tab of
    /// its own, behind the one on screen.
    Open(String, bool),
    /// A new, empty tab, shown. It carries how far down the reader was in the
    /// tab it covers, as the two below do: only the page can measure that, and
    /// it is gone once the page has been replaced.
    NewTab(f64),
    /// Bring the tab at this place in the strip on screen.
    SelectTab(usize, f64),
    /// Close tabs, counted from the one at this place in the strip: itself,
    /// or the ones the tab's menu named.
    CloseTabs(usize, Scope),
    /// A tab dragged from one place in the strip to another.
    MoveTab(usize, usize),
    Back,
    Forward,
    Reload,
    /// The reader asked for a paper copy, or for the PDF the print dialog can
    /// write instead.
    Print,
    /// Esc with nothing left to dismiss: put the document away.
    Close,
    /// The empty state's second button -- the document Esc just closed.
    Reopen,
    /// Ask the desktop for a file to open.
    Pick,
    /// Show the document on screen in the desktop's file manager.
    ShowFolder,
    /// A file is over the window, or has stopped being. The page draws the
    /// highlight; only Rust is told about the drag at all.
    Dragging(bool),
    /// A file was dropped on the window.
    Dropped(PathBuf),
    /// A diagram the page drew as a PNG, in base64, for Rust to put on the
    /// clipboard. Only where `clipboard::COPIED_BY` says so.
    CopyPicture(String),
    /// Another program took the clipboard over from the picture copied here.
    PictureReleased,
    Quit,
}

fn main() {
    if let Err(error) = run() {
        print_err(&format!("mark: {error:#}\n"));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Some(Invocation { path, foreground }) = parse_args()? else {
        return Ok(());
    };

    if !foreground {
        detach();
    }

    // With no document there is nothing for a relative URL to be relative to
    // yet; the first one opened sets this again.
    let doc_dir: render::DocDir = Arc::new(Mutex::new(
        path.as_deref()
            .map_or_else(|| PathBuf::from("."), parent_of),
    ));
    let renderer = Renderer::new(doc_dir.clone());
    let shell = build_shell();

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(
            path.as_deref()
                .map_or_else(|| NO_DOCUMENT_TITLE.to_string(), title_for),
        )
        .with_inner_size(LogicalSize::new(DEFAULT_SIZE.0, DEFAULT_SIZE.1))
        // Hidden until the page says what size it remembers. See `App::reveal`.
        .with_visible(false)
        .build(&event_loop)
        .context("could not open a window")?;

    let webview = build_webview(&window, doc_dir.clone(), shell, proxy.clone())?;

    let mut app = App {
        tabs: Tabs::new(path),
        doc_dir,
        renderer,
        webview: Some(webview),
        window,
        watcher: None,
        answered: false,
        pictures: clipboard::Pictures::new(),
        lingering: false,
    };
    app.rewatch(&proxy);

    // The net under the page's `ready`. A page that never answers -- a script
    // that fails to load, a policy that refuses it -- would otherwise leave a
    // process running with no window, and so with no Ctrl Q to end it. The
    // thread starts after `detach`, which is the order the fork needs.
    let late = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(REVEAL_ANYWAY);
        let _ = late.send_event(UserEvent::Reveal);
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(UserEvent::Quit) => {
                if app.quit() {
                    *control_flow = ControlFlow::Exit;
                }
            }

            // The last thing a window closed with a picture on the clipboard
            // was waiting for. See `App::quit`.
            Event::UserEvent(UserEvent::PictureReleased) => {
                if app.lingering {
                    *control_flow = ControlFlow::Exit;
                }
            }

            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => app.remember_window(),

            Event::UserEvent(UserEvent::CopyPicture(png)) => app.copy_picture(&png, &proxy),

            Event::UserEvent(UserEvent::Ready(geometry)) => app.ready(geometry),
            Event::UserEvent(UserEvent::Reveal) => app.reveal(None),
            Event::UserEvent(UserEvent::Changed) => app.show(Placement::Keep),
            Event::UserEvent(UserEvent::Reload) => app.show(Placement::Keep),
            Event::UserEvent(UserEvent::Print) => app.print(),

            Event::UserEvent(UserEvent::Open(href, aside)) => app.open(&href, aside, &proxy),
            Event::UserEvent(UserEvent::NewTab(left_at)) => app.new_tab(left_at, &proxy),
            Event::UserEvent(UserEvent::SelectTab(index, left_at)) => {
                app.select_tab(index, left_at, &proxy)
            }
            Event::UserEvent(UserEvent::CloseTabs(index, scope)) => {
                app.close_tabs(index, scope, &proxy)
            }
            Event::UserEvent(UserEvent::MoveTab(from, to)) => app.move_tab(from, to),
            Event::UserEvent(UserEvent::Back) => app.step(-1, &proxy),
            Event::UserEvent(UserEvent::Forward) => app.step(1, &proxy),

            Event::UserEvent(UserEvent::Close) => app.close(&proxy),
            Event::UserEvent(UserEvent::Reopen) => app.reopen(&proxy),
            Event::UserEvent(UserEvent::Pick) => app.pick(&proxy),
            Event::UserEvent(UserEvent::ShowFolder) => app.show_folder(),
            Event::UserEvent(UserEvent::Dragging(over)) => app.dragging(over),
            Event::UserEvent(UserEvent::Dropped(path)) => {
                app.open_file(path, &proxy)
            }

            _ => {}
        }
    });
}

/// What the command line asked for, or `None` when the run was only a question.
struct Invocation {
    /// The file to open, or `None` for a window that starts empty.
    path: Option<PathBuf>,
    foreground: bool,
}

fn parse_args() -> Result<Option<Invocation>> {
    let mut file: Option<OsString> = None;
    let mut foreground = false;

    for argument in std::env::args_os().skip(1) {
        match argument.to_str() {
            Some("-h" | "--help") => {
                print_out(&usage());
                return Ok(None);
            }
            Some("-V" | "--version") => {
                print_out(&format!("mark {}\n", env!("CARGO_PKG_VERSION")));
                return Ok(None);
            }
            Some("-f" | "--foreground") => foreground = true,
            Some(flag) if flag.starts_with('-') && flag != "-" => {
                bail!("unknown option '{flag}' (try --help)");
            }
            _ if file.is_some() => bail!("expected exactly one file (try --help)"),
            _ => file = Some(argument),
        }
    }

    // Being called with no file is not a mistake any more: the window opens on
    // the empty state, where a file can be chosen or dropped. That is also what
    // the desktop entry passes, since `Exec=mark %f` has nothing to substitute
    // when `mark` is launched from a menu rather than from a file manager.
    //
    // A file that is named and is not there is still an error. Opening an empty
    // window on a typo would say nothing at all about what went wrong.
    let path = match file {
        Some(file) => {
            let path = absolute(Path::new(&file));
            if !path.is_file() {
                bail!("'{}' is not a file", path.display());
            }
            Some(path)
        }
        None => None,
    };
    Ok(Some(Invocation { path, foreground }))
}

/// Hand the terminal back to the shell and keep running.
///
/// This happens after the arguments are checked, so a bad path is still reported
/// where the person typing can see it, and before anything starts a thread or
/// touches GTK -- forking past either of those leaves the child holding locks
/// that nobody will ever release.
///
/// stderr stays attached when it is a terminal, so a window that fails to open
/// after the prompt came back still says why. When it is anything else it is
/// closed: a detached process holding a pipe open blocks whoever is reading it,
/// which would hang `mark file | cat` and every command substitution. Use
/// `--foreground` to keep the whole thing wired up.
#[cfg(unix)]
fn detach() {
    // SAFETY: single-threaded at this point, and the child does nothing between
    // the fork and exec-less continuation that is not async-signal-safe.
    unsafe {
        match libc::fork() {
            // Out of processes, or not permitted. Staying in the foreground is a
            // better outcome than refusing to open the file.
            -1 => return,
            0 => {}
            // The parent's only remaining job is to release the shell. _exit
            // skips the atexit handlers and buffer flushes the child now owns.
            _ => libc::_exit(0),
        }

        // Leave the terminal's session so closing it does not take us with it.
        libc::setsid();

        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if devnull >= 0 {
            libc::dup2(devnull, libc::STDIN_FILENO);
            libc::dup2(devnull, libc::STDOUT_FILENO);
            if libc::isatty(libc::STDERR_FILENO) != 1 {
                libc::dup2(devnull, libc::STDERR_FILENO);
            }
            if devnull > libc::STDERR_FILENO {
                libc::close(devnull);
            }
        }
    }
}

/// There is nothing to detach from: a GUI-subsystem process never held a console
/// in the first place, so the prompt was never taken away. See the attribute at
/// the top of this file, and `attach_console` for the other half of the bargain.
#[cfg(not(unix))]
fn detach() {}

/// Everything `mark` says for itself goes through these two, because on Windows
/// there may be no terminal to say it to until one is asked for.
///
/// The write is `print!`'s job everywhere else, but `print!` panics when there is
/// nowhere to write -- which on Windows is an ordinary situation, a document
/// opened from Explorer with nothing redirected. A viewer that aborts over an
/// unread `--version` would be a poor trade for a message nobody can see, so the
/// error is dropped instead.
fn print_out(text: &str) {
    attach_console();
    let _ = std::io::stdout().write_all(text.as_bytes());
}

fn print_err(text: &str) {
    attach_console();
    let _ = std::io::stderr().write_all(text.as_bytes());
}

/// Borrow the console of whoever launched us, for as long as it takes to print.
///
/// A GUI-subsystem process starts without one, so `--help`, `--version` and a
/// bad argument would otherwise be written to handles that do not exist. The
/// standard slots have to be filled in by hand as well: they are inherited from
/// the parent, and a program with no console inherits nothing.
///
/// Only the paths that print and then exit call this. Staying attached for the
/// life of the window would tie the document to that terminal -- closing the
/// terminal would send the window a close event, which is the thing detaching
/// exists to prevent.
#[cfg(windows)]
fn attach_console() {
    use std::ptr;
    use windows_sys::core::w;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    // SAFETY: plain Win32 calls. The only pointers handed over are the two wide
    // string literals, which are static, and a null where the call accepts one.

    // Fails when there is no console to attach to -- opened from Explorer, say.
    // Nothing can be done about that and nothing needs to be: the loop below
    // still has the redirected case to deal with.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };

    // `mark --version > version.txt` inherits a real handle for stdout from the
    // shell, redirection being the shell's job and not the subsystem's.
    // Overwriting it would put the text on the console and leave the file empty,
    // so only the empty slots are filled in.
    for (slot, device) in [
        (STD_INPUT_HANDLE, w!("CONIN$")),
        (STD_OUTPUT_HANDLE, w!("CONOUT$")),
        (STD_ERROR_HANDLE, w!("CONOUT$")),
    ] {
        let inherited = unsafe { GetStdHandle(slot) };
        if !inherited.is_null() && inherited != INVALID_HANDLE_VALUE {
            continue;
        }

        // Both console devices are opened for reading and writing, which is what
        // they expect however the handle is used afterwards. Without a console
        // this fails, and the slot is left as it was: empty, and printing to it
        // goes nowhere rather than anywhere wrong.
        let opened = unsafe {
            CreateFileW(
                device,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if opened != INVALID_HANDLE_VALUE {
            // Only fails on a slot that is not one of the three, and those are
            // the three literals above.
            let _ = unsafe { SetStdHandle(slot, opened) };
        }
    }
}

/// Everywhere else the streams are already wired up -- inherited from the shell,
/// or pointed at /dev/null by `detach`.
#[cfg(not(windows))]
fn attach_console() {}

/// The window's size as the page keeps it between runs, in logical pixels, so
/// that a window last used on a screen with another scale comes back the same
/// size to the eye.
///
/// It lives in the page's `localStorage` beside the theme rather than in a file
/// of mark's own: the webview keeps that store already, and mark writes nothing
/// itself. What that costs is that Rust hears of it only once the page has
/// loaded, which is why the window starts hidden -- see `App::reveal`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    width: f64,
    height: f64,
    maximized: bool,
}

impl Geometry {
    /// Whatever the page sent, or `None` when it is not a size at all. Storage
    /// is the reader's to edit and an older version's to have written, so
    /// nothing in it is taken to be well-formed.
    fn from_json(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            width: value.get("width")?.as_f64()?,
            height: value.get("height")?.as_f64()?,
            maximized: value
                .get("maximized")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// Kept to something that fits on the screen the window is about to open
    /// on. The one it was left on may have been a larger monitor that has since
    /// been unplugged, and a window bigger than its screen has the bar and its
    /// own edges out of reach. The floor wins over the screen, should a screen
    /// ever be smaller than the floor: a window too big is still a window.
    fn clamped(self, screen: Option<(f64, f64)>) -> Self {
        let (widest, tallest) = screen.unwrap_or((f64::MAX, f64::MAX));
        Self {
            width: self.width.min(widest).max(MIN_SIZE.0),
            height: self.height.min(tallest).max(MIN_SIZE.1),
            ..self
        }
    }
}

struct App {
    /// Every document the window holds, and which one is on screen. Each tab
    /// keeps a history of its own; see tabs.rs.
    tabs: Tabs,
    doc_dir: render::DocDir,
    renderer: Renderer,
    /// `None` once the window has closed with a picture still on the
    /// clipboard: the webview is most of what the process holds, and nothing
    /// it would draw can be seen any more. See `quit`.
    webview: Option<WebView>,
    window: Window,
    watcher: Option<FileWatcher>,
    /// True once the page has sent `ready`. Before that there is no page to
    /// tell anything to -- and nothing it was keeping has been read back yet,
    /// which a resize reported too early would overwrite.
    answered: bool,
    /// Diagrams copied as pictures, held on the clipboard from here where the
    /// clipboard would otherwise forget them. See clipboard.rs.
    pictures: clipboard::Pictures,
    /// True once the window has closed and the process stays on only to serve
    /// a picture it put on the clipboard.
    lingering: bool,
}

impl App {
    /// The document on screen, or `None` in the empty state.
    fn current(&self) -> Option<&Path> {
        self.tabs.active().current()
    }

    /// The tab strip: a name and a path for every tab, in order. The page
    /// draws it and never works any of it out, the same as the rest of the bar.
    /// The id is what the page files a tab's own view under -- see `Tab::id`.
    fn strip(&self) -> serde_json::Value {
        self.tabs
            .iter()
            .map(|tab| match tab.current() {
                Some(path) => serde_json::json!({
                    "id": tab.id(),
                    "name": file_name(path),
                    "path": path.display().to_string(),
                }),
                None => serde_json::json!({
                    "id": tab.id(),
                    "name": NO_DOCUMENT_TAB,
                    "path": "",
                }),
            })
            .collect()
    }

    /// Draw the strip again and nothing else, for the changes that leave the
    /// document on screen exactly as it is: a tab opened or closed behind it.
    /// Sending the document again would be right as well, and would redraw
    /// every diagram in it for a change the reader cannot see there.
    fn restrip(&self) {
        self.script(&format!(
            "window.__mark.setTabs({}, {})",
            self.strip(),
            self.tabs.active_index(),
        ));
    }

    /// Read the current file, render it, and hand the result to the page.
    ///
    /// The empty state goes down this same call rather than one of its own. The
    /// bar and the document have to change together -- see the comment on
    /// `state` below -- and closing a document changes both.
    fn show(&self, placement: Placement) {
        // The file as it is on disk, for the source view and the button that
        // copies it. It rides in the same call as the page it was rendered into,
        // so a save can never leave the two showing different versions. None
        // where there is no file to show, or the file could not be read.
        let tab = self.tabs.active();
        let (body, mut state, source) = match self.current() {
            // The bar's half of the same call. It rides along with the document
            // rather than going down a channel of its own: both change together
            // every time, and one message cannot arrive before the other.
            Some(path) => {
                let (body, source) = match std::fs::read_to_string(path) {
                    Ok(text) => (self.renderer.render(&text), Some(text)),
                    Err(error) => (error_page(path, &error), None),
                };
                let state = serde_json::json!({
                    "name": file_name(path),
                    "path": path.display().to_string(),
                    "back": tab.can_go_back(),
                    "forward": tab.can_go_forward(),
                    "empty": false,
                    "reopen": serde_json::Value::Null,
                });
                (body, state, source)
            }
            // Nothing on screen, and nothing in the bar that acts on a document.
            // Only Rust knows which file was just closed, so the label of the
            // button offering it back travels with the rest of the state.
            None => {
                let state = serde_json::json!({
                    "name": "",
                    "path": "",
                    "back": false,
                    "forward": false,
                    "empty": true,
                    "reopen": tab.last().map(|path| {
                        serde_json::json!({
                            "name": file_name(path),
                            "path": path.display().to_string(),
                        })
                    }),
                });
                (String::new(), state, None)
            }
        };

        // The strip is part of the bar, and goes down with it for the same
        // reason: which tab is marked and which document is drawn change
        // together.
        state["tabs"] = self.strip();
        state["active"] = self.tabs.active_index().into();

        let keep_scroll = matches!(placement, Placement::Keep);
        let (fragment, offset) = match placement {
            Placement::Fragment(fragment) => (fragment.into(), serde_json::Value::Null),
            Placement::Offset(offset) => (serde_json::Value::Null, offset.into()),
            Placement::Keep | Placement::Top => {
                (serde_json::Value::Null, serde_json::Value::Null)
            }
        };
        let script = format!(
            "window.__mark.setContent({}, {}, {}, {}, {}, {})",
            serde_json::Value::from(body),
            serde_json::Value::from(keep_scroll),
            state,
            fragment,
            serde_json::Value::from(source),
            offset,
        );
        self.script(&script);
    }

    /// Hand the rendered page to the platform's print dialog.
    ///
    /// There is no PDF writer here and there does not need to be: both dialogs
    /// already have one. GTK offers "Print to File", which writes PDF, and the
    /// WebView2 preview offers "Save as PDF". What the document looks like on
    /// the way out is the `@media print` block in the stylesheet.
    ///
    /// The error is dropped because there is nothing useful to do with it. The
    /// window has already been drawn, so a failure here means the desktop has no
    /// print system to offer, and saying so on a stderr that was closed at
    /// startup would not reach anyone.
    fn print(&self) {
        // The keys still fire with the empty state on screen, where the bar's
        // own button is disabled. A blank sheet is not what anyone asked for.
        if self.current().is_none() {
            return;
        }
        if let Some(webview) = &self.webview {
            let _ = webview.print();
        }
    }

    /// Run something in the page, while there is a page to run it in. There is
    /// not once the window has closed with a picture on the clipboard, and
    /// nothing is left then that needs telling.
    fn script(&self, script: &str) {
        if let Some(webview) = &self.webview {
            let _ = webview.evaluate_script(script);
        }
    }

    /// Close the window, and say whether the process should end with it.
    ///
    /// Not while a picture copied from here is still on the clipboard: on
    /// Wayland it would go with the process, and a paste after Ctrl Q would
    /// find nothing -- clipboard.rs says why. Then the window is hidden and the
    /// webview dropped, which is most of what the process holds, and what is
    /// left serves the picture until another program takes the clipboard over
    /// and `PictureReleased` ends it. The same model wl-copy uses.
    ///
    /// Run with --foreground, that is also how long the terminal waits.
    fn quit(&mut self) -> bool {
        if !self.pictures.holding() {
            return true;
        }
        self.lingering = true;
        self.window.set_visible(false);
        self.webview = None;
        self.watcher = None;
        false
    }

    /// A diagram the page drew as a PNG, to go on the clipboard from here. The
    /// page is told how it went, since its button is the one that says so.
    fn copy_picture(&self, encoded: &str, proxy: &EventLoopProxy<UserEvent>) {
        let released = proxy.clone();
        let copied = base64::decode(encoded).is_some_and(|png| {
            self.pictures.put(png, move || {
                let _ = released.send_event(UserEvent::PictureReleased);
            })
        });
        self.script(&format!(
            "window.__mark.pictureCopied({})",
            serde_json::Value::from(copied)
        ));
    }

    /// Follow a link. Markdown opens here; everything else goes to the desktop.
    ///
    /// `aside` is the reader holding Ctrl, or using the middle button: the
    /// document goes into a tab of its own behind this one, as a browser does
    /// it, and what is on screen stays. Only the strip says it happened.
    fn open(&mut self, href: &str, aside: bool, proxy: &EventLoopProxy<UserEvent>) {
        let Some(path) = protocol::path_from_url(href) else {
            let _ = open::that_detached(href);
            return;
        };

        if !is_markdown(&path) {
            let _ = open::that_detached(&path);
            return;
        }

        // A link can name a heading as well as a file. Nothing else that opens
        // a document -- a drop, the chooser, reopening -- has one to name.
        let placement = match protocol::fragment_of(href) {
            Some(fragment) => Placement::Fragment(fragment.to_owned()),
            None => Placement::Top,
        };
        if aside {
            // Already in a tab: that tab is the answer, and a second one on
            // the same document would be two things to keep track of.
            if let Opening::Forward(index) = self.tabs.opening_aside(&path) {
                self.bring_forward(index);
            // The same refusal `open_path` makes, for the same reason. A tab
            // on a file that is not there would be a tab of error page.
            } else if path.is_file() {
                self.tabs.add_behind(Tab::holding(path, placement));
                self.restrip();
            }
            return;
        }
        self.open_path(path, placement, proxy);
    }

    /// Open a file the reader named outright -- in the chooser, or by dropping
    /// it on the window. One that a tab is already showing is that tab brought
    /// forward, not a second copy of it somewhere else.
    ///
    /// A link followed in place does not come through here: it is a step in
    /// this tab's history, the way a browser walks, wherever else the document
    /// may be open.
    fn open_file(&mut self, path: PathBuf, proxy: &EventLoopProxy<UserEvent>) {
        match self.tabs.opening(&path) {
            Opening::Forward(index) => self.bring_forward(index),
            Opening::Fresh => self.open_path(path, Placement::Top, proxy),
        }
    }

    /// Bring a tab on screen when it is Rust that decided to. The page is
    /// asked to do it, as if the tab had been clicked, rather than Rust
    /// switching by itself: leaving a tab records how far down it the reader
    /// was, and only the page can say.
    fn bring_forward(&self, index: usize) {
        self.script(&format!("window.__mark.showTab({index})"));
    }

    /// Put a document on screen, wherever it came from: a link, the file dialog,
    /// or something dropped on the window.
    ///
    /// A link back into the document already open, with a heading on the end,
    /// comes through here too and is read again rather than only scrolled:
    /// one way in for every link, and the file may have changed since anyway.
    fn open_path(
        &mut self,
        path: PathBuf,
        placement: Placement,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        // The file may have gone since it was last seen -- closed a minute ago
        // and deleted, or dropped from a window that has moved on.
        if !path.is_file() {
            return;
        }

        self.tabs.active_mut().visit(path);
        self.navigated(placement, proxy);
    }

    /// Put the document away and show the empty state.
    ///
    /// The history is left alone, so `reopen` has something exact to come back
    /// to -- the entry at the cursor, wherever in the history that is.
    fn close(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        // Esc lands here with nothing left to dismiss, and pressing it again
        // should not be a second event with something to do.
        if self.tabs.active_mut().close() {
            self.navigated(Placement::Top, proxy);
        }
    }

    /// The way back from an Esc nobody meant to press.
    ///
    /// Down the same path as any other open, which is what makes it exact: the
    /// entry at the cursor is the one that was closed, and `Tab::visit` knows
    /// not to treat coming back to it as a new destination.
    fn reopen(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        let tab = self.tabs.active();
        if !tab.is_closed() {
            return;
        }
        let Some(path) = tab.last().map(Path::to_path_buf) else {
            return;
        };
        self.open_path(path, Placement::Top, proxy);
    }

    /// Ask the desktop for a file and open whatever comes back.
    fn pick(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        if let Some(path) = pick_file(&self.window) {
            self.open_file(path, proxy);
        }
    }

    /// Open the folder the document on screen lives in. Nothing with no
    /// document: the button is disabled then, and the key does nothing either.
    fn show_folder(&self) {
        if let Some(path) = self.current() {
            show_in_folder(path);
        }
    }

    /// Tell the page that a file is over the window, or is not any more.
    fn dragging(&self, over: bool) {
        let script = format!(
            "window.__mark.setDragging({})",
            serde_json::Value::from(over)
        );
        self.script(&script);
    }

    /// The page has loaded: show the window, at the size the page kept for it,
    /// and put the document in it.
    fn ready(&mut self, geometry: Option<Geometry>) {
        self.answered = true;
        self.reveal(geometry);
        self.show(Placement::Top);
    }

    /// Show the window, at the size the page remembered when there is one.
    ///
    /// The window is built hidden so that this happens before it is ever on
    /// screen. Resizing one already shown is a jump the reader watches, and on
    /// Wayland the compositor has placed it by then, going by the size it had.
    /// Hidden until now, it also never shows the white of an empty webview
    /// before a dark theme arrives.
    ///
    /// Only the first call does anything. A page that answers after the net in
    /// `run` has shown the window finds it where the reader can already see it,
    /// and moving it then would be the jump this exists to avoid.
    fn reveal(&self, geometry: Option<Geometry>) {
        if self.window.is_visible() {
            return;
        }
        if let Some(geometry) = geometry {
            // A hidden window is on no monitor yet; tao answers with the
            // primary one, which is where a new window opens anyway.
            let screen = self.window.current_monitor().map(|monitor| {
                let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
                (size.width, size.height)
            });
            let geometry = geometry.clamped(screen);
            // The size before the maximising, so that GTK has it to restore to.
            self.window
                .set_inner_size(LogicalSize::new(geometry.width, geometry.height));
            self.window.set_maximized(geometry.maximized);
        }
        self.window.set_visible(true);
    }

    /// Hand the window's size to the page to keep for next time.
    ///
    /// On every resize rather than once on the way out: a script sent while the
    /// process is exiting may never run. The page waits for the resizing to
    /// settle before it writes. It is Rust that measures, not the page's own
    /// `innerWidth`, so that the size is taken in exactly the terms `reveal`
    /// gives it back in -- which is less obvious than it sounds; see
    /// `restorable_size`.
    fn remember_window(&self) {
        // Hidden, the window is still whatever it was built at; minimised, it
        // may report no size at all. Neither is a size anybody chose.
        if !self.answered || !self.window.is_visible() || self.window.is_minimized() {
            return;
        }
        let size = restorable_size(&self.window);
        if size.width < 1.0 || size.height < 1.0 {
            return;
        }
        let script = format!(
            "window.__mark.rememberWindow({})",
            serde_json::json!({
                "width": size.width.round(),
                "height": size.height.round(),
                "maximized": self.window.is_maximized(),
            })
        );
        self.script(&script);
    }

    fn step(&mut self, delta: isize, proxy: &EventLoopProxy<UserEvent>) {
        if self.tabs.active_mut().step(delta) {
            // Back and forward remember a file and nothing more, so they land
            // at its top, whatever heading the link that first led there named.
            self.navigated(Placement::Top, proxy);
        }
    }

    /// A new tab with nothing in it yet, on screen: the empty state, with its
    /// button for choosing a file, is the page a new tab opens on.
    fn new_tab(&mut self, left_at: f64, proxy: &EventLoopProxy<UserEvent>) {
        self.tabs.add_shown(Tab::empty(), left_at);
        self.navigated(Placement::Top, proxy);
    }

    fn select_tab(&mut self, index: usize, left_at: f64, proxy: &EventLoopProxy<UserEvent>) {
        if let Some(placement) = self.tabs.select(index, left_at) {
            self.navigated(placement, proxy);
        }
    }

    /// A tab dragged along the strip. Nothing on screen changes but the strip.
    fn move_tab(&mut self, from: usize, to: usize) {
        self.tabs.reorder(from, to);
        // Drawn again even when nothing moved: the page has already put the
        // tab where it was dropped, and this is what puts it back.
        self.restrip();
    }

    fn close_tabs(&mut self, index: usize, scope: Scope, proxy: &EventLoopProxy<UserEvent>) {
        match self.tabs.close_scope(index, scope) {
            Closed::Nothing => {}
            Closed::Behind => self.restrip(),
            Closed::Shown(placement) => self.navigated(placement, proxy),
            // The window keeps one tab whatever happens, so the last one gives
            // up its document instead -- what Esc does, and as easy to undo.
            // It does not quit: `only_one_key_quits`.
            Closed::Only => self.close(proxy),
        }
    }

    /// The four things that change together when what is on screen changes --
    /// including changing to nothing, which is why closing comes through here
    /// too rather than repeating three of the four somewhere else.
    fn navigated(&mut self, placement: Placement, proxy: &EventLoopProxy<UserEvent>) {
        match self.current().map(Path::to_path_buf) {
            Some(path) => {
                *self.doc_dir.lock().expect("doc dir lock") = parent_of(&path);
                self.window.set_title(&title_for(&path));
            }
            // `doc_dir` is left pointing where it was, deliberately: nothing on
            // an empty page can ask for a file relative to anything, and the
            // next document sets it before anything reads it again.
            None => self.window.set_title(NO_DOCUMENT_TITLE),
        }
        self.rewatch(proxy);
        self.show(placement);
    }

    /// Point the live-reload watcher at whichever file is now open.
    fn rewatch(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        let Some(path) = self.current().map(Path::to_path_buf) else {
            self.watcher = None;
            return;
        };
        let proxy = proxy.clone();
        self.watcher = watcher::watch(&path, move || {
            let _ = proxy.send_event(UserEvent::Changed);
        })
        .ok();
    }
}

fn build_webview(
    window: &Window,
    doc_dir: render::DocDir,
    shell: String,
    proxy: EventLoopProxy<UserEvent>,
) -> Result<WebView> {
    let origin = protocol::url("");
    let dragged = proxy.clone();

    let builder = WebViewBuilder::new()
        .with_custom_protocol("mark".to_string(), move |_id, request| {
            let dir = doc_dir.lock().expect("doc dir lock").clone();
            protocol::serve(&request, &dir, &shell)
        })
        .with_ipc_handler(move |request| {
            if let Some(event) = decode_message(request.body()) {
                let _ = proxy.send_event(event);
            }
        })
        // Dropping is handled here rather than in the page, because this is the
        // only side that is told where the file actually is: a drop caught in
        // HTML gives a File object and no path. It costs the page's own drag
        // events, which wry turns off wherever this handler is installed, so the
        // highlight is driven from Rust too.
        .with_drag_drop_handler(move |event| {
            match event {
                DragDropEvent::Enter { paths, .. } => {
                    let _ = dragged
                        .send_event(UserEvent::Dragging(paths.iter().any(|p| is_markdown(p))));
                }
                DragDropEvent::Leave => {
                    let _ = dragged.send_event(UserEvent::Dragging(false));
                }
                DragDropEvent::Drop { paths, .. } => {
                    let _ = dragged.send_event(UserEvent::Dragging(false));
                    if let Some(path) = paths.into_iter().find(|p| is_markdown(p)) {
                        let _ = dragged.send_event(UserEvent::Dropped(path));
                    }
                }
                // Over, and whatever wry adds later: the highlight is already
                // on, and there is nothing to do until it lands or leaves.
                _ => {}
            }
            // Claim the drop. Left to itself the webview treats it as a
            // navigation and points the window at the file it was given.
            true
        })
        // Every link is handled in Rust, so the webview itself should never leave
        // the page it was given. Anchors stay on the same origin and are allowed.
        .with_navigation_handler(move |url| url.starts_with(&origin))
        .with_url(protocol::url("/"));

    attach(builder, window).context("could not create the webview")
}

/// Put the webview into the window.
///
/// On Unix the generic builder only accepts an X11 window handle, so a session
/// running natively on Wayland is rejected outright. Going through the window's
/// own GTK container works on both.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn attach(builder: WebViewBuilder<'_>, window: &Window) -> wry::Result<WebView> {
    use tao::platform::unix::WindowExtUnix;
    use wry::WebViewBuilderExtUnix;

    // tao gives every window a vertical box to hold its content; packing into it
    // lets the webview follow the window as it resizes.
    match window.default_vbox() {
        Some(vbox) => builder.build_gtk(vbox),
        None => builder.build_gtk(window.gtk_window()),
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
fn attach(builder: WebViewBuilder<'_>, window: &Window) -> wry::Result<WebView> {
    builder.build(window)
}

/// The window's size in the terms `set_inner_size` takes it back in.
///
/// On GTK that is not tao's own `inner_size`. tao reads that one off the
/// configure event, which measures the whole surface -- the shadows GTK draws
/// around a window with client-side decorations included -- while
/// `set_inner_size` asks GTK to resize the content alone. Remembering the one
/// and restoring with the other grew the window by the width of its shadows on
/// every run. GTK's own getter is the exact inverse of the resize tao sends.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn restorable_size(window: &Window) -> LogicalSize<f64> {
    use gtk::prelude::GtkWindowExt;
    use tao::platform::unix::WindowExtUnix;

    let (width, height) = window.gtk_window().size();
    LogicalSize::new(f64::from(width), f64::from(height))
}

/// Everywhere else tao reads and writes the same client area, and its own
/// answer is the right one.
#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
fn restorable_size(window: &Window) -> LogicalSize<f64> {
    window.inner_size().to_logical(window.scale_factor())
}

/// Ask the desktop for a Markdown file.
///
/// Blocking, and deliberately so: the dialog runs a loop of its own and the
/// answer is wanted before anything else happens. Both halves are the system's
/// own dialog rather than anything drawn here -- a file chooser is the one piece
/// of a program that everybody already knows how to use.
///
/// `None` means the reader cancelled, and nothing should change.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn pick_file(window: &Window) -> Option<PathBuf> {
    use gtk::prelude::{FileChooserExt, FileExt, NativeDialogExt};
    use tao::platform::unix::WindowExtUnix;

    // Native rather than GtkFileChooserDialog: where the desktop offers a portal
    // this is the portal's own chooser, which is the one the reader sees in
    // every other application. Where it does not, GTK falls back to its dialog
    // and nothing here changes.
    let dialog = gtk::FileChooserNative::builder()
        .title("Open a Markdown file")
        .action(gtk::FileChooserAction::Open)
        .accept_label("Open")
        .cancel_label("Cancel")
        .modal(true)
        .build();
    dialog.set_transient_for(Some(window.gtk_window()));

    let markdown = gtk::FileFilter::new();
    markdown.set_name(Some("Markdown"));
    for extension in MARKDOWN_EXTENSIONS {
        markdown.add_pattern(&format!("*.{extension}"));
    }
    dialog.add_filter(markdown);

    // The second filter is not a formality. A document written without an
    // extension, or with one nobody thought of, is still a document, and the
    // chooser is the only place the reader can say so.
    let everything = gtk::FileFilter::new();
    everything.set_name(Some("All files"));
    everything.add_pattern("*");
    dialog.add_filter(everything);

    // Runs a nested GTK loop. This is called from inside the tao event loop,
    // which on this platform is that same GTK loop, so nesting is what the
    // toolkit expects rather than something being worked around.
    // Runs a nested GTK loop. This is called from inside the tao event loop,
    // which on this platform is that same GTK loop, so nesting is what the
    // toolkit expects rather than something being worked around. Everything
    // that arrives meanwhile -- a save, an IPC message -- is queued and handed
    // over once the reader has answered.
    let answer = dialog.run();
    let picked = match answer {
        gtk::ResponseType::Accept => dialog.file().and_then(|file| file.path()),
        _ => None,
    };
    // A native dialog is not a widget in the window: GTK holds it until it is
    // told otherwise, and dropping the handle is not telling it.
    dialog.destroy();
    picked
}

/// The same question, asked the way Windows asks it.
///
/// `GetOpenFileNameW` rather than the newer `IFileOpenDialog`: the common dialog
/// is one struct and one call against a library that is already linked, where
/// the COM interface would be a vtable walked by hand for the same picker.
///
/// It pumps this window's messages while it is up, which is the thing to check
/// before blocking here: tao buffers anything that arrives while the callback
/// is running -- `should_buffer` is true precisely because the handler has been
/// taken out for the duration -- and dispatches it afterwards. So nothing
/// re-enters the closure holding the `&mut App` this was called from.
#[cfg(windows)]
fn pick_file(window: &Window) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    // Pairs of "what to call it" and "what to match", each terminated by a NUL,
    // and the whole list terminated by another one.
    let mut filter: Vec<u16> = Vec::new();
    let patterns = MARKDOWN_EXTENSIONS
        .iter()
        .map(|extension| format!("*.{extension}"))
        .collect::<Vec<_>>()
        .join(";");
    for part in [
        format!("Markdown ({patterns})"),
        patterns,
        "All files".into(),
        "*.*".into(),
    ] {
        filter.extend(part.encode_utf16());
        filter.push(0);
    }
    filter.push(0);

    // Not MAX_PATH: the dialog writes the answer in here and truncates to fit,
    // and a document nested a few directories deep under a long user name is
    // past 260 characters more often than it sounds.
    let mut buffer = vec![0u16; 32768];
    let mut options: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    options.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    options.hwndOwner = window.hwnd() as _;
    options.lpstrFilter = filter.as_ptr();
    options.lpstrFile = buffer.as_mut_ptr();
    options.nMaxFile = buffer.len() as u32;
    options.nFilterIndex = 1;
    // FILEMUSTEXIST is the point of asking -- there is nothing to render
    // otherwise. NOCHANGEDIR is the one that is easy to leave out: without it
    // the dialog moves the process's working directory to wherever the reader
    // browsed, and every relative path taken afterwards resolves somewhere new.
    options.Flags =
        OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;

    if unsafe { GetOpenFileNameW(&mut options) } == 0 {
        return None;
    }

    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..end])))
}

/// Everywhere else there is no dialog to ask, and the button that would open one
/// does nothing. Dropping a file on the window still works.
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
fn pick_file(_window: &Window) -> Option<PathBuf> {
    None
}

/// Show a file in the desktop's file manager, selected, in the folder it lives in.
///
/// Selected, and not merely the folder opened: in a directory of forty notes
/// the reader is after this one, and a file manager opened on the folder alone
/// leaves them to find it again by name. On a freedesktop desktop that is
/// `org.freedesktop.FileManager1.ShowItems`, which most file managers answer,
/// Nautilus and Dolphin among them, over the D-Bus connection `gio` -- part of the GTK
/// that `tao` already builds -- has open anyway.
///
/// The call is asynchronous, so a file manager slow to start cannot hold up
/// the window. Where nothing answers, the folder is opened the plain way,
/// through whatever owns directories, with no file picked out. Errors past
/// that are dropped: a button that could not open a file manager has nothing
/// better to tell the reader than the absence of one.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn show_in_folder(path: &Path) {
    use gtk::gio;
    use gtk::glib::ToVariant;
    use gtk::prelude::FileExt;

    let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let fallback = move || {
        let _ = open::that_detached(&folder);
    };

    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return fallback();
    };
    // A URI, not a path: the interface takes URIs, and gio percent-encodes
    // what a file name can hold that a URI cannot.
    let uri = gio::File::for_path(path).uri().to_string();
    let arguments = (vec![uri], String::new()).to_variant();
    bus.call(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
        "ShowItems",
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
        move |answer| {
            if answer.is_err() {
                fallback();
            }
        },
    );
}

/// The same, the way Windows does it: Explorer with `/select,`.
///
/// `raw_arg`, because Explorer parses its own command line rather than
/// following the C runtime's rules, and Rust's quoting is written for those
/// rules: an argument with a space in it is quoted whole. The form Explorer
/// documents has the quotes around the path alone, so that is what is written,
/// by hand -- and a Windows path cannot hold a quote of its own to break out of
/// them. Explorer's exit code means nothing, so it is not waited for.
#[cfg(windows)]
fn show_in_folder(path: &Path) {
    use std::os::windows::process::CommandExt;

    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}

/// Elsewhere, the folder alone, through whatever opens folders.
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
fn show_in_folder(path: &Path) {
    if let Some(folder) = path.parent() {
        let _ = open::that_detached(folder);
    }
}

fn decode_message(body: &str) -> Option<UserEvent> {
    let message: serde_json::Value = serde_json::from_str(body).ok()?;
    match message.get("type")?.as_str()? {
        // What the page kept of the window rides along with its first message
        // rather than in one of its own, so the window is never shown before
        // the answer is in. Absent or unreadable is the same as nothing kept,
        // and never a reason to drop the message: a `ready` lost here is a
        // window that waits for the net in `run` before it appears.
        "ready" => Some(UserEvent::Ready(
            message.get("window").and_then(Geometry::from_json),
        )),
        "reload" => Some(UserEvent::Reload),
        "print" => Some(UserEvent::Print),
        "close" => Some(UserEvent::Close),
        "reopen" => Some(UserEvent::Reopen),
        "pick" => Some(UserEvent::Pick),
        "folder" => Some(UserEvent::ShowFolder),
        "quit" => Some(UserEvent::Quit),
        "back" => Some(UserEvent::Back),
        "forward" => Some(UserEvent::Forward),
        "open" => Some(UserEvent::Open(
            message.get("href")?.as_str()?.to_string(),
            message
                .get("tab")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        )),
        "tab-new" => Some(UserEvent::NewTab(left_at(&message))),
        "tab" => Some(UserEvent::SelectTab(tab_index(&message)?, left_at(&message))),
        "tab-close" => Some(UserEvent::CloseTabs(
            tab_index(&message)?,
            // The × and Ctrl W name no scope; the menu always does.
            match message.get("scope") {
                Some(scope) => Scope::named(scope.as_str()?)?,
                None => Scope::This,
            },
        )),
        // The page says what was dragged and how far, over the strip as it
        // had drawn it, and where that lands is worked out here: see
        // `tabs::landing`.
        "tab-move" => {
            let from = tab_index(&message)?;
            let slots = message
                .get("slots")?
                .as_array()?
                .iter()
                .map(|slot| Some((slot.get(0)?.as_f64()?, slot.get(1)?.as_f64()?)))
                .collect::<Option<Vec<_>>>()?;
            let to = tabs::landing(&slots, from, message.get("by")?.as_f64()?)?;
            Some(UserEvent::MoveTab(from, to))
        }
        "copy-picture" => Some(UserEvent::CopyPicture(
            message.get("png")?.as_str()?.to_string(),
        )),
        _ => None,
    }
}

/// Which tab a message is about. Without one there is nothing to act on, and
/// a number that is no place in a strip -- negative, fractional -- is not one.
fn tab_index(message: &serde_json::Value) -> Option<usize> {
    usize::try_from(message.get("index")?.as_u64()?).ok()
}

/// How far down the page was when the reader left the tab on screen. Missing
/// or absurd is the top: the tab still changes, and comes back a little out of
/// place, which is better than a tab that will not change at all.
fn left_at(message: &serde_json::Value) -> f64 {
    message
        .get("scroll")
        .and_then(serde_json::Value::as_f64)
        .filter(|offset| offset.is_finite() && *offset >= 0.0)
        .unwrap_or(0.0)
}

/// The whole of `--help`, in a column wide enough for the longest set of keys.
fn usage() -> String {
    let width = SHORTCUTS
        .iter()
        .map(|(keys, _)| keys.len())
        .max()
        .unwrap_or(0);
    let mut text = format!("{BANNER}\n\n{INVOCATION}\nShortcuts (inside the window):\n");
    for (keys, what) in SHORTCUTS {
        text.push_str(&format!("  {keys:width$}  {what}\n"));
    }
    text
}

/// The same thing again for the panel inside the window, which is where the help
/// is actually read. The usage block is the terminal's text verbatim; only the
/// shortcuts are laid out differently, as keys rather than as a column.
fn help_html() -> String {
    let mut html = format!(
        "<h2 id=\"help-title\">mark {}</h2>\
         <p class=\"help-heading\">Shortcuts</p>\
         <div class=\"help-rows\">",
        env!("CARGO_PKG_VERSION"),
    );
    for (keys, what) in SHORTCUTS {
        html.push_str(&format!(
            "<div class=\"help-keys\">{}</div><div>{}</div>",
            keys_html(keys),
            escape(what),
        ));
    }
    // The command line comes second and may well be scrolled past: inside the
    // window the document is already open, and the keys are what is being
    // looked for.
    html.push_str(&format!(
        "</div>\
         <p class=\"help-heading\">Usage</p>\
         <pre class=\"help-usage\">{}</pre>",
        escape(INVOCATION.trim_end()),
    ));
    html
}

/// One `<kbd>` per key. `or` is prose rather than a key, and stays as it is.
fn keys_html(keys: &str) -> String {
    keys.split(' ')
        .map(|token| {
            if token == "or" {
                token.to_string()
            } else {
                format!("<kbd>{}</kbd>", escape(token))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The page, with the syntax palette, the asset URLs and the help filled in.
fn build_shell() -> String {
    include_str!("assets/shell.html")
        .replace("/*{{SYNTAX_CSS}}*/", &Renderer::syntax_css())
        .replace("{{STYLE_URL}}", &protocol::url("/__mark__/style.css"))
        .replace("{{APP_URL}}", &protocol::url("/__mark__/app.js"))
        .replace("{{HELP}}", &help_html())
        .replace("{{VERSION}}", env!("CARGO_PKG_VERSION"))
        .replace("{{COPY_PICTURES}}", clipboard::COPIED_BY)
}

/// Shown in place of the document when the file cannot be read -- during a save,
/// for instance, or after it is deleted.
fn error_page(path: &Path, error: &std::io::Error) -> String {
    format!(
        "<div class=\"error\"><h1>Cannot read this file</h1><p><code>{}</code></p><p>{}</p></div>",
        escape(&path.display().to_string()),
        escape(&error.to_string()),
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| MARKDOWN_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// What to call the open document: shown in the title bar, and again in the bar
/// inside the window, where a maximised window on a tiling desktop may leave no
/// title bar to read.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn title_for(path: &Path) -> String {
    format!("{} \u{2014} mark", file_name(path))
}

fn parent_of(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Make a path absolute without requiring it to exist yet.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => protocol::resolve(&cwd, &path.to_string_lossy()),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two renderings of the shortcut table drift apart the moment one of
    /// them is written by hand, and the window is the copy nobody can check from
    /// a terminal.
    #[test]
    fn every_shortcut_reaches_both_the_terminal_and_the_window() {
        let usage = usage();
        let shell = build_shell();

        for (keys, what) in SHORTCUTS {
            assert!(usage.contains(keys), "{keys} is missing from --help");
            assert!(usage.contains(what), "'{what}' is missing from --help");
            assert!(
                shell.contains(what),
                "'{what}' is missing from the help panel"
            );

            for key in keys.split(' ').filter(|token| *token != "or") {
                let boxed = format!("<kbd>{key}</kbd>");
                assert!(shell.contains(&boxed), "{key} is not a key in the panel");
            }
        }
    }

    /// A placeholder left behind is a hole in the page that only shows up on
    /// screen, since the shell is otherwise valid HTML either way.
    #[test]
    fn the_shell_has_nothing_left_to_fill_in() {
        let shell = build_shell();
        assert!(
            !shell.contains("{{"),
            "an unreplaced placeholder is still there"
        );
    }

    /// The bar is drawn in one file and worked in another, with nothing but an
    /// id between them. A button added to the markup and never wired up is a
    /// control that looks like the rest of the bar and does nothing at all,
    /// which no other test here would notice.
    #[test]
    fn every_bar_button_is_wired_up() {
        let shell = include_str!("assets/shell.html");
        let js = include_str!("assets/app.js");

        let ids: Vec<&str> = shell
            .match_indices("id=\"bar-")
            .filter_map(|(at, _)| shell[at + 4..].split('"').next())
            .collect();

        assert!(ids.len() > 5, "the bar has almost nothing in it: {ids:?}");

        for id in ids {
            assert!(
                js.contains(&format!("\"{id}\"")),
                "{id} is in the bar but app.js never mentions it"
            );
        }
    }

    /// Print rules are the one part of the stylesheet nobody sees while working
    /// on the page, and a bar of buttons across the top of a printout is only
    /// found by printing something.
    /// The page and Rust have to agree on the words in between them, and the
    /// only thing holding the two lists together is that they were written at
    /// the same time. A message the page sends and Rust drops on the floor is
    /// silent: `decode_message` returns None and nothing happens at all.
    #[test]
    fn every_message_the_page_sends_is_understood() {
        let js = include_str!("assets/app.js");

        let types: Vec<&str> = js
            .match_indices("type: \"")
            .filter_map(|(at, _)| js[at + 7..].split('"').next())
            .collect();

        assert!(types.len() > 5, "the page seems to send nothing: {types:?}");

        for name in types {
            // `open`, `copy-picture` and the two that name a tab carry
            // something with them, and a message without it is rightly refused.
            let body = match name {
                "open" => format!("{{\"type\":\"{name}\",\"href\":\"mark://x\"}}"),
                "copy-picture" => format!("{{\"type\":\"{name}\",\"png\":\"iVBORw0KGgo=\"}}"),
                "tab" | "tab-close" => format!("{{\"type\":\"{name}\",\"index\":0}}"),
                "tab-move" => format!(
                    "{{\"type\":\"{name}\",\"index\":0,\"by\":0,\"slots\":[[0,90],[90,90]]}}"
                ),
                _ => format!("{{\"type\":\"{name}\"}}"),
            };
            assert!(
                decode_message(&body).is_some(),
                "app.js sends {name} and decode_message drops it"
            );
        }
    }

    /// The empty state is markup in one file, behaviour in another and a look in
    /// a third, and nothing but this test notices when one of the three is
    /// renamed. It is `every_bar_button_is_wired_up` again, for the ids that
    /// test does not scan.
    #[test]
    fn the_empty_state_is_wired_up() {
        let shell = include_str!("assets/shell.html");
        let js = include_str!("assets/app.js");
        let css = include_str!("assets/style.css");

        let ids: Vec<&str> = shell
            .match_indices("id=\"empty")
            .filter_map(|(at, _)| shell[at + 4..].split('"').next())
            .collect();

        assert!(ids.len() > 3, "the empty state is nearly gone: {ids:?}");

        // An id is there to be styled or to be wired up, and one that is
        // neither is markup nobody is using any more.
        for id in ids {
            assert!(
                css.contains(&format!("#{id}")) || js.contains(&format!("\"{id}\"")),
                "{id} is in the page and neither the stylesheet nor app.js uses it"
            );
        }

        // display: flex outranks the hidden attribute, which is the specific
        // bug that would leave the empty state drawn over every document.
        assert!(
            css.contains("#empty[hidden]"),
            "#empty is a flex box, so the hidden attribute does not hide it"
        );

        // The two buttons are the whole point of the state: without them it is a
        // window that says no and offers nothing.
        for id in ["empty-open", "empty-reopen"] {
            assert!(
                js.contains(&format!("\"{id}\"")),
                "{id} is a button app.js never wires up"
            );
        }
    }

    /// The viewer is markup in shell.html, behaviour in app.js and a look in
    /// style.css, held together by nothing but ids -- the shape of the empty
    /// state, and so the same test. And it is fixed over the whole window, so
    /// a diagram left open would print over the document it was taken from.
    #[test]
    fn the_diagram_viewer_is_wired_up() {
        let shell = include_str!("assets/shell.html");
        let js = include_str!("assets/app.js");
        let css = include_str!("assets/style.css");

        let ids: Vec<&str> = shell
            .match_indices("id=\"viewer")
            .filter_map(|(at, _)| shell[at + 4..].split('"').next())
            .collect();

        assert!(ids.len() >= 8, "the viewer is nearly gone: {ids:?}");

        for id in ids {
            assert!(
                css.contains(&format!("#{id}")) || js.contains(&format!("\"{id}\"")),
                "{id} is in the page and neither the stylesheet nor app.js uses it"
            );
        }

        for id in ["viewer-in", "viewer-out", "viewer-fit", "viewer-copy", "viewer-close"] {
            assert!(
                js.contains(&format!("press(\"{id}\"")),
                "{id} is a button app.js never wires up"
            );
        }

        assert!(css.contains("#viewer[hidden]"), "the viewer never hides");

        let print = &css[css.rfind("@media print").expect("no print block")..];
        assert!(print.contains("#viewer,"), "an open diagram prints over the page");
    }

    /// The tab strip is the same three files again, with one difference: the
    /// tabs themselves are built in app.js, so what holds the ends together is
    /// the class names it gives them and the two calls Rust makes to draw them.
    #[test]
    fn the_tab_strip_is_wired_up() {
        let shell = include_str!("assets/shell.html");
        let js = include_str!("assets/app.js");
        let css = include_str!("assets/style.css");
        let rust = include_str!("main.rs");

        for id in ["tabs", "tabs-list"] {
            assert!(shell.contains(&format!("id=\"{id}\"")), "#{id} is gone");
            assert!(
                js.contains(&format!("getElementById(\"{id}\")")),
                "app.js never reaches #{id}"
            );
            assert!(css.contains(&format!("#{id} {{")), "#{id} is never styled");
        }
        // The one way to a second tab that a reader can find without the keys.
        assert!(
            shell.contains("id=\"tabs-new\"") && js.contains("press(\"tabs-new\""),
            "the button that opens a tab does nothing"
        );

        for class in ["tab", "tab-name", "tab-close"] {
            assert!(
                js.contains(&format!("className = \"{class}\"")),
                "app.js builds no .{class}"
            );
            assert!(
                css.contains(&format!(".{class} {{")),
                ".{class} is built and never styled"
            );
        }

        // The strip is a row above the bar, and what floats under the bar
        // has to count both or it opens across one of them.
        assert_eq!(
            css.matches("top: calc(var(--tabs-height) + var(--bar-height)").count(),
            2,
            "the find bar or the theme menu opens across the tabs"
        );

        let print = &css[css.rfind("@media print").expect("no print block")..];
        assert!(print.contains("#tabs,"), "the tabs print along with the page");
        assert!(print.contains("#tab-menu,"), "an open tab menu prints");

        // Every entry of a tab's menu is a scope Rust knows by the same word.
        let menu = &shell[shell.find("id=\"tab-menu\"").expect("no tab menu")..];
        let menu = &menu[..menu.find("</div>").expect("the menu never ends")];
        let scopes: Vec<&str> = menu
            .match_indices("value=\"")
            .filter_map(|(at, _)| menu[at + 7..].split('"').next())
            .collect();
        assert!(scopes.len() >= 5, "the tab menu is nearly gone: {scopes:?}");
        for scope in scopes {
            assert!(
                Scope::named(scope).is_some(),
                "the tab menu offers {scope} and Rust does not know the word"
            );
        }

        // The name of the call is written once in each language.
        for call in ["setTabs", "setContent", "showTab"] {
            assert!(
                js.contains(&format!("{call}: function")),
                "the page has no {call}"
            );
            assert!(
                rust.contains(&format!("window.__mark.{call}(")),
                "Rust never calls {call}"
            );
        }
    }

    /// A tab is named by its place in the strip, and the page may be a strip
    /// behind. Whatever it sends has to be a place or be dropped, and a scroll
    /// offset that is not a number is the top rather than a refusal.
    #[test]
    fn a_tab_message_names_a_tab_or_is_dropped() {
        assert!(matches!(
            decode_message(r#"{"type":"tab","index":2,"scroll":140.5}"#),
            Some(UserEvent::SelectTab(2, offset)) if offset == 140.5
        ));
        assert!(matches!(
            decode_message(r#"{"type":"tab","index":1,"scroll":"far"}"#),
            Some(UserEvent::SelectTab(1, offset)) if offset == 0.0
        ));
        assert!(matches!(
            decode_message(r#"{"type":"tab-new","scroll":-3}"#),
            Some(UserEvent::NewTab(offset)) if offset == 0.0
        ));
        assert!(matches!(
            decode_message(r#"{"type":"tab-close","index":1}"#),
            Some(UserEvent::CloseTabs(1, Scope::This))
        ));
        assert!(matches!(
            decode_message(r#"{"type":"tab-close","index":1,"scope":"right"}"#),
            Some(UserEvent::CloseTabs(1, Scope::Right))
        ));
        assert!(matches!(
            decode_message(
                r#"{"type":"tab-move","index":2,"by":-400,"slots":[[0,90],[90,90],[180,90]]}"#
            ),
            Some(UserEvent::MoveTab(2, 0))
        ));
        for body in [
            r#"{"type":"tab-close","index":1,"scope":"everything"}"#,
            r#"{"type":"tab-close","index":1,"scope":4}"#,
            r#"{"type":"tab-move","index":3}"#,
            r#"{"type":"tab-move","index":3,"by":10,"slots":[[0,90]]}"#,
            r#"{"type":"tab-move","index":0,"by":10,"slots":[[0,"wide"]]}"#,
            r#"{"type":"tab-move","index":0,"by":"far","slots":[[0,90]]}"#,
            r#"{"type":"tab"}"#,
            r#"{"type":"tab","index":-1}"#,
            r#"{"type":"tab-close","index":1.5}"#,
            r#"{"type":"tab-close","index":"1"}"#,
        ] {
            assert!(decode_message(body).is_none(), "{body} was let through");
        }

        // A link is followed in place unless it says otherwise.
        assert!(matches!(
            decode_message(r#"{"type":"open","href":"mark://x"}"#),
            Some(UserEvent::Open(_, false))
        ));
        assert!(matches!(
            decode_message(r#"{"type":"open","href":"mark://x","tab":true}"#),
            Some(UserEvent::Open(_, true))
        ));
    }

    /// Who puts a copied diagram on the clipboard is decided in Rust, per
    /// platform, and read by the page off the shell. The two have to agree on
    /// the word, or the page copies down a path this build does not take: a
    /// button that says Copied over a clipboard with nothing new on it.
    #[test]
    fn the_page_is_told_who_copies_pictures() {
        let shell = build_shell();
        let js = include_str!("assets/app.js");

        assert!(
            ["mark", "webview"].contains(&clipboard::COPIED_BY),
            "an answer app.js does not know: {}",
            clipboard::COPIED_BY
        );
        assert!(
            shell.contains(&format!("data-copy-pictures=\"{}\"", clipboard::COPIED_BY)),
            "the shell does not say who copies pictures"
        );
        assert!(
            js.contains("copyPictures === \"mark\""),
            "app.js never asks who copies pictures"
        );
    }

    /// Esc used to be a second way out, and the whole point of the change is
    /// that it is not one any more. Which key quits is decided in the page, and
    /// this is the only place that says so out loud.
    #[test]
    fn only_one_key_quits() {
        let js = include_str!("assets/app.js");
        assert_eq!(
            js.matches("type: \"quit\"").count(),
            1,
            "something besides Ctrl Q still quits"
        );
    }

    /// The page brings back the size it kept in `ready`, and every way that can
    /// go wrong -- nothing kept, something kept by hand, an older version's
    /// idea of the shape -- must still open the window.
    #[test]
    fn ready_carries_the_remembered_window_or_nothing() {
        let geometry = |body: &str| match decode_message(body) {
            Some(UserEvent::Ready(geometry)) => geometry,
            other => panic!("{body} decoded as {other:?}"),
        };

        assert_eq!(geometry(r#"{"type":"ready"}"#), None);
        assert_eq!(geometry(r#"{"type":"ready","window":null}"#), None);
        assert_eq!(geometry(r#"{"type":"ready","window":{"width":"wide"}}"#), None);
        assert_eq!(
            geometry(r#"{"type":"ready","window":{"width":900,"height":700,"maximized":true}}"#),
            Some(Geometry {
                width: 900.0,
                height: 700.0,
                maximized: true
            })
        );
        assert_eq!(
            geometry(r#"{"type":"ready","window":{"width":900,"height":700}}"#)
                .map(|geometry| geometry.maximized),
            Some(false),
            "a size with no word on maximising is a window that was not"
        );
    }

    /// A size kept on a larger monitor that has since been unplugged would open
    /// a window with its edges out of reach; one that has shrunk to nothing
    /// would open a window nobody can find.
    #[test]
    fn a_remembered_size_is_kept_on_screen() {
        let remembered = Geometry {
            width: 2400.0,
            height: 1500.0,
            maximized: false,
        };

        let laptop = remembered.clamped(Some((1366.0, 768.0)));
        assert_eq!((laptop.width, laptop.height), (1366.0, 768.0));
        assert_eq!(remembered.clamped(None), remembered);

        let tiny = Geometry {
            width: 10.0,
            height: 0.0,
            maximized: true,
        }
        .clamped(Some((1920.0, 1080.0)));
        assert_eq!((tiny.width, tiny.height), MIN_SIZE);
        assert!(tiny.maximized, "clamping changed more than the size");
    }

    /// Every setting the page keeps is written in one place and read back in
    /// another. One that is only ever written is a setting that resets itself
    /// on every run, which is the bug keeping it was meant to fix, and nothing
    /// on screen says so until the second run.
    #[test]
    fn every_remembered_setting_is_read_back() {
        let js = include_str!("assets/app.js");

        let keys: Vec<&str> = js
            .lines()
            .filter_map(|line| line.trim().strip_prefix("var "))
            .filter(|rest| rest.contains("_KEY = \"mark."))
            .filter_map(|rest| rest.split(' ').next())
            .collect();

        assert!(keys.len() >= 4, "the page keeps almost nothing: {keys:?}");

        for key in keys {
            assert!(
                js.contains(&format!("stored({key})")),
                "{key} is written and never read back"
            );
            assert!(
                js.contains(&format!("store({key},")),
                "{key} is read and never written"
            );
        }
    }

    /// The number is written once, in Cargo.toml, and the release it becomes
    /// takes its notes from CHANGELOG.md. A version bumped without a section
    /// is a release the workflow refuses -- found out on a runner, after the
    /// tag has been pushed, rather than here.
    #[test]
    fn the_changelog_has_a_section_for_this_version() {
        let changelog = include_str!("../CHANGELOG.md");
        let version = env!("CARGO_PKG_VERSION");

        assert!(
            changelog
                .lines()
                .any(|line| line.split(' ').take(2).eq(["##", version])),
            "CHANGELOG.md has no `## {version}` section"
        );
    }

    #[test]
    fn the_bar_is_not_printed() {
        let css = include_str!("assets/style.css");
        let print = &css[css.find("@media print").expect("no print block")..];

        assert!(
            print.contains("#bar,"),
            "the bar prints along with the page"
        );
        assert!(
            print.contains("#empty,"),
            "a closed document prints its empty state"
        );
        assert!(
            print.contains("#theme-menu,"),
            "the theme menu prints along with the page"
        );
        // The source view is for the screen. Paper gets the page whichever of
        // the two was showing, and the page is hidden while the source is.
        assert!(
            print.contains("#source,"),
            "the source view prints along with the page"
        );
        assert!(
            print.contains("#content[hidden] { display: block; }"),
            "a document printed from the source view prints a blank page"
        );
        // Without this the document below the bar is a lone flex item, and a
        // flex item does not break across pages: the printout stops at page one.
        assert!(
            print.contains("#split { display: block; }"),
            "the page is still a flex item on paper"
        );
    }

    /// The extensions the Windows installer registers, read back out of the
    /// script -- one `OpenWithProgids` subkey per extension.
    fn windows_extensions() -> Vec<String> {
        include_str!("../windows/mark.iss")
            .lines()
            .filter_map(|line| line.split("Software\\Classes\\.").nth(1))
            .filter_map(|rest| rest.split('\\').next())
            .map(|ext| ext.to_owned())
            .collect()
    }

    /// The same list on Linux, which reaches the desktop as glob patterns in the
    /// MIME package rather than as registry keys.
    fn linux_extensions() -> Vec<String> {
        include_str!("../linux/mark.xml")
            .lines()
            .filter_map(|line| line.split("<glob pattern=\"*.").nth(1))
            .filter_map(|rest| rest.split('"').next())
            .map(|ext| ext.to_owned())
            .collect()
    }

    /// Either installer would be claiming a file type on behalf of a program
    /// that then refuses to open it -- a document in the "Open with" menu that
    /// greets the reader with an error.
    #[test]
    fn every_registered_extension_is_one_mark_opens() {
        for (platform, registered) in [
            ("windows/mark.iss", windows_extensions()),
            ("linux/mark.xml", linux_extensions()),
        ] {
            assert!(
                !registered.is_empty(),
                "{platform} registers nothing at all"
            );

            for ext in registered {
                assert!(
                    MARKDOWN_EXTENSIONS.contains(&ext.as_str()),
                    ".{ext} is registered in {platform} but mark refuses to open it"
                );
            }
        }
    }

    /// The other direction is deliberately not an equality: mark opens .txt, and
    /// putting a Markdown viewer in the "Open with" menu of every text file on
    /// the machine is not a thing it gets to do.
    #[test]
    fn plain_text_is_not_claimed() {
        for (platform, registered) in [
            ("windows/mark.iss", windows_extensions()),
            ("linux/mark.xml", linux_extensions()),
        ] {
            assert!(
                !registered.iter().any(|ext| ext == "txt"),
                "{platform} claims .txt"
            );
        }
    }

    /// The two lists are written out by hand in two files with nothing in common
    /// -- an .iss and an XML MIME package -- and the only thing keeping them the
    /// same set is this. A file type that opens from Explorer but not from a
    /// Linux file manager is a bug nobody would think to look for.
    #[test]
    fn both_platforms_claim_the_same_file_types() {
        let mut windows = windows_extensions();
        let mut linux = linux_extensions();
        windows.sort();
        linux.sort();

        assert_eq!(windows, linux, "the two installers have drifted apart");
    }

    /// Windows picks the entry closest to the size it wants and scales whatever
    /// it finds, so a missing 16 is not an error anywhere -- it is a blurry
    /// icon in the taskbar, on a machine none of this is built on.
    #[test]
    fn the_icon_carries_every_size_windows_asks_for() {
        const ICON: &[u8] = include_bytes!("../assets/mark.ico");
        const WANTED: [u32; 7] = [256, 128, 64, 48, 32, 24, 16];

        assert_eq!(&ICON[0..4], &[0, 0, 1, 0], "not an .ico");

        let count = u16::from_le_bytes([ICON[4], ICON[5]]) as usize;
        let sizes: Vec<u32> = (0..count)
            .map(|n| {
                // Each directory entry is 16 bytes, and its width byte holds 0
                // for 256 -- the field is a single byte and 256 does not fit.
                let width = ICON[6 + n * 16];
                if width == 0 {
                    256
                } else {
                    u32::from(width)
                }
            })
            .collect();

        for wanted in WANTED {
            assert!(sizes.contains(&wanted), "the icon has no {wanted} px entry");
        }
    }

    /// The landing page under docs/ lists the shortcuts a third time, after
    /// --help and the help panel, and it is the only one of the three that no
    /// one working on the viewer ever has open. A key added to SHORTCUTS and
    /// forgotten there is a page that quietly describes an older program.
    #[test]
    fn the_landing_page_lists_every_shortcut() {
        let page = include_str!("../docs/index.html");

        for (_, what) in SHORTCUTS {
            assert!(
                page.contains(what),
                "'{what}' is missing from docs/index.html"
            );
        }
    }

    /// And it names the file types as well. The page promises a reader that
    /// installing puts mark in the "Open with" menu of each of them, so a type
    /// added to the MIME package and not to the page is a promise made about
    /// one list and kept about another.
    #[test]
    fn the_landing_page_names_every_file_type_the_installers_claim() {
        let page = include_str!("../docs/index.html");

        for ext in linux_extensions() {
            let claimed = format!(".{ext}");
            assert!(
                page.contains(&claimed),
                "{claimed} is registered but docs/index.html never mentions it"
            );
        }
    }

    /// The window says which version it is in two places -- the help panel's
    /// title and the line under the empty state's buttons -- and both are
    /// filled in from Cargo.toml as the shell is built, so neither can fall
    /// behind a release.
    #[test]
    fn the_window_names_its_version() {
        let shell = build_shell();
        let named = format!("mark {}", env!("CARGO_PKG_VERSION"));

        assert!(
            shell.contains(&format!("<h2 id=\"help-title\">{named}</h2>")),
            "the help panel does not say {named}"
        );
        assert!(
            shell.contains(&format!("<p id=\"empty-version\">{named}</p>")),
            "the empty state does not say {named}"
        );
    }

    /// The landing page is static and fetches nothing, so its version is the
    /// one copy written by hand -- and a page still announcing the previous
    /// release is noticed by nobody working on the viewer.
    #[test]
    fn the_landing_page_names_this_version() {
        let page = include_str!("../docs/index.html");
        let version = format!("<b>v{}</b>", env!("CARGO_PKG_VERSION"));

        assert!(
            page.contains(&version),
            "docs/index.html does not announce {version}"
        );
    }
}
