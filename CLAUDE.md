# Working on mark

Notes to you, in a future session. `README.md` says what `mark` renders and, under
"How it works", why the awkward parts are the way they are. `FUTURE.md` says what was
deliberately left out and what each item would cost. This file does not repeat either;
it tells you where to look and how to work here.

`mark <file>` opens a window and renders that file. One Rust binary, no bundled browser,
no frontend build step, about 4.7 MB with the stylesheet, the page script, two fonts,
the mermaid renderer and KaTeX compiled in. Nothing is written to disk at runtime. Around
the binary there is desktop integration on both systems: `install.sh` on Linux, and a
per-user Inno Setup installer that the Windows workflow builds as a second artefact.
And `docs/`, the landing page GitHub Pages serves, which reaches the binary nowhere;
`docs/README.md` says how it is published and what it repeats from where.

## Ground rules

**Git belongs to the person you are working for.** Never run a git command that writes:
no `commit`, `push`, `merge`, `rebase`, `reset`, `tag`, `stash`, `branch -d`, no
`gh release` or `gh pr create` — unless they have asked for that specific action, in that
moment. Reading is free: `status`, `log`, `diff`, `show`. Permission for one action does
not carry to the next one.

Run `cargo test` and `cargo clippy` before calling anything finished. CI runs neither
(see "Build, test, run"), so local is the only place either happens.

Verify GUI changes in the real session — Wayland under COSMIC. `GDK_BACKEND=x11` hides
exactly the class of bug that `attach()` exists to avoid.

No new dependency without a stated reason. Every crate in the README carries a "Why"
column and the next one has to earn its line too.

## Architecture in one screen

```
mark <file>
  |
  |-- render.rs     Markdown -> HTML   (comrak + syntect)
  |-- protocol.rs   the mark:// scheme (embedded assets + local files)
  |-- watcher.rs    filesystem watch -> live reload
  |-- tabs.rs       the tabs a window holds: a history each, and which is shown
  |-- clipboard.rs  a copied diagram, held on the clipboard (GTK)
  |-- base64.rs     the pictures that cross into and out of the page as text
  '-- main.rs       window, webview, navigation history
```

Off that path there is `build.rs`, which does one thing and only on Windows: compiles
`assets/mark.ico` into the `.exe` as a resource. And around the binary, four files that
never reach it: `linux/mark.desktop`, `linux/mark.xml`, `windows/mark.iss` and
`assets/mark.ico` are how the desktop learns that `mark` exists.

A document reaches the screen like this: `parse_args` checks the arguments, `detach` hands
the terminal back, the window comes up hidden with the webview in it, and `app.js` sends
`{"type":"ready"}` carrying the window size it kept last time. `App::reveal` sizes the
window and shows it. Only then does `App::show` read the file, `Renderer::render` turn it
into HTML, and Rust inject it with `window.__mark.setContent(html, keepScroll, state,
fragment, source, offset)` -- `fragment` being the heading a link named, or `null`,
`source` the file's text for the Ctrl U view, or `null` with nothing readable, and
`offset` where a tab coming back on screen was left, or `null`. The page asks rather
than Rust pushing on a timer, which removes the race with the webview loading. `state` is
the top bar's half of that same call -- the file name, its path, whether the history
has anywhere to go either way, and the tab strip -- carried along with the document so that the two cannot
arrive out of order.

There is a second thing the window can be showing: nothing. `App::close` puts the
document away and `App::show` sends the empty state down the same `setContent` call,
so the bar and the body still cannot disagree. The history and the cursor survive a
close untouched -- that is what the "reopen" button offers back -- and `App::current`
returns `None` rather than indexing, which is the whole of the difference. `mark` with
no argument starts there, which is also what `Exec=mark %f` passes from a desktop menu.

A window holds several documents and one webview. `Tabs` (`src/tabs.rs`) is a list of
`Tab`s, each a history, a cursor and the place to land when it is next shown; switching
tabs goes through `App::navigated` like any other change of document, so the file is
read and rendered again. The page reports its scroll offset with the message that
leaves a tab, since Rust cannot measure it. A tab opened or closed behind the one on
screen changes only the strip, and `App::restrip` sends that alone through `setTabs`
-- the one call besides `setContent` that carries bar state, and safe for it because
the document does not change. When it is Rust that picks the tab -- a file opened
that a tab already shows -- it asks the page with `showTab` and the page sends the
ordinary `tab` message back, for the same reason: the offset. The history and the empty state described above are per
tab. So is the view -- zoom, sidebar, measure, source, find bar -- which the page
keeps by itself, in `views`, under the id `Tabs` gives each tab and sends with the
strip; `switchView` in `app.js` swaps it when the id of the tab on screen changes.
Only the theme is the window's. A second `mark` is still a second process and a second window.

