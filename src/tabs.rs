//! The documents one window holds: a tab each, and which of them is on screen.
//!
//! There is one webview however many tabs there are. A tab is a history and a
//! place to come back to, and nothing drawn: switching to one reads its file
//! and renders it again, the way a reload does. A webview per tab would switch
//! without redrawing, and would cost a WebKit process each, plus the theme,
//! the zoom and the remembered window kept in step between them.
//!
//! Nothing here touches the window or the page, which is what lets the
//! bookkeeping be tested: `App` in main.rs cannot be built without a display.

use std::path::{Path, PathBuf};

/// Where the reader should end up after the page is replaced.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    /// Stay put -- used for reloads, so saving does not lose your place.
    Keep,
    Top,
    /// At the heading a link named along with the file: `section` in
    /// `other.md#section`. Still percent-encoded, as the link had it; the page
    /// decodes it. One that names no heading lands at the top.
    Fragment(String),
    /// Where a tab was when the reader left it, in the page's own pixels. The
    /// page measured it and the page applies it, so nothing here needs to know
    /// what a pixel is.
    Offset(f64),
}

/// One tab: the documents it has walked through, and where it stands in them.
#[derive(Debug)]
pub struct Tab {
    /// What the page knows this tab by, for as long as the tab lives. A place
    /// in the strip will not do: places change with every drag and every
    /// close, and the page keeps things per tab -- the zoom, whether the
    /// source is showing -- that have to stay with the right one. Given out
    /// by `Tabs` when the tab joins it, and nothing before that.
    id: u64,
    history: Vec<PathBuf>,
    cursor: usize,
    /// True while the tab shows the empty state rather than a document.
    ///
    /// Closing leaves `history` and `cursor` exactly as they were, so reopening
    /// what Esc just put away is this field going back to false -- and closing
    /// from the middle of a history comes back to the middle of it. It is true
    /// whenever `history` is empty, which is where a new tab starts.
    closed: bool,
    /// Where to land the next time this tab comes on screen. Set on the way
    /// out, to where the reader was, and taken on the way back in. A tab opened
    /// behind the others starts with the heading its link named, since nothing
    /// has scrolled it yet.
    resume: Placement,
}

impl Tab {
    /// A tab with nothing in it, showing the empty state.
    pub fn empty() -> Self {
        Self {
            id: 0,
            history: Vec::new(),
            cursor: 0,
            closed: true,
            resume: Placement::Top,
        }
    }