Shared state is one thing: `DocDir = Arc<Mutex<PathBuf>>` (`src/render.rs:15`), the
directory of the document on screen. The URL rewriter and the protocol handler both read
it; `App::navigated` (`src/main.rs:440`) swaps it when the reader follows a link.

The Rust/page boundary is one channel each way — `evaluate_script` down, and
`decode_message` (`src/main.rs:518`) over `{"type": ...}` JSON up. Page behaviour that
needs the filesystem becomes a variant of `enum UserEvent` (`src/main.rs:72`) and a case
in `decode_message`. Nothing else crosses while the window is open.

Two assets do not travel as they are served. mermaid is 3.5 MB raw against 976 KB in
gzip and KaTeX's script 272 KB against 76 KB, so both live in `PACKED`
(`src/protocol.rs:79`) and are inflated once, into a `OnceLock`, the first time a
document turns out to have a ```mermaid fence or a formula in it -- the page asks for
each only then, so nothing else pays for either. `src/assets/mermaid/README.md` and
`src/assets/katex/README.md` say which build to fetch and what to check before bumping
a version. KaTeX's stylesheet and its twenty `woff2` faces are ordinary `ASSETS`
entries beside them: a woff2 is compressed already. The faces are named `fonts/...`
because that is the relative URL `katex.min.css` asks for, and
`every_katex_font_the_stylesheet_asks_for_is_embedded` is what catches a version that
adds one.

Before it opens there is one more path: `build_shell` (`src/main.rs:590`) fills the
placeholders in `shell.html` once — the asset URLs, the syntax palette, and the help
panel that `help_html` builds from `SHORTCUTS` (`src/main.rs:51`). Markup that never
changes belongs there rather than in a `setContent` call: the top bar and its icons are
written out in `shell.html` for that reason, and only what the bar shows arrives later.

## Invariants

Each of these is load-bearing. The comment above it says the same thing at more length.

| Invariant | Where | If ignored |
| --- | --- | --- |
| Fork before any thread starts or anything touches GTK | `src/main.rs:211` | the child holds locks nothing will release |
| Relative URLs become absolute at render time, raw HTML included | `src/render.rs:71`, `:245` | the webview flattens `../` and the image is never found |
| Attach the webview through the GTK vbox, not a raw handle | `src/main.rs:495` | wry refuses a native Wayland session outright |
| Keep `Access` and `Modify(Metadata)` out of the watcher | `src/watcher.rs:57` | rendering opens the file, which is reported as a change, forever |
| Scope every palette; every syntax palette but the light one is `@media screen` only; `@media print` comes last | `src/render.rs:143` | one stray token in one language; a printout in pale colours, since an override for print cannot reach scopes the light theme never names |
| Fill in only the standard handles Windows left empty | `src/main.rs:308` | `mark --version > out.txt` prints to the console and leaves the file empty |
| `#split` keeps `min-height: 0` under the bar | `src/assets/style.css:279` | a flex item will not shrink below its content, so the window scrolls instead of the document |
| Build the window hidden; `App::reveal` shows it once `ready` has brought the kept size | `src/main.rs`, `run` and `App::reveal` | the window opens at the default size and jumps, already placed by the compositor for the wrong one |
| Remember the window's size through `restorable_size`, not tao's `inner_size` | `src/main.rs`, `restorable_size` | on GTK the two disagree by the client-side shadows, and the window grows by them on every run |
| End the process only when no picture copied from it is on the clipboard | `App::quit`, `src/clipboard.rs` | on Wayland the clipboard holds a promise, not a copy, and a diagram pasted after Ctrl Q is gone |
| A diagram copied as a PNG carries its font inside it, from `diagram_font` | `src/protocol.rs`, `src/assets/app.js` (`diagramPicture`) | an SVG image cannot reach the page's fonts, so the labels come out in a substitute and overflow the boxes mermaid measured for Inter |
| Draw every diagram once light and once dark; the stylesheet picks one | `src/assets/app.js:38`, `src/assets/style.css:701` | mermaid bakes its colours into the SVG, so `d` would need a redraw and a dark page would print dark |

Two more are there because `render.unsafe = true` lets documents bring their own HTML: the
Content Security Policy in `src/assets/shell.html` (`default-src 'none'`,
`connect-src 'none'` — no scripts from the document, no outbound requests) and the
`SERVABLE` list in `src/protocol.rs:23`, which serves only file types a renderer has a
reason to load, so a document cannot point the window at `~/.ssh/id_rsa`. Widening either
is a security decision, not a convenience. `non_media_files_are_refused_however_they_are_addressed`
guards the second.

## Build, test, run

```sh
cargo build --release
cargo test          # 93 tests: 36 in render.rs, 11 in protocol.rs, 23 in main.rs,
                    # 19 in tabs.rs, 3 in base64.rs, 1 in clipboard.rs
cargo clippy
cargo run -- examples/README.md
./install.sh        # release build, then binary + desktop entry + icon + MIME package
./uninstall.sh      # the counterpart; same PREFIX (default ~/.local)
```

Things written down nowhere else:

- `examples/` holds six linked documents covering everything the viewer renders,
  and `the_examples_point_at_files_that_are_really_there` follows every path in
  them. It is what `cargo run --` should open while working on the page.
- `.github/workflows/windows.yml` is the only workflow. On a push to `main` it builds the
  `.exe`, smoke-tests `--version` through `Start-Process` (a GUI-subsystem program is not
  waited for, and the redirected output is also the check that the inherited handle
  survived), reads the headers with `dumpbin` to catch a stray `VCRUNTIME` or
  `WebView2Loader` and to confirm the GUI subsystem, extracts the icon back out to prove
  `build.rs` embedded it, and builds `mark-setup-x64.exe` with `ISCC` -- a check, with
  nothing published. On a tag `vX.Y.Z` it does the same, refuses a tag that disagrees
  with what `mark --version` reports, cuts that version's section out of `CHANGELOG.md`
  as the notes, and publishes both artefacts as the release, marked latest. It does not
  run `cargo test`, `clippy` or `fmt`, and there is no Linux CI at all.
- The Windows installer and the icon cannot be built or tested here. `ISCC` is
  Windows-only, so `windows/mark.iss` is checked by CI and by the tests that read it;
  `assets/mark.ico` is generated with ImageMagick (see `assets/README.md`) and committed,
  because the runner has no image tooling. `build.rs` is a no-op off Windows.
- The Linux half can be tested, and should be: `./install.sh`, then
  `gio info -a standard::content-type f.md` for the type and
  `gio launch ~/.local/share/applications/mark.desktop f.md` for the launch a file
  manager actually performs. Use `gio`, not `xdg-mime`: `xdg-mime` here shells out to
  the Perl `mimetype`, which ignores glob weights across databases and disagrees.
  `./uninstall.sh` afterwards leaves nothing behind.
- The Windows half of `main.rs` cannot be built here, but it can be type-checked:
  `rustup target add x86_64-pc-windows-msvc` and then `cargo check` on a scratch crate
  holding the same code. The full crate does not cross-check -- `onig_sys` compiles C.
- What the window remembers can be checked without touching the window. The page's
  `localStorage` is a SQLite file, `~/.local/share/mark/localstorage/mark_localhost_0.localstorage`,
  table `ItemTable`, values in UTF-16LE. Write a key while `mark` is not running, launch
  it, end it after a few seconds, and read the key back: an unchanged `mark.window` is a
  round trip with no drift. Back the file up first, because it holds the reader's own theme,
  and restore it with care: the database is in WAL mode, so copying the main file back
  while a `-wal` beside it survives lets the test's writes come back on the next launch.
  Restore only with no `mark` and no `WebKitNetworkProcess` running, delete any `-wal`
  and `-shm` next to it, and read it back to check.