    /// A tab on one document, to be shown at `resume` when it is first looked at.
    pub fn holding(path: PathBuf, resume: Placement) -> Self {
        Self {
            id: 0,
            history: vec![path],
            cursor: 0,
            closed: false,
            resume,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// The document this tab shows, or `None` in the empty state.
    pub fn current(&self) -> Option<&Path> {
        if self.closed {
            None
        } else {
            self.last()
        }
    }

    /// The entry at the cursor whether or not it is on screen: the document
    /// showing, or the one Esc just closed and the empty state offers back.
    pub fn last(&self) -> Option<&Path> {
        self.history.get(self.cursor).map(PathBuf::as_path)
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn can_go_back(&self) -> bool {
        !self.closed && self.cursor > 0
    }

    pub fn can_go_forward(&self) -> bool {
        !self.closed && self.cursor + 1 < self.history.len()
    }

    /// Put a document on screen in this tab, wherever it came from.
    pub fn visit(&mut self, path: PathBuf) {
        let same = self.last() == Some(path.as_path());

        // Coming back to the document that was closed is not a new destination:
        // the cursor does not move and nothing ahead of it is thrown away, which
        // is what makes reopening an undo. Truncating first would quietly lose
        // the forward history of a reader who closed from the middle of one.
        if !(self.closed && same) {
            // Anywhere else, a new destination truncates whatever was ahead, the
            // way a browser does. On an empty history the truncate does nothing
            // and the push is the first entry, so the two need no telling apart.
            self.history.truncate(self.cursor + 1);
            if !same {
                self.history.push(path);
                self.cursor = self.history.len() - 1;
            }
        }
        self.closed = false;
    }

    /// Put the document away, and say whether there was one to put away. The
    /// history is left alone, so reopening has something exact to come back to.
    pub fn close(&mut self) -> bool {
        !std::mem::replace(&mut self.closed, true)
    }

    /// Walk the history, and say whether there was anywhere to go.
    pub fn step(&mut self, delta: isize) -> bool {
        // The bar's arrows are disabled in the empty state, but Alt Left is not.
        if self.closed {
            return false;
        }
        match self.cursor.checked_add_signed(delta) {
            Some(target) if target < self.history.len() => {
                self.cursor = target;
                true
            }
            _ => false,
        }
    }
}

/// What closing a tab did to the window, which decides how much of it has to
/// be drawn again.
#[derive(Debug, PartialEq)]
pub enum Closed {
    /// No such tab. The page counts its own tabs, so this is a message that
    /// arrived after the strip it was sent from had already changed.
    Nothing,
    /// A tab behind the one on screen: only the strip changes.
    Behind,
    /// The tab on screen. Another has taken its place and is to be shown here.
    Shown(Placement),
    /// The only tab there is. A window always has one, so it is the document
    /// that closes instead, and that is the caller's to do.
    Only,
}

/// Which tabs a close is about, counted from the tab the reader pointed at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scope {
    /// That tab and no other.
    This,
    /// Every tab but that one.
    Others,
    /// The tabs after it in the strip.
    Right,
    /// The tabs before it.
    Left,
    /// All of them, that one included.
    All,
}

impl Scope {
    /// The word the page uses for it. An unknown word is no scope at all:
    /// closing tabs is not something to guess at.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "this" => Some(Self::This),
            "others" => Some(Self::Others),
            "right" => Some(Self::Right),
            "left" => Some(Self::Left),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Where a document the reader asked for should go.
#[derive(Debug, PartialEq)]
pub enum Opening {
    /// A tab is showing it already: bring that tab forward.
    Forward(usize),
    /// Nowhere has it. It opens in the tab on screen, or in a new one, as
    /// the caller was asked.
    Fresh,
}

/// Where a dragged tab lands: its new place in the strip.
///
/// `slots` is every tab as the page had drawn it when the drag began, left
/// edge and width, in order; `from` is the tab that was dragged and `by` how
/// far the pointer carried it. `None` when that describes no strip at all.
///
/// The page works the same thing out for itself while the drag goes on,
/// because the tabs being passed have to slide aside as it happens and a
/// question to Rust on every movement of the pointer would arrive late. This
/// is the copy that decides where the tab ends up, and the one with tests.
pub fn landing(slots: &[(f64, f64)], from: usize, by: f64) -> Option<usize> {
    let &(left, width) = slots.get(from)?;
    if !by.is_finite() || slots.iter().any(|(l, w)| !l.is_finite() || !w.is_finite()) {
        return None;
    }
    let (first, _) = slots[0];
    let (last_left, last_width) = slots[slots.len() - 1];

    // Held inside the strip: past either end there is no place to land.
    let furthest = (last_left + last_width - left - width).max(first - left);
    let by = by.clamp(first - left, furthest);

    // A neighbour is passed once the edge of the dragged tab that leads the
    // way is over its middle. The leading edge and not the tab's own middle:
    // held inside the strip, its middle can reach the middle of the first and
    // the last tab and never cross it, and those two would be the places
    // nothing could be dragged to.
    let leading = left + by;
    let trailing = leading + width;
    let middle = |&(l, w): &(f64, f64)| l + w / 2.0;

    let passed_left = slots[..from].iter().filter(|slot| leading < middle(slot)).count();
    let passed_right = slots[from + 1..].iter().filter(|slot| trailing > middle(slot)).count();
    Some(from - passed_left + passed_right)
}

/// Every tab of the window, in the order the strip draws them. Never empty.
#[derive(Debug)]
pub struct Tabs {
    tabs: Vec<Tab>,
    active: usize,
    /// The id the next tab gets. Counted up and never reused, so that
    /// whatever the page kept for a closed tab can never be taken for a new
    /// one's.
    next_id: u64,
}

impl Tabs {
    /// One tab, on the document the command line named or on nothing.
    pub fn new(first: Option<PathBuf>) -> Self {
        let mut tabs = Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
        };
        tabs.push(match first {
            Some(path) => Tab::holding(path, Placement::Top),
            None => Tab::empty(),
        });
        tabs
    }

    fn push(&mut self, mut tab: Tab) {
        tab.id = self.next_id;
        self.next_id += 1;
        self.tabs.push(tab);
    }

    pub fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter()
    }

    /// A tab behind the others, at the end of the strip. What is on screen
    /// does not change: this is a link set aside to be read later.
    pub fn add_behind(&mut self, tab: Tab) {
        self.push(tab);
    }

    /// A tab at the end of the strip, and on screen. `left_at` is where the
    /// reader was in the one it takes over from.
    pub fn add_shown(&mut self, tab: Tab, left_at: f64) {
        self.tabs[self.active].resume = Placement::Offset(left_at);
        self.push(tab);
        self.active = self.tabs.len() - 1;
    }

    /// Bring a tab on screen. Returns where to land in it, or `None` when
    /// there is nothing to do: no such tab, or the one already showing.
    pub fn select(&mut self, index: usize, left_at: f64) -> Option<Placement> {
        if index == self.active || index >= self.tabs.len() {
            return None;
        }
        self.tabs[self.active].resume = Placement::Offset(left_at);
        self.active = index;
        Some(self.take_resume())
    }

    /// The first tab with this document on screen in it, if there is one.
    /// What a tab has behind it in its history does not count: the reader
    /// asked for the document, and that tab is not showing it.
    pub fn showing(&self, path: &Path) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.current() == Some(path))
    }

    /// Where a file the reader named outright should open -- one chosen in
    /// the dialog or dropped on the window. Another tab that shows it comes
    /// forward. The tab on screen showing it is not somewhere else to go:
    /// the file is read again where it is, as a reload would.
    pub fn opening(&self, path: &Path) -> Opening {
        match self.showing(path) {
            Some(index) if index != self.active => Opening::Forward(index),
            _ => Opening::Fresh,
        }
    }

    /// The same question for a link sent to a tab of its own. Here the tab
    /// on screen counts too: a second tab on the document being read is the
    /// duplicate this exists to avoid.
    pub fn opening_aside(&self, path: &Path) -> Opening {
        match self.showing(path) {
            Some(index) => Opening::Forward(index),
            None => Opening::Fresh,
        }
    }

    /// Take a tab from one place in the strip and put it at another, and say
    /// whether anything moved. The tab on screen stays on screen wherever the
    /// move leaves it, its own included.
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && self.active <= to {
            self.active - 1
        } else if to <= self.active && self.active < from {
            self.active + 1
        } else {
            self.active
        };
        true
    }

    /// Close the tabs a menu entry named, counted from the tab at `index`.
    pub fn close_scope(&mut self, index: usize, scope: Scope) -> Closed {
        if index >= self.tabs.len() {
            return Closed::Nothing;
        }
        if scope == Scope::This {
            return self.close(index);
        }
        let keep = |at: usize| match scope {
            Scope::Others => at == index,
            Scope::Right => at <= index,
            Scope::Left => at >= index,
            Scope::This | Scope::All => false,
        };

        if scope == Scope::All {
            // A window always has a tab, so closing every one leaves a new,
            // empty one -- unless that is all there was, and nothing changed.
            if self.tabs.len() == 1 && self.tabs[0].history.is_empty() {
                return Closed::Nothing;
            }
            self.tabs.clear();
            self.push(Tab::empty());
            self.active = 0;
            return Closed::Shown(Placement::Top);
        }

        let before = self.tabs.len();
        let active_kept = keep(self.active);
        // Where the two tabs that matter end up once the others are gone: as
        // many places along as there are kept tabs before them.
        let place = |of: usize| (0..of).filter(|at| keep(*at)).count();
        let (active, pointed) = (place(self.active), place(index));

        let mut at = 0;
        self.tabs.retain(|_| {
            at += 1;
            keep(at - 1)
        });
        if self.tabs.len() == before {
            return Closed::Nothing;
        }
        if active_kept {
            self.active = active;
            return Closed::Behind;
        }
        // The tab on screen was among those closed. The one the reader pointed
        // at is the one they said to keep, so it is the one to show.
        self.active = pointed;
        Closed::Shown(self.take_resume())
    }

    pub fn close(&mut self, index: usize) -> Closed {
        if index >= self.tabs.len() {
            return Closed::Nothing;
        }
        if self.tabs.len() == 1 {
            return Closed::Only;
        }
        self.tabs.remove(index);
        if index == self.active {
            // The one that slid into its place, or the new last one: the
            // neighbour to the right, as a browser picks, while there is one.
            self.active = index.min(self.tabs.len() - 1);
            return Closed::Shown(self.take_resume());
        }
        // Everything after the gap moved one to the left, the tab on screen
        // included when it was among them.
        if index < self.active {
            self.active -= 1;
        }
        Closed::Behind
    }

    /// Where the tab now on screen was left. Taken rather than read: once the
    /// tab is showing, the page is what knows where the reader is.
    fn take_resume(&mut self) -> Placement {
        std::mem::replace(&mut self.tabs[self.active].resume, Placement::Top)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    fn names(tabs: &Tabs) -> Vec<String> {
        tabs.iter()
            .map(|tab| match tab.current() {
                Some(path) => path.display().to_string(),
                None => "-".to_string(),
            })
            .collect()
    }

    #[test]
    fn a_new_destination_drops_what_was_ahead() {
        let mut tab = Tab::holding(path("a.md"), Placement::Top);
        tab.visit(path("b.md"));
        tab.visit(path("c.md"));
        assert!(tab.step(-1) && tab.step(-1));
        assert_eq!(tab.current(), Some(Path::new("a.md")));

        tab.visit(path("d.md"));
        assert_eq!(tab.current(), Some(Path::new("d.md")));
        assert!(!tab.can_go_forward(), "b.md and c.md are still ahead");
        assert!(tab.can_go_back());
        assert!(!tab.step(1));
    }

    #[test]
    fn reopening_a_closed_document_keeps_the_history_around_it() {
        let mut tab = Tab::holding(path("a.md"), Placement::Top);
        tab.visit(path("b.md"));
        tab.visit(path("c.md"));
        assert!(tab.step(-1));

        assert!(tab.close());
        assert!(!tab.close(), "closing twice closed something twice");
        assert_eq!(tab.current(), None);
        assert_eq!(tab.last(), Some(Path::new("b.md")));
        assert!(!tab.step(-1), "the history walked behind the empty state");

        tab.visit(path("b.md"));
        assert_eq!(tab.current(), Some(Path::new("b.md")));
        assert!(tab.can_go_back() && tab.can_go_forward());
    }

    #[test]
    fn a_tab_comes_back_where_it_was_left() {
        let mut tabs = Tabs::new(Some(path("a.md")));
        tabs.add_behind(Tab::holding(
            path("b.md"),
            Placement::Fragment("section".to_string()),
        ));
        assert_eq!(tabs.active_index(), 0, "a tab opened behind took over");

        // The first look at it lands on the heading its link named.
        assert_eq!(
            tabs.select(1, 320.0),
            Some(Placement::Fragment("section".to_string()))
        );
        assert_eq!(tabs.select(0, 75.0), Some(Placement::Offset(320.0)));
        // And after that, wherever the reader had got to.
        assert_eq!(tabs.select(1, 0.0), Some(Placement::Offset(75.0)));
    }

    #[test]
    fn selecting_the_tab_on_screen_or_none_at_all_does_nothing() {
        let mut tabs = Tabs::new(Some(path("a.md")));
        tabs.add_behind(Tab::holding(path("b.md"), Placement::Top));

        assert_eq!(tabs.select(0, 10.0), None);
        assert_eq!(tabs.select(7, 10.0), None);
        assert_eq!(tabs.active_index(), 0);
    }

    #[test]
    fn a_new_tab_is_shown_and_remembers_the_one_it_covered() {
        let mut tabs = Tabs::new(Some(path("a.md")));
        tabs.add_shown(Tab::empty(), 512.0);

        assert_eq!(tabs.active_index(), 1);
        assert!(tabs.active().is_closed());
        assert_eq!(tabs.select(0, 0.0), Some(Placement::Offset(512.0)));
    }

    #[test]
    fn closing_keeps_the_tab_on_screen_on_screen() {
        let mut tabs = Tabs::new(Some(path("a.md")));
        for name in ["b.md", "c.md", "d.md"] {
            tabs.add_behind(Tab::holding(path(name), Placement::Top));
        }
        tabs.select(2, 0.0);

        // Before it: the strip shifts, and the cursor has to follow.
        assert_eq!(tabs.close(0), Closed::Behind);
        assert_eq!(tabs.active().current(), Some(Path::new("c.md")));
        // After it: nothing to follow.
        assert_eq!(tabs.close(2), Closed::Behind);
        assert_eq!(tabs.active().current(), Some(Path::new("c.md")));
        assert_eq!(names(&tabs), ["b.md", "c.md"]);
    }

    #[test]
    fn closing_the_tab_on_screen_shows_its_neighbour() {
        let mut tabs = Tabs::new(Some(path("a.md")));
        for name in ["b.md", "c.md"] {
            tabs.add_behind(Tab::holding(path(name), Placement::Top));
        }
        tabs.select(1, 0.0);
        tabs.select(2, 40.0);
        tabs.select(1, 0.0);

        // The one to the right while there is one, where it was left.
        assert_eq!(tabs.close(1), Closed::Shown(Placement::Offset(0.0)));
        assert_eq!(tabs.active().current(), Some(Path::new("c.md")));
        // And the one to the left once there is not.
        assert!(matches!(tabs.close(1), Closed::Shown(_)));
        assert_eq!(tabs.active().current(), Some(Path::new("a.md")));
    }

    fn four() -> Tabs {
        let mut tabs = Tabs::new(Some(path("a.md")));
        for name in ["b.md", "c.md", "d.md"] {
            tabs.add_behind(Tab::holding(path(name), Placement::Top));
        }
        tabs
    }

    #[test]
    fn a_document_already_open_is_found_in_its_tab() {
        let mut tabs = four();
        assert_eq!(tabs.showing(Path::new("c.md")), Some(2));
        assert_eq!(tabs.showing(Path::new("z.md")), None);

        // Closed, or left behind in the history, it is not on screen there.
        tabs.select(2, 0.0);
        tabs.active_mut().visit(path("e.md"));
        assert_eq!(tabs.showing(Path::new("c.md")), None);
        tabs.active_mut().close();
        assert_eq!(tabs.showing(Path::new("e.md")), None);
    }

    #[test]
    fn a_file_already_open_goes_to_its_tab_and_not_to_a_second_one() {
        let mut tabs = four();
        tabs.select(1, 0.0);

        assert_eq!(tabs.opening(Path::new("d.md")), Opening::Forward(3));
        assert_eq!(tabs.opening(Path::new("z.md")), Opening::Fresh);
        // The tab on screen: chosen again it is read again in place, and
        // sent aside it is still the one tab that has it.
        assert_eq!(tabs.opening(Path::new("b.md")), Opening::Fresh);
        assert_eq!(tabs.opening_aside(Path::new("b.md")), Opening::Forward(1));
        assert_eq!(tabs.opening_aside(Path::new("d.md")), Opening::Forward(3));
        assert_eq!(tabs.opening_aside(Path::new("z.md")), Opening::Fresh);
    }

    /// Four tabs of a hundred pixels, the strip starting at twenty.
    fn strip() -> Vec<(f64, f64)> {
        (0..4).map(|at| (20.0 + 100.0 * f64::from(at), 100.0)).collect()
    }

    #[test]
    fn a_tab_lands_past_every_neighbour_its_leading_edge_crossed() {
        let slots = strip();

        assert_eq!(landing(&slots, 1, 0.0), Some(1));
        // Not yet over the middle of the next one, and then over it.
        assert_eq!(landing(&slots, 1, 49.0), Some(1));
        assert_eq!(landing(&slots, 1, 51.0), Some(2));
        assert_eq!(landing(&slots, 1, 151.0), Some(3));
        // And the other way.
        assert_eq!(landing(&slots, 2, -49.0), Some(2));
        assert_eq!(landing(&slots, 2, -51.0), Some(1));
        assert_eq!(landing(&slots, 2, -151.0), Some(0));
    }

    /// The bug this was written after: measured by its own middle, a tab held
    /// inside the strip could never be dragged to either end of it.
    #[test]
    fn a_tab_can_be_dragged_to_either_end_of_the_strip() {
        let slots = strip();

        for from in 0..4 {
            // As far as the pointer can carry it, and well beyond.
            for far in [300.0, 5000.0] {
                assert_eq!(landing(&slots, from, -far), Some(0), "from {from}");
                assert_eq!(landing(&slots, from, far), Some(3), "from {from}");
            }
        }
        // Exactly at the edge, where the clamp holds it.
        assert_eq!(landing(&slots, 1, -100.0), Some(0));
        assert_eq!(landing(&slots, 2, 100.0), Some(3));
    }

    #[test]
    fn tabs_of_different_widths_are_passed_at_their_own_middles() {
        // A wide tab between two narrow ones.
        let slots = [(0.0, 40.0), (40.0, 200.0), (240.0, 40.0)];

        assert_eq!(landing(&slots, 0, 59.0), Some(0));
        assert_eq!(landing(&slots, 0, 101.0), Some(1));
        assert_eq!(landing(&slots, 0, 240.0), Some(2));
        assert_eq!(landing(&slots, 2, -99.0), Some(2));
        assert_eq!(landing(&slots, 2, -101.0), Some(1));
        // The wide one reaches the ends with room to spare.
        assert_eq!(landing(&slots, 1, -40.0), Some(0));
        assert_eq!(landing(&slots, 1, 40.0), Some(2));
    }

    #[test]
    fn a_drag_that_describes_no_strip_lands_nowhere() {
        let slots = strip();

        assert_eq!(landing(&slots, 4, 10.0), None);
        assert_eq!(landing(&[], 0, 10.0), None);
        assert_eq!(landing(&slots, 1, f64::NAN), None);
        assert_eq!(landing(&[(0.0, f64::INFINITY)], 0, 1.0), None);
        // One tab has one place to be.
        assert_eq!(landing(&[(20.0, 100.0)], 0, 400.0), Some(0));
    }

    #[test]
    fn a_moved_tab_takes_the_tab_on_screen_with_it_or_past_it() {
        // The tab on screen is the one moved.
        let mut tabs = four();
        assert!(tabs.reorder(0, 2));
        assert_eq!(names(&tabs), ["b.md", "c.md", "a.md", "d.md"]);
        assert_eq!(tabs.active().current(), Some(Path::new("a.md")));

        // A tab moves across it, one way and then the other.
        assert!(tabs.reorder(0, 3));
        assert_eq!(names(&tabs), ["c.md", "a.md", "d.md", "b.md"]);
        assert_eq!(tabs.active().current(), Some(Path::new("a.md")));
        assert!(tabs.reorder(3, 0));
        assert_eq!(names(&tabs), ["b.md", "c.md", "a.md", "d.md"]);
        assert_eq!(tabs.active().current(), Some(Path::new("a.md")));

        assert!(!tabs.reorder(1, 1));
        assert!(!tabs.reorder(1, 9));
        assert!(!tabs.reorder(9, 1));
    }

    #[test]
    fn closing_to_one_side_leaves_the_other_alone() {
        let mut tabs = four();
        tabs.select(1, 0.0);

        assert_eq!(tabs.close_scope(1, Scope::Right), Closed::Behind);
        assert_eq!(names(&tabs), ["a.md", "b.md"]);
        assert_eq!(tabs.close_scope(1, Scope::Right), Closed::Nothing);

        assert_eq!(tabs.close_scope(1, Scope::Left), Closed::Behind);
        assert_eq!(names(&tabs), ["b.md"]);
        assert_eq!(tabs.active().current(), Some(Path::new("b.md")));
    }

    #[test]
    fn closing_the_tab_on_screen_with_the_rest_shows_the_one_pointed_at() {
        let mut tabs = four();
        tabs.select(3, 0.0);
        tabs.select(0, 90.0);

        // d.md is kept and a.md, on screen, is not: d.md comes back where
        // it was left.
        assert_eq!(
            tabs.close_scope(3, Scope::Others),
            Closed::Shown(Placement::Offset(90.0))
        );
        assert_eq!(names(&tabs), ["d.md"]);

        let mut tabs = four();
        assert!(matches!(tabs.close_scope(2, Scope::Left), Closed::Shown(_)));
        assert_eq!(names(&tabs), ["c.md", "d.md"]);
        assert_eq!(tabs.active().current(), Some(Path::new("c.md")));
    }

    #[test]
    fn closing_every_tab_leaves_one_empty_one() {
        let mut tabs = four();
        assert_eq!(
            tabs.close_scope(2, Scope::All),
            Closed::Shown(Placement::Top)
        );
        assert_eq!(names(&tabs), ["-"]);
        assert_eq!(tabs.active().last(), None, "something is offered back");
        // And again, with nothing left to close.
        assert_eq!(tabs.close_scope(0, Scope::All), Closed::Nothing);

        assert_eq!(four().close_scope(1, Scope::This), Closed::Behind);
        assert_eq!(Scope::named("sideways"), None);
    }

    #[test]
    fn a_tab_keeps_its_id_and_no_other_tab_ever_gets_it() {
        let mut tabs = four();
        let ids = |tabs: &Tabs| tabs.iter().map(Tab::id).collect::<Vec<_>>();
        assert_eq!(ids(&tabs), [1, 2, 3, 4]);

        tabs.reorder(0, 3);
        assert_eq!(ids(&tabs), [2, 3, 4, 1]);
        tabs.close(1);
        tabs.add_shown(Tab::empty(), 0.0);
        assert_eq!(ids(&tabs), [2, 4, 1, 5]);

        // The tab left by closing them all is a new tab, not the old first one.
        tabs.close_scope(0, Scope::All);
        assert_eq!(ids(&tabs), [6]);
    }

    #[test]
    fn the_last_tab_is_never_taken_away() {
        let mut tabs = Tabs::new(Some(path("a.md")));

        assert_eq!(tabs.close(0), Closed::Only);
        assert_eq!(tabs.close(3), Closed::Nothing);
        assert_eq!(names(&tabs), ["a.md"]);
    }
}