- Tests live inline in `#[cfg(test)] mod tests`. There is no `tests/` directory, and
  `watcher.rs` has none. Those in `tabs.rs` are the only ones that exercise behaviour a
  reader drives, because `Tabs` needs no window. The ones in `main.rs` mostly guard something written down twice
  or unreachable from Linux: the version against its section in `CHANGELOG.md` and
  against what the window and the landing page say it is, the
  settings `app.js` keeps against the ones it reads back,
  what `ready` may bring back about the window, the shortcut table (rendered into the terminal and the window,
  and the window's copy cannot be checked from a terminal), the file types the two
  installers claim -- against `MARKDOWN_EXTENSIONS` and against each other -- the sizes
  inside the `.ico`, the bar's buttons and the diagram viewer's against the ids `app.js` wires up, the print
  rules that keep the bar off the paper, and what `docs/index.html` repeats: the
  shortcuts, the file types and the version.
- Building on Linux needs `libwebkit2gtk-4.1-dev` and `libsoup-3.0-dev`; Rust 1.85 or newer.

## Releasing

Versions follow Semantic Versioning. What counts as major, minor and patch for a
viewer with no library API is written at the top of `CHANGELOG.md`: a command-line
option, a claimed file type or a shortcut taken away is major. Changes land under
`## Unreleased` in `CHANGELOG.md` as they are made. A release, only when it is asked for
(see Ground rules):

1. Rename `## Unreleased` to `## X.Y.Z — YYYY-MM-DD`.
2. Set `version` in `Cargo.toml`, then `cargo build` so that `Cargo.lock` follows, and
   write the same number into the hero tag of `docs/index.html`.
   `the_changelog_has_a_section_for_this_version` fails until step 1 is done as well,
   and `the_landing_page_names_this_version` until the page says it.
3. Commit as `chore(release): X.Y.Z`, then `git tag -a vX.Y.Z -m "mark X.Y.Z"`.
4. Push `main`, then the tag. The workflow does the rest, and refuses a tag that
   disagrees with `Cargo.toml` or has no section in `CHANGELOG.md`.

`Cargo.toml` is where the number is written: `mark --version`, the help panel's title,
the line under the empty state, the `.exe`'s resource and the installer's `AppVersion`
all come from it. The landing page is the one copy written by hand, since it fetches
nothing. The download links in the
README and on the landing page are `/releases/latest/download/...`, which follows the
newest release on its own, so a release changes none of them.

## Style

A comment here explains **why**, and usually what would go wrong if it were done the
obvious way — see `src/watcher.rs:22`, `src/render.rs:80`, `src/protocol.rs:19`. That is
the dominant convention in this repository. New code without that reasoning is unfinished.

Everything in the repository is English, in British spelling: colour, licence, behaviour.
Modules open with `//!`, public items carry `///`. Test names are readable sentences, such
as `print_overrides_the_dark_palette_and_comes_last`.

`app.js` is deliberately conservative: `var`, `function`, one IIFE, no `let`/`const`, no
arrow functions, classes or modules. There is no build step and there should not be one.

In `style.css` every colour is a custom property. The dark palette is written out twice on
purpose — a media query and a `[data-theme]` selector cannot be folded into one — and
`both_dark_palettes_declare_the_same_tokens` catches a change made to only one copy.

Errors: `anyhow` with `.context`/`bail!` along the CLI path; a deliberate `let _ =` only
where a comment says why there is nothing useful to do with the error; `.expect("a phrase")`
for invariants only.

Commit messages follow Conventional Commits (`feat:`, `feat(unix):`); the history is only
partly consistent and the intent is to standardise. Writing a message is not committing —
see Ground rules.

## Where to touch

| Task | Files |
| --- | --- |
| A new keyboard shortcut | `SHORTCUTS` in `src/main.rs` (the terminal text and the help panel both follow) -> `src/assets/app.js` keydown -> `UserEvent` and `decode_message` in `src/main.rs`, if it needs the filesystem -> the README table -> the list in `docs/index.html`, which `the_landing_page_lists_every_shortcut` insists on -> a button in `#bar` if it is worth pointing at, with the key in its tooltip |
| A new servable file type | `SERVABLE` in `src/protocol.rs` — a security decision |
| Something remembered between runs | a `*_KEY` beside `THEME_KEY` in `src/assets/app.js`, read with `stored` and written with `store` -- `every_remembered_setting_is_read_back` fails on one that is only written. Nothing goes in a file of mark's own. The window's size is the one Rust takes part in: measured in `App::remember_window`, applied in `App::reveal` |
| The file chooser | `pick_file` in `src/main.rs`, twice: GTK on Linux and `GetOpenFileNameW` on Windows. Neither pulls in a crate — `gtk` is already compiled by `tao` and `windows-sys` was already there. The Windows half only type-checks with the scratch-crate trick below |
| Tabs | `Tab` and `Tabs` in `src/tabs.rs`, where the bookkeeping is and is tested -> `new_tab`, `select_tab`, `close_tab`, `strip` and `restrip` on `App` -> the `tab-new`, `tab`, `tab-close` and `tab-move` messages in `decode_message` -> `landing` in `src/tabs.rs` for where a dragged tab ends up, which `app.js` repeats in its `pointermove` handler to draw the drag and must agree with -> `#tab-menu` in `src/assets/shell.html`, whose values are the words `Scope::named` reads -> `#tabs` in `src/assets/shell.html`, above the bar and always shown, with the `+` written there and the tabs themselves built by the tabs section of `src/assets/app.js` (`drawTabs`), its block in `src/assets/style.css` and `#tabs` in the `@media print` list. `the_tab_strip_is_wired_up` holds the files together |
| The empty state | `#empty` in `src/assets/shell.html` -> `showEmpty` in `src/assets/app.js` -> the block in `src/assets/style.css` and its `@media print` entry -> `App::show`'s `None` arm, which fills the reopen button's label. `the_empty_state_is_wired_up` holds the three files together |
| The diagram viewer | `#viewer` in `src/assets/shell.html` -> the viewer section of `src/assets/app.js` -> its block in `src/assets/style.css` and `#viewer` in the `@media print` list. `the_diagram_viewer_is_wired_up` holds the three together. Copying as a PNG is the picture section of `app.js`; the font the picture carries comes from `diagram_font` in `src/protocol.rs`. On GTK the picture goes to the clipboard from `src/clipboard.rs`, over the `copy-picture` message, and `App::quit` keeps the process alive while it is still there; `clipboard::COPIED_BY` is what tells the page which way to copy |
| A new comrak extension | `Renderer::new` in `src/render.rs`, styling in `src/assets/style.css`, plus a test |
| A newer KaTeX | `src/assets/katex/README.md` has the commands, the three properties the bundle has to keep, and the fonts to re-fetch |
| Colours or typography | `src/assets/style.css`, every palette that declares the token -- `every_palette_declares_the_same_tokens` fails otherwise -- and both copies of the dark one |
| A new theme | a `:root[data-theme="..."]` block in `src/assets/style.css` with every token the light `:root` has -> the `@media print` palette list further down the same file, and, for a dark palette only, the diagram swap rules and both print diagram lists -> a constant and an arm in `syntax_css` in `src/render.rs` (inside the `@media screen` block), with the constant in `DARK_CHOSEN_ALL` or in `OTHER_LIGHT_CHOSEN` -- which one decides the diagram a page shows, so a light palette in the dark list is dark diagrams on a light page, and no test can tell which a palette is -> an entry in `#theme-menu` in `src/assets/shell.html` and in `THEMES` in `src/assets/app.js`, in the same order -> the same palette and the same menu entry in `docs/style.css` and `docs/index.html`, plus the list in the page's pre-paint script. Tests hold the ends together: `the_theme_menu_offers_every_palette_the_stylesheet_declares`, `the_landing_page_offers_the_same_themes`, `every_palette_declares_the_same_tokens`, `every_declared_palette_is_either_dark_or_light`, `every_dark_palette_prints_the_light_diagram` and `nothing_but_the_light_theme_reaches_paper` |
| A different syntax theme | the `*_THEME` constants in `src/render.rs`, one per palette |
| A new embedded asset | the `ASSETS` table in `src/protocol.rs` (`include_bytes!`), or `PACKED` beside it if it is big enough to be worth storing in gzip |
| A newer mermaid | `src/assets/mermaid/README.md` has the commands and the two properties the bundle has to keep (no `eval`, no fetching) for the CSP to stand |
| The icon | `assets/mark.svg`, then regenerate `mark.ico` and `mark.png` with the commands in `assets/README.md` — `build.rs` and `windows/mark.iss` both read the `.ico` |
| The Windows installer | `windows/mark.iss`, and the `Build the installer` step in `.github/workflows/windows.yml` |
| The Linux desktop entry | `linux/mark.desktop` and `linux/mark.xml`, installed by `install.sh` and removed by `uninstall.sh` |
| A new file association | both `windows/mark.iss` and `linux/mark.xml`, never one alone — `both_platforms_claim_the_same_file_types` fails otherwise — and it has to be an extension `MARKDOWN_EXTENSIONS` already lists, named in `docs/index.html` too |
| The landing page | `docs/index.html`, `docs/style.css`, `docs/app.js` — no build step; `docs/README.md` says why the palette is duplicated there |
| Anything in FUTURE.md | pick up the note that is already there; it says what is missing and what it costs |

## Out of scope, on purpose

A headless `--pdf`, presentation mode, a single instance that a second `mark` hands
its file to, a webview per tab. None of these were forgotten; each was
measured and deferred, and `FUTURE.md` records the reasoning. Proposing one means
picking that note back up, not starting from scratch.

Four things that were in that file have shipped: opening a document by double-clicking
it, mermaid diagrams, LaTeX formulas, and tabs. `FUTURE.md` carries none of them as work any
more -- only the paragraph each left behind -- so everything still listed there is
deferred and nothing in it is queued.
