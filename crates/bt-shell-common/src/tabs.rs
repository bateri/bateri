//! Tabs of one window: the **pure** half of the tab bar. The order of the tabs, which one is
//! selected, what ⌘1…⌘9 reach and where every part of the strip sits horizontally are decided
//! here; the platform shell only builds views at these positions and calls these operations from
//! its single place that changes a window's tabs.
//!
//! It does not see a UI toolkit and has its own tests (`split`'s precedent), so a Linux shell can
//! draw the same strip from the same numbers.
//!
//! **A tab has no `bt_core::PaneUuid`.** A tab is the container of a split tree's panes;
//! `PaneUuid` is one *pane's* identity (`TERM_SESSION_ID`, `bateri://tab/<id>`, the path's word
//! notwithstanding) — a tab holds one or more of them, so the relation is one to many and nothing
//! here assumes otherwise. The identity type is generic: the shell picks whatever names its tabs.
//!
//! **A dragged tab** is pure here too: [`Grip`] turns the pointer's travel after a press into
//! "not yet a drag", "the tab is at this x and would take this place" or "it left the bar"
//! (the slop, the place and the tear-off distance are decided here once), [`Strip::slot_at`]
//! says which slot of a strip is under a point, and [`landing`] what letting go
//! comes to — a place in its own strip, a place in another window's, or a window of its own.
//!
//! **A carried pane** is read here too: [`Strip::pane_over`] says whether a point over the strip
//! means "into this tab" or "a new tab at this place", and the pane operations of [`Tabs`]
//! ([`Tabs::pane_to_tab`], [`Tabs::pane_to_new_tab`], [`Tabs::place_new`]) are the list's half
//! of the ways a pane changes tab within a window: which tab opens where, which one closes
//! because it was emptied and which one stays selected. Across windows a tab leaves and joins
//! whole ([`Tabs::close`], [`Tabs::insert_at`]); what each move comes to is `moves`'.
//!
//! Coordinates are points in the **bar's** space (the strip is laid out horizontally; the other
//! axis appears only in how far a dragged pointer is from the bar): the bar spans the window's
//! full width and its origin is the window's left edge. The title row's height is not here — it
//! is whatever AppKit reports for the window's title row, a single copy read from the window.
//!
//! **The side column** ([`Side::layout`]) is the same list stood upright, in the window's own
//! space (its origin is the window's top-left corner). Its tabs are laid along y instead of x by
//! the same arithmetic: what a point is over, how far a held tab goes, what scrolls a tab into
//! view is [`Run`]'s, called by the strip and the column alike, so the two cannot drift apart.

use std::path::PathBuf;
use std::time::Duration;

use bt_core::{HostMark, Mods, ProgramActivity, TabRunning, Worked};

use crate::program::identity::Kind;
use crate::split::Rect;
use crate::upload::End;

/// A window's tabs in strip order, and the selected one.
///
/// Invariant: a selection exists exactly when there is at least one tab. A bateri window is born
/// with one tab ([`Tabs::new`]); closing the last one leaves the model empty, which is its cue to
/// close. A host whose windows outlive their tabs keeps an empty one, and may have one born
/// without a tab ([`Tabs::empty`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tabs<K> {
    order: Vec<K>,
    selected: Option<usize>,
}

impl<K: Copy + Eq> Tabs<K> {
    /// A window's tabs at its birth: one tab, selected.
    pub fn new(first: K) -> Self {
        Self {
            order: vec![first],
            selected: Some(0),
        }
    }

    /// No tabs and nothing selected: a window that holds none yet, or no more.
    pub fn empty() -> Self {
        Self {
            order: Vec::new(),
            selected: None,
        }
    }

    /// The tabs, left to right.
    pub fn ids(&self) -> &[K] {
        &self.order
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The selected tab; `None` only when there are no tabs.
    pub fn selected(&self) -> Option<K> {
        self.selected.map(|index| self.order[index])
    }

    /// The selected tab's position in the strip.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    /// The tab's position in the strip, `None` if it is not here.
    pub fn index_of(&self, id: K) -> Option<usize> {
        self.order.iter().position(|&other| other == id)
    }

    /// Adds a tab **right of the selected one** and selects it — where ⌘T opens a tab, so the
    /// new one appears next to what the user was looking at, not at the far end. An id already
    /// here is selected instead of being added twice.
    pub fn insert(&mut self, id: K) {
        if let Some(index) = self.index_of(id) {
            self.selected = Some(index);
            return;
        }
        let index = self
            .selected
            .map_or(self.order.len(), |selected| selected + 1);
        self.order.insert(index, id);
        self.selected = Some(index);
    }

    /// Adds a tab at the **end** and leaves the selection where it was — a tab that joins from
    /// another window (Merge All Windows) does not change what this window shows; into an empty
    /// strip it is the one shown. `false` if the id is already here.
    pub fn append(&mut self, id: K) -> bool {
        if self.index_of(id).is_some() {
            return false;
        }
        self.order.push(id);
        self.selected.get_or_insert(self.order.len() - 1);
        true
    }

    /// Puts a tab **at** `index` (past the end is the end) and selects it — where a tab let go on
    /// the strip lands: the user chose the place, and the tab they carried is the one they look
    /// at. A tab already here moves instead of being added twice.
    pub fn insert_at(&mut self, id: K, index: usize) {
        if self.index_of(id).is_some() {
            self.move_to(id, index);
        } else {
            self.place(id, index);
        }
        self.select(id);
    }

    /// Puts a tab at `index` (past the end is the end) and leaves the selection on the tab it was
    /// on. Only for an id that is not here.
    fn place(&mut self, id: K, index: usize) {
        let at = index.min(self.order.len());
        self.order.insert(at, id);
        // The selection is an index into the order: it follows its tab past the new one.
        match self.selected.as_mut() {
            Some(selected) if *selected >= at => *selected += 1,
            Some(_) => {}
            None => self.selected = Some(at),
        }
    }

    /// Removes a tab; `false` if it was not here. Closing the selected tab selects its **right**
    /// neighbour, or the left one when it was the last — the tab that slides under the pointer
    /// that just closed it. Closing another tab leaves the selection on the same tab.
    pub fn close(&mut self, id: K) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.order.remove(index);
        self.selected = match self.selected {
            _ if self.order.is_empty() => None,
            Some(selected) if selected == index => Some(index.min(self.order.len() - 1)),
            Some(selected) if selected > index => Some(selected - 1),
            other => other,
        };
        true
    }

    /// Selects a tab; `true` if the selection changed (an absent id or the selected one is a
    /// no-op).
    pub fn select(&mut self, id: K) -> bool {
        match self.index_of(id) {
            Some(index) if self.selected != Some(index) => {
                self.selected = Some(index);
                true
            }
            _ => false,
        }
    }

    /// Moves a tab to `index` (clamped to the last position); the selection stays on the same
    /// tab. `true` if the order changed.
    pub fn move_to(&mut self, id: K, index: usize) -> bool {
        let Some(from) = self.index_of(id) else {
            return false;
        };
        let to = index.min(self.order.len() - 1);
        if from == to {
            return false;
        }
        let selected = self.selected();
        let moved = self.order.remove(from);
        self.order.insert(to, moved);
        self.selected = selected.and_then(|id| self.index_of(id));
        true
    }

    /// A pane of tab `source` went into tab `target` of this window; `emptied` says it was
    /// `source`'s last. The pane going in changes nothing here — the tab it went into is not
    /// selected by it — but an emptied `source` closes. If it was the selected one the tab the
    /// pane went to is selected in its place, not the neighbour a plain close would pick: the
    /// pane's new place is what the user follows. `true` if `source` was removed (the shell then
    /// tears the tab down).
    ///
    /// A whole tab taken into another as panes is the same event with `emptied`.
    pub fn pane_to_tab(&mut self, source: K, emptied: bool, target: K) -> bool {
        if !emptied
            || source == target
            || self.index_of(source).is_none()
            || self.index_of(target).is_none()
        {
            return false;
        }
        let selected = self.selected() == Some(source);
        self.close(source);
        if selected {
            self.select(target);
        }
        true
    }

    /// A pane of tab `source`, which holds `panes` of them, was let go between the tabs at `gap`
    /// (the tab it goes before; `len` is the end). From a tab with several panes it becomes a new
    /// tab `new` at that place — **not** selected, the user stays where they were
    /// ([`NewTab::Created`]; the shell makes the tab). A tab's only pane is the tab: letting it go
    /// between tabs moves the tab to that place, name and identity and all, and `new` is not used
    /// ([`NewTab::Reordered`], or [`NewTab::Unchanged`] when the place is its own).
    pub fn pane_to_new_tab(&mut self, source: K, panes: usize, new: K, gap: usize) -> NewTab {
        let Some(from) = self.index_of(source) else {
            return NewTab::Unchanged;
        };
        if panes <= 1 {
            return if self.move_to(source, gap_to_index(from, gap)) {
                NewTab::Reordered
            } else {
                NewTab::Unchanged
            };
        }
        if self.index_of(new).is_some() {
            return NewTab::Unchanged;
        }
        self.place(new, gap);
        NewTab::Created
    }

    /// A new tab `new` before tab number `gap` (`len` is the end), the selection left where it
    /// was — a pane of this window let go between its tabs, once [`Self::pane_to_new_tab`] has
    /// said it makes one. `false` if the id is already here.
    pub fn place_new(&mut self, new: K, gap: usize) -> bool {
        if self.index_of(new).is_some() {
            return false;
        }
        self.place(new, gap);
        true
    }

    /// The tab Show Next Tab (`forward`) or Show Previous Tab selects: the selected tab's
    /// neighbour, wrapping around at both ends. With one tab it is that tab.
    pub fn adjacent(&self, forward: bool) -> Option<K> {
        let selected = self.selected?;
        let count = self.order.len();
        let index = if forward {
            (selected + 1) % count
        } else {
            (selected + count - 1) % count
        };
        Some(self.order[index])
    }

    /// The tab a Select Tab ▸ item reaches ([`tab_index`]).
    pub fn by_shortcut(&self, tag: u8) -> Option<K> {
        tab_index(tag, self.order.len()).map(|index| self.order[index])
    }
}

/// The Select Tab ▸ item's `tag` + tab count → index of the tab to select.
///
/// ⌘1…⌘8 is the nth tab, `None` if absent (no-op); ⌘9 is the **last** tab —
/// the shared rule of Safari, Terminal.app and browsers: with more than nine
/// tabs too the last one is reached with a single key.
pub fn tab_index(tag: u8, count: usize) -> Option<usize> {
    match tag {
        1..=8 => Some(usize::from(tag) - 1).filter(|&index| index < count),
        9 => count.checked_sub(1),
        _ => None,
    }
}

/// The shortcut hint a tab shows while the modifiers of Select Tab (`mods`, ⌘ until the file
/// says otherwise) are held: `⌘n` on the first eight, `⌘9` on the last one when it is past them,
/// nothing on the tabs in between — exactly the tabs [`tab_index`] reaches, each with the key
/// that reaches it.
pub fn shortcut_hint(index: usize, count: usize, mods: Mods) -> Option<String> {
    shortcut_digit(index, count).map(|digit| crate::shortcuts::digit_glyphs(mods, digit))
}

/// The digit of [`shortcut_hint`]: the key that reaches the tab at `index` with Select Tab's
/// modifiers. The Show All
/// Tabs list gives its rows the same keys.
pub fn shortcut_digit(index: usize, count: usize) -> Option<u8> {
    if index >= count {
        return None;
    }
    match index {
        0..=7 => u8::try_from(index + 1).ok(),
        _ if index + 1 == count => Some(9),
        _ => None,
    }
}

/// The name a rename field's text asks a tab to carry: the draft without the whitespace round it,
/// and no name at all when that is empty or says what the tab's own title (`automatic`) already
/// says — emptying the field, or typing the title back, returns the tab to its title.
pub fn custom_name(draft: &str, automatic: &str) -> Option<String> {
    let name = draft.trim();
    (!name.is_empty() && name != automatic.trim()).then(|| name.to_owned())
}

/// A window's title as the system lists it — the Dock icon's menu, the Window menu — at most
/// `max` wide as `width` measures it: whole when it fits, otherwise cut where it still fits with a
/// trailing "…". Those lists are as wide as their longest title and a program's title can be a
/// whole sentence; a cap keeps them at one width, whatever runs.
///
/// The cut falls between characters, never inside one, and takes back what would dangle before
/// the "…": a space, or the joiner or variation selector of an emoji it split.
pub fn fit_title(title: &str, max: f64, width: impl Fn(&str) -> f64) -> String {
    if width(title) <= max {
        return title.to_owned();
    }
    let cut = |chars: usize| -> String {
        let end = title
            .char_indices()
            .nth(chars)
            .map_or(title.len(), |(at, _)| at);
        let kept = title[..end].trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}')
        });
        format!("{kept}…")
    };
    // The longest cut that fits: a width grows with what it holds.
    let (mut fits, mut over) = (0, title.chars().count());
    while over - fits > 1 {
        let middle = (fits + over) / 2;
        if width(&cut(middle)) <= max {
            fits = middle;
        } else {
            over = middle;
        }
    }
    cut(fits)
}

/// The `tag` a menu item carries for tab `id` — the chip's context menu acts on the chip it was
/// opened on, not the selected tab. Zero is "no tab", which the menu bar's items carry and which
/// then means the selected one; ids count from zero, so the tag is the id plus one.
pub fn menu_tag(id: u64) -> isize {
    isize::try_from(id.saturating_add(1)).unwrap_or(isize::MAX)
}

/// [`menu_tag`]'s inverse: the tab a `tag` names, `None` for zero and anything below it.
pub fn tab_of_menu_tag(tag: isize) -> Option<u64> {
    u64::try_from(tag).ok()?.checked_sub(1)
}

/// The role of a Show All Tabs row's status dot for what its tab reports: a running command and
/// a transfer in `accent`, a question in `warning`, a failure in `error`, a success in `success`
/// — the colours the chip's own indicators wear.
pub fn list_dot(indicator: Indicator) -> Tone {
    match indicator {
        Indicator::Running | Indicator::Uploading => Tone::Accent,
        Indicator::Question => Tone::Warning,
        Indicator::Failed => Tone::Error,
        Indicator::Finished => Tone::Success,
    }
}

/// Space between two neighbouring rows of the side column, and between a row and what stands
/// next to it there.
pub const GAP: f64 = 2.0;

/// Space between two neighbouring chips in the title row's strip; the separator stands in its
/// middle.
pub const CHIP_GAP: f64 = 6.0;

/// The widest a tab gets: a few tabs in a wide window do not stretch across it.
pub const MAX_WIDTH: f64 = 184.0;

/// The narrowest a tab gets; past this the strip scrolls instead of shrinking the tabs further,
/// so a title stays readable.
pub const MIN_WIDTH: f64 = 120.0;

/// Empty space always kept between the last tab and the buttons on the right, with [`EDGE`]
/// beside it: the visible gap from the last tab to the leftmost button is 40 pt = 32 + 8. The
/// window is moved from there; tabs shrink before giving it up — a grip the pointer finds
/// without aiming.
pub const DRAG_MARGIN: f64 = 32.0;

/// Side of a square button on the right of the bar (`+`, Show All Tabs, the settings warning).
pub const BUTTON: f64 = 28.0;

/// Space between the window's right edge and `+` where the window's corner is square or small
/// ([`Fit::of`]), and between the drag margin and the leftmost button.
pub const EDGE: f64 = 8.0;

/// The bar's buttons' corner radius where the window's corner is square or small ([`Fit::of`]), and
/// a row's in a list that is not a tab's (Show All Tabs' machines).
pub const BUTTON_RADIUS: f64 = 7.0;

/// A tab's face's corner radius, a chip's in the strip and a row's in the side column alike, on the
/// curve [`corner_point`] draws.
pub const ROW_RADIUS: f64 = 14.0;

/// How square the corners of a tab's face and of a tile are: a corner is the superellipse
/// `|x|^n + |y|^n = 1` with `n = 2^CORNER_SHAPE`, where 1 is a circle and more is squarer. AppKit
/// has no such curve, so it is drawn from [`corner_point`].
pub const CORNER_SHAPE: f64 = 1.5;

/// The point of a corner's curve `angle` radians round its centre, on a corner of radius 1. Its
/// signs are the angle's: the same four quarters a circle's are.
pub fn corner_point(angle: f64) -> (f64, f64) {
    let power = 2.0 / 2.0_f64.powf(CORNER_SHAPE);
    let along = |value: f64| value.signum() * value.abs().powf(power);
    (along(angle.cos()), along(angle.sin()))
}

/// A tab's height: a chip in the strip and a row in the side column are both this high.
pub const TAB_HEIGHT: f64 = 30.0;

/// Space between two neighbouring buttons on the right.
pub const BUTTON_GAP: f64 = 4.0;

/// Side of the square a tab's icon is centred in, left of its title: the shell keeps the badge's
/// room above and below it, a chip high. The tile stands at its middle ([`TILE_HEIGHT`]), and
/// without icons the small indicator ([`INDICATOR_SIDE`]).
pub const ICON_SIDE: f64 = 16.0;

/// The tile a tab sets its program's mark on, like an application's icon: wider than high, and
/// taller than [`ICON_SIDE`] — a tile of that square reads as a small grey patch, and the mark on
/// it smaller still. It stands at the square's middle.
pub const TILE_WIDTH: f64 = 22.0;
pub const TILE_HEIGHT: f64 = 18.0;

/// How far each further edge of a deck peeks out beyond the one in front of it: the tile of the
/// focused pane stands at the left and the empty edges of the tab's other panes follow to its
/// right, each [`DECK_STEP`] further.
pub const DECK_STEP: f64 = 4.0;

/// The most edges a deck shows behind its front tile; a tab of more panes shows no more.
pub const DECK_EDGES: usize = 2;

/// How much smaller each card of a deck is than the one in front of it: the front card is the
/// icon's own size and the ones behind fall back.
pub const DECK_SHRINK: f64 = 0.88;

/// How far, in degrees counter-clockwise, each card of a deck turns over the one under it: the
/// card at the back stands straight and each one laid on it leans a little further left, like
/// cards laid down by hand.
pub const DECK_TURN: f64 = 2.5;

/// Where one card of a deck sits ([`deck_card`]): its centre's distance right of the front card's
/// centre, its size as a share of the front card's and how far it turns, in degrees
/// counter-clockwise about its own centre. Every card shares the front card's middle line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeckCard {
    pub dx: f64,
    pub scale: f64,
    pub turn: f64,
}

/// The card `step` places behind the front one (0 is the front card) of a deck with `edges` cards
/// behind its front one, the front card `front` wide: each card behind is [`DECK_SHRINK`] of the
/// one in front of it and peeks out [`DECK_STEP`] beyond it on the right, so the deck takes
/// [`lead_width`]; the card at the back stands straight and each card over it turns
/// [`DECK_TURN`] further.
pub fn deck_card(front: f64, step: usize, edges: usize) -> DeckCard {
    let edges = edges.min(DECK_EDGES);
    let step = step.min(edges);
    let (mut dx, mut scale) = (0.0, 1.0);
    for _ in 0..step {
        let behind = scale * DECK_SHRINK;
        dx += DECK_STEP + front * (scale - behind) / 2.0;
        scale = behind;
    }
    DeckCard {
        dx,
        scale,
        turn: DECK_TURN * (edges - step) as f64,
    }
}

/// The label's inset from a chip's sides: room for `×` on the left, the same on the right so the
/// title stays centred (and the ⌘ hint sits there). The shell draws the chip's content inside it
/// and the shortest chip is measured against it.
pub const CHIP_PAD: f64 = 26.0;

/// Space between a tab's icon (or its deck) and its title.
pub const ICON_GAP: f64 = 6.0;

/// Side of the small indicator a tab wears before its title when it has no icon (`tab_icons =
/// false`): a question, a ring, a tick, a dot or an arrow, and nothing while the tab reports
/// nothing. It takes the place of [`lead_width`] then.
pub const INDICATOR_SIDE: f64 = 12.0;

/// How many edges peek out behind the front tile of a tab with `panes` panes: one for every pane
/// but the focused one, up to [`DECK_EDGES`]. None for a tab of one pane — it has no deck.
pub fn deck_edges(panes: usize) -> usize {
    panes.saturating_sub(1).min(DECK_EDGES)
}

/// The width the icon of a tab with `edges` deck edges takes before its title: the front tile,
/// `front` wide ([`TILE_WIDTH`]), and the edges' steps.
pub fn lead_width(front: f64, edges: usize) -> f64 {
    front + edges.min(DECK_EDGES) as f64 * DECK_STEP
}

/// Where a chip's leading element (its icon with the deck, `lead` wide) and its title sit across
/// the `inner` width (the chip less its padding on both sides), from the title's own width:
/// `(the element's x, the title's x, the title's width)`, relative to the padding's edge. With an
/// element the two are centred together and the title gives way first — the icon is never cut;
/// without one the title takes the whole width (it is centred in its frame).
pub fn title_row(inner: f64, text: f64, lead: Option<f64>) -> (Option<f64>, f64, f64) {
    let Some(lead) = lead else {
        return (None, 0.0, inner);
    };
    let room = title_room(inner, Some(lead));
    let width = text.ceil().min(room);
    let start = ((inner - (lead + ICON_GAP + width)) / 2.0).max(0.0).round();
    (Some(start), start + lead + ICON_GAP, width)
}

/// How far the end of a title fades out where it does not fit its room: the last stretch of the
/// room, the whole of it when the room is narrower.
pub const TITLE_FADE: f64 = 22.0;

/// The stretch of a title's room that fades out at its right end when the title does not fit.
pub fn title_fade(room: f64) -> f64 {
    TITLE_FADE.min(room.max(0.0))
}

/// How much of a fading title is gone `at` points into its `fade` (from where the fade starts):
/// nothing at its start, all of it at the room's end, along a smooth step. The one curve for
/// the strip's mask and every other title drawn with the strip's fade.
pub fn title_faded(at: f64, fade: f64) -> f64 {
    if fade <= 0.0 {
        return 1.0;
    }
    let t = (at / fade).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Whether a title `text` wide (as the type sets it) overflows a `room` wide place: then its end
/// fades out over [`title_fade`] and the whole of it is in the tooltip. It never moves to show the
/// rest — a title that slides leaves the tab showing only its tail. The one rule for the chips,
/// the side rows and the group button; the fade is drawn by the shell, the arithmetic is here.
pub fn title_overflows(text: f64, room: f64) -> bool {
    room >= 1.0 && text.ceil() > room
}

/// What a title may take of the `inner` width after the leading element (`lead` wide, with its
/// [`ICON_GAP`]) — the one rule for the strip's centred title and the side column's left-aligned
/// one.
fn title_room(inner: f64, lead: Option<f64>) -> f64 {
    lead.map_or(inner, |lead| (inner - lead - ICON_GAP).max(0.0))
}

/// Width of the fade at a scrolled strip's edge, where tabs run under the edge.
pub const FADE: f64 = 28.0;

/// How far from the strip's edge a selected tab is brought when it is scrolled into view, so
/// its neighbour still peeks out and says there is more.
pub const REVEAL_MARGIN: f64 = 24.0;

/// A scroll within this distance of an end counts as at that end: a sub-point remainder must not
/// light a fade over nothing.
const SCROLL_SLACK: f64 = 1.0;

/// Where a button sits left of the button at `x`: one [`BUTTON_GAP`] away.
fn beside(x: f64) -> f64 {
    x - BUTTON_GAP - BUTTON
}

/// An extent along an axis: where it starts and how far it goes. In the strip the axis is the
/// bar's x; in the side column ([`Column`]) it is y, and `x` is then the place on that axis —
/// [`Run`] reads either the same.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub x: f64,
    pub width: f64,
}

impl Span {
    pub const fn new(x: f64, width: f64) -> Self {
        Self { x, width }
    }

    pub fn end(self) -> f64 {
        self.x + self.width
    }
}

/// What the strip is laid out from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// The bar's width — the window's.
    pub width: f64,
    /// Where the strip may start: right of the traffic lights, with breathing room. The caller
    /// reads it from the window, because the lights move (and hide in full screen).
    pub leading: f64,
    /// How many tabs. One tab is today's window: a centred title and `+` alone.
    pub count: usize,
    pub selected: usize,
    pub hovered: Option<usize>,
    pub dragged: Option<usize>,
    /// The strip's scroll, as last stored; clamped here.
    pub scroll: f64,
    /// A settings diagnostic is showing: its warning button joins the right side. With one tab
    /// the diagnostic stays beside the title instead, so this is ignored there.
    pub warning: bool,
    /// The radius of the window's own top-right corner, the one `+` sits in; 0 where the corner
    /// is square (full screen). The caller gives what it measured for its window, as the
    /// corner changes with the window's state ([`Fit::of`]).
    pub corner: f64,
}

/// How the buttons on the right meet the window's top-right corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// Space between the window's right edge and `+`.
    pub inset: f64,
    /// The buttons' corner radius.
    pub radius: f64,
}

impl Fit {
    /// The fit for a window corner of radius `corner`. `+`'s corner shares the window corner's
    /// centre across — `inset + radius == corner` — so the space round the corner does not pinch
    /// at the diagonal: with a 20 pt corner and the tabs' radius it pinched to 4.3 pt against
    /// 6 pt at the top (measured on screen). The radius gives way before the inset: it is at
    /// least a tab's, so a square or small corner keeps [`EDGE`] and the tabs' look, and at
    /// most a circle, past which a rounder corner draws `+` inwards.
    ///
    /// Up and down the button is centred in the title row, whose height is the platform's
    /// (40 pt on macOS 26.4.1, so a 6 pt top gap): with a 20 pt corner the button's corner
    /// centre sits 2 pt above the window's, and the gap runs from 6 pt at the top to [`EDGE`]
    /// at the side. Exactly concentric in a row twice the corner's radius would take a circle.
    pub fn of(corner: f64) -> Self {
        let radius = (corner - EDGE).clamp(BUTTON_RADIUS, BUTTON / 2.0);
        Self {
            inset: (corner - radius).max(EDGE),
            radius,
        }
    }
}

/// Where everything in the bar sits ([`Bar::layout`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Strip {
    /// The strip's visible extent; tabs outside it are clipped.
    pub span: Span,
    /// Every tab, scrolled; with one tab, the centred title's box.
    pub chips: Vec<Span>,
    /// Tabs no longer fit at [`MIN_WIDTH`]: the strip scrolls and Show All Tabs appears.
    pub overflow: bool,
    /// The scroll actually applied, within `0..=max_scroll`.
    pub scroll: f64,
    pub max_scroll: f64,
    /// The fades at the strip's leading and trailing edge: lit only where tabs run under it.
    pub fade_leading: bool,
    pub fade_trailing: bool,
    /// Centres of the separators that show: only between two tabs neither of which is selected,
    /// hovered, dragged or filling with a transfer ([`Bar::layout_with`]) — a lit tab already
    /// has an edge.
    pub separators: Vec<f64>,
    /// `+`, always at the right end.
    pub new_tab: f64,
    /// Show All Tabs, only when the strip overflows; left of `+`.
    pub list: Option<f64>,
    /// The settings warning, left of everything else on the right.
    pub warning: Option<f64>,
    /// How the buttons meet the window's corner: `+`'s inset and every button's radius.
    pub fit: Fit,
    /// A tab's width plus [`CHIP_GAP`]: the step from one tab to the next.
    slot: f64,
}

impl Bar {
    /// Lays the bar out — one function for every case (one tab, tabs that fit, tabs that
    /// overflow), so the strip, the buttons and the scroll can never disagree.
    ///
    /// With several tabs they share the strip evenly, at most [`MAX_WIDTH`], in whole points;
    /// the strip ends [`DRAG_MARGIN`] + [`EDGE`] left of the leftmost button. When even
    /// [`MIN_WIDTH`] does not fit, the tabs stay at that width, Show All Tabs joins the buttons
    /// (taking its space from the strip) and the strip scrolls.
    pub fn layout(&self) -> Strip {
        self.layout_with(|_| false)
    }

    /// [`Self::layout`], with tabs that are lit by something beside the selection, the pointer
    /// and a drag: `glowing(index)` for a tab whose ground fills with a transfer — it has an
    /// edge of its own, so no separator touches it either.
    pub fn layout_with(&self, glowing: impl Fn(usize) -> bool) -> Strip {
        self.laid(true, glowing)
    }

    /// [`Self::layout_with`] for a bar that a group button leads: the strip of one group's tabs,
    /// where a lone tab is a chip like any other, at its widest, and not the window's centred
    /// title. Tabs that are two or more lay out as they always do.
    pub fn layout_chips_with(&self, glowing: impl Fn(usize) -> bool) -> Strip {
        self.laid(false, glowing)
    }

    /// `titled`: a lone tab is the title, not a chip.
    fn laid(&self, titled: bool, glowing: impl Fn(usize) -> bool) -> Strip {
        let fit = Fit::of(self.corner);
        let new_tab = self.width - fit.inset - BUTTON;
        let left_of = beside;
        let strip_until = |leftmost: f64| {
            Span::new(
                self.leading,
                (leftmost - EDGE - DRAG_MARGIN - self.leading).max(0.0),
            )
        };

        if self.count == 1 && titled {
            // The title is centred on the window, as far from both edges as it must be to clear
            // the lights on the left and `+` on the right.
            let margin = self.leading.max(self.width - (new_tab - EDGE));
            return Strip {
                span: Span::new(self.leading, (new_tab - EDGE - self.leading).max(0.0)),
                chips: vec![Span::new(margin, (self.width - 2.0 * margin).max(0.0))],
                overflow: false,
                scroll: 0.0,
                max_scroll: 0.0,
                fade_leading: false,
                fade_trailing: false,
                separators: Vec::new(),
                new_tab,
                list: None,
                warning: None,
                fit,
                slot: 0.0,
            };
        }

        let count = self.count as f64;
        let shared = |span: Span| {
            ((span.width + CHIP_GAP) / count - CHIP_GAP)
                .floor()
                .min(MAX_WIDTH)
        };
        let mut list = None;
        let mut warning = self.warning.then(|| left_of(new_tab));
        let mut span = strip_until(warning.unwrap_or(new_tab));
        let mut width = if self.count == 0 {
            MAX_WIDTH
        } else {
            shared(span)
        };
        let overflow = width < MIN_WIDTH;
        if overflow {
            let shown = left_of(new_tab);
            list = Some(shown);
            warning = self.warning.then(|| left_of(shown));
            span = strip_until(warning.unwrap_or(shown));
            width = MIN_WIDTH;
        }

        let slot = width + CHIP_GAP;
        let total = (count * slot - CHIP_GAP).max(0.0);
        let max_scroll = if overflow {
            (total - span.width).max(0.0)
        } else {
            0.0
        };
        let scroll = self.scroll.clamp(0.0, max_scroll);
        let chips: Vec<Span> = (0..self.count)
            .map(|index| Span::new(span.x + index as f64 * slot - scroll, width))
            .collect();
        let lit = |index: usize| {
            index == self.selected
                || self.hovered == Some(index)
                || self.dragged == Some(index)
                || glowing(index)
        };
        let separators = (1..self.count)
            .filter(|&right| !lit(right - 1) && !lit(right))
            .map(|right| chips[right - 1].end() + CHIP_GAP / 2.0)
            .collect();
        Strip {
            span,
            chips,
            overflow,
            scroll,
            max_scroll,
            fade_leading: overflow && scroll > SCROLL_SLACK,
            fade_trailing: overflow && scroll < max_scroll - SCROLL_SLACK,
            separators,
            new_tab,
            list,
            warning,
            fit,
            slot,
        }
    }
}

impl Strip {
    /// Where Show All Tabs sits — or would, while the tabs fit and its button is not there: the
    /// list opens at that place from its shortcut too.
    pub fn list_slot(&self) -> f64 {
        self.list.unwrap_or_else(|| beside(self.new_tab))
    }

    /// The scroll that brings tab `index` into view, [`REVEAL_MARGIN`] from the edge it was
    /// beyond; the current scroll if it is already in view (or nothing scrolls).
    pub fn revealing(&self, index: usize) -> f64 {
        self.run().revealing(index)
    }

    /// The scroll after a wheel or trackpad step: the dominant axis moves the strip, positive
    /// towards the later tabs, clamped to the ends — a vertical wheel scrolls a horizontal strip
    /// too, as nothing else in the bar takes it.
    pub fn wheeled(&self, dx: f64, dy: f64) -> f64 {
        let step = if dx.abs() > dy.abs() { dx } else { dy };
        self.run().scrolled(step)
    }
}

/// A layout whose tabs a held tab can be dragged along ([`Grip`]) and a point can be read over:
/// the strip and the side column.
pub trait Laid {
    /// The layout's tabs as a [`Run`] along its axis.
    fn run(&self) -> Run<'_>;
}

impl Laid for Strip {
    /// The strip's tabs along x, laid from its leading edge.
    fn run(&self) -> Run<'_> {
        Run {
            span: self.span,
            places: &self.chips,
            overflow: self.overflow,
            scroll: self.scroll,
            max_scroll: self.max_scroll,
            slot: self.slot,
            gap: CHIP_GAP,
        }
    }
}

/// Tabs laid one after another along one axis, and the arithmetic of reading them: the place under
/// a point, what a carried pane is over, the scroll that brings a tab into view, how far a held
/// tab may go. **One copy for both lists** — the strip lays its tabs along x ([`Strip`]) and the
/// side column along y ([`Column`]) — so a rule changed here changes both. A run knows positions
/// along its axis only; what lies across it (the strip's row, the column's width) is the layout's.
#[derive(Clone, Copy, Debug)]
pub struct Run<'a> {
    /// The visible extent along the axis; places outside it are clipped.
    span: Span,
    /// Every place, scrolled: where it starts along the axis and how far it goes.
    places: &'a [Span],
    /// The places no longer fit: the run scrolls.
    overflow: bool,
    /// The scroll applied, within `0..=max_scroll`.
    scroll: f64,
    max_scroll: f64,
    /// A place's extent plus [`Run::gap`]: what the places keep between them where nothing else
    /// stands there, and 0 for a run that is not a list of tabs (the lone tab's title). The
    /// places are read where they are, not at multiples of it: a column's headers push the rows
    /// below them down.
    slot: f64,
    /// What two places keep between them: the strip's [`CHIP_GAP`], the column's [`GAP`].
    gap: f64,
}

impl Run<'_> {
    /// The scroll after a step along the axis, positive towards the later tabs, clamped to the
    /// ends.
    pub fn scrolled(&self, step: f64) -> f64 {
        (self.scroll + step).clamp(0.0, self.max_scroll)
    }

    /// The scroll that brings tab `index` into view, [`REVEAL_MARGIN`] from the edge it was
    /// beyond; the current scroll if it is already in view (or nothing scrolls).
    pub fn revealing(&self, index: usize) -> f64 {
        let Some(place) = self.places.get(index).filter(|_| self.overflow) else {
            return self.scroll;
        };
        // Where the place starts in the unscrolled content, from the run's own start.
        let left = place.x + self.scroll - self.span.x;
        let right = left + place.width;
        let target = if left < self.scroll + REVEAL_MARGIN {
            left - REVEAL_MARGIN
        } else if right > self.scroll + self.span.width - REVEAL_MARGIN {
            right - self.span.width + REVEAL_MARGIN
        } else {
            self.scroll
        };
        target.clamp(0.0, self.max_scroll)
    }

    /// The place under `at`: the slot of the run that holds that point, among `0..places.len()` —
    /// the first for a point before the run, the last from its visible end on (over the strip's
    /// buttons, in the drag margin, below the column's last row). A place holds its own extent
    /// and the [`Run::gap`] after it, and so everything between it and the next place — a column's
    /// header belongs to the row below it, so a point over a header is over that row's place. It
    /// is a function of the layout and `at` alone, so a tab carried over a run can be placed by
    /// it while the run is laid out **with room made** at the answer: the room opens where the
    /// pointer is, and moves nothing the answer depends on.
    pub fn slot_at(&self, at: f64) -> usize {
        let last = self.places.len().saturating_sub(1);
        if self.slot <= 0.0 || at < self.span.x {
            return 0;
        }
        if at >= self.span.end() {
            // Past the run's visible end, over the buttons or the drag margin: the end of the
            // tabs, whichever of them are scrolled in view.
            return last;
        }
        self.places
            .iter()
            .position(|place| at < place.end() + self.gap)
            .unwrap_or(last)
    }

    /// What a carried pane at `at` is over: the middle of a tab ([`TAB_CORE_FROM`] to
    /// [`TAB_CORE_TO`] of its extent, both ends in) means that tab; the edge of a tab, the gap
    /// between two tabs and anywhere else along the run mean a new tab, at the place of the tabs'
    /// centres the point stands between. Before the run's visible extent is the first place and
    /// past it the end, as for [`Run::slot_at`]. A lone tab's title is a tab like the rest.
    pub fn pane_over(&self, at: f64) -> PaneOver {
        if at < self.span.x {
            return PaneOver::Between { gap: 0 };
        }
        if at >= self.span.end() {
            return PaneOver::Between {
                gap: self.places.len(),
            };
        }
        let held = self
            .places
            .iter()
            .position(|place| place.width > 0.0 && at >= place.x && at < place.end());
        if let Some(index) = held {
            let place = self.places[index];
            let within = (at - place.x) / place.width;
            return if within < TAB_CORE_FROM {
                PaneOver::Between { gap: index }
            } else if within > TAB_CORE_TO {
                PaneOver::Between { gap: index + 1 }
            } else {
                PaneOver::OnTab { index }
            };
        }
        PaneOver::Between {
            gap: self
                .places
                .iter()
                .filter(|place| place.x + place.width / 2.0 < at)
                .count(),
        }
    }
}

/// How far the pointer travels from a press before the press is a drag: a click that slides a
/// pixel or two is still a click, and its tab stays where it is.
pub const DRAG_SLOP: f64 = 4.0;

/// How far outside the bar the pointer may wander with a tab held before the tab comes away from
/// it. The tab is 28 pt in a row of about 40, so the pointer is already near the row's edge when
/// it leaves the tab, and a gesture along the strip drifts a few points up or down without
/// meaning to leave; this much beyond the row is a pull, not a drift. Measured from the bar's
/// edge on all four sides, so a pointer taken out of the window sideways tears too.
pub const TEAR_DISTANCE: f64 = 12.0;

/// How far `(x, y)` is outside a `width × height` bar at the origin: 0 inside, otherwise the
/// larger of the two overshoots — a corner is no further than its worse side.
pub fn distance_outside(x: f64, y: f64, width: f64, height: f64) -> f64 {
    let along = (-x).max(x - width).max(0.0);
    let across = (-y).max(y - height).max(0.0);
    along.max(across)
}

/// What the pointer's travel since a press on a tab means ([`Grip::track`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    /// Not far enough yet: still a click.
    Press,
    /// Past the slop, along the list or out of it: the tab is carried. Nothing in the list moves
    /// while it is — where it would land is read under the pointer ([`Run::pane_over`]): a list
    /// that slid round a held tab ran from the pointer, the tab under it moving away before it
    /// could be let go there.
    Carry,
}

/// A press on a tab, until the pointer is let go or the tab is carried: where the press was.
///
/// It reads a [`Laid`] layout along its axis — x for a [`Strip`], y for a [`Column`]: a point is
/// given as `(along, across)`, so the column is read with `(y, x)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grip {
    /// Where the pointer went down, `(along, across)` the list.
    press: (f64, f64),
}

impl Grip {
    /// The grip of a press at `at` on tab `from` of `laid`; `None` for a tab that is not there
    /// and for the strip's lone tab, whose title is not a tab to carry. A column's lone row is a
    /// row like the rest: it is held, and carried to another window.
    pub fn new(laid: &impl Laid, from: usize, at: (f64, f64)) -> Option<Self> {
        let run = laid.run();
        run.places.get(from).filter(|_| run.slot > 0.0)?;
        Some(Self { press: at })
    }

    /// Reads the pointer at `at`: a carry once it has travelled [`DRAG_SLOP`] from the press,
    /// whichever way — a click that slides a point is still a click.
    pub fn track(&self, at: (f64, f64)) -> Drag {
        if (at.0 - self.press.0).hypot(at.1 - self.press.1) < DRAG_SLOP {
            Drag::Press
        } else {
            Drag::Carry
        }
    }
}

impl Strip {
    /// The place under `x`: the slot of the strip that holds that point, among `0..chips.len()`
    /// — the first for a point left of the strip, the last from its visible end on (over the
    /// buttons, in the drag margin). It is a function of the layout and `x` alone, so a tab
    /// carried over a strip can be placed by it while the strip is laid out **with room made** at
    /// the answer ([`Run::slot_at`]).
    pub fn slot_at(&self, x: f64) -> usize {
        self.run().slot_at(x)
    }
}

/// How far into a tab, as a fraction of its width, the middle that means "into this tab" begins.
/// Left of it the point is at the tab's left edge: the gap before it. A design constant: the
/// middle is 64% of the tab, wide enough to hit without aiming, and each edge keeps 18% (about
/// 33 pt at the widest tab) for "between".
pub const TAB_CORE_FROM: f64 = 0.18;

/// Where the middle of a tab ends, as a fraction of its width ([`TAB_CORE_FROM`]).
pub const TAB_CORE_TO: f64 = 0.82;

/// How long a carried pane rests on a tab's middle before that tab opens under it: long enough
/// that passing over tabs on the way to another does not open them, short enough not to feel
/// like waiting. A design constant, the pace of a spring-loaded folder.
pub const SPRING_DELAY: Duration = Duration::from_millis(550);

/// What a carried pane is over on the strip ([`Strip::pane_over`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneOver {
    /// The middle of the tab at `index`: the pane joins that tab.
    OnTab { index: usize },
    /// Between tabs, before the tab at `gap` (`len` is the end): the pane becomes a tab there.
    Between { gap: usize },
}

impl Strip {
    /// What a carried pane at `x` (the bar's space) is over: the middle of a tab
    /// ([`TAB_CORE_FROM`] to [`TAB_CORE_TO`] of its width, both ends in) means that tab; the
    /// edge of a tab, the gap between two tabs and anywhere else along the strip mean a new tab
    /// ([`Run::pane_over`]).
    pub fn pane_over(&self, x: f64) -> PaneOver {
        self.run().pane_over(x)
    }

    /// Where the line that marks the place between tabs stands, along x: in the middle of the gap
    /// before tab `gap`, past the last tab for the end — kept inside the strip. It marks where a
    /// carried pane or tab would go ([`PaneOver::Between`]) without moving a chip, as
    /// [`Column::between`] does down the column.
    pub fn between(&self, gap: usize) -> f64 {
        let x = match (self.chips.get(gap), self.chips.last()) {
            (Some(chip), _) => chip.x - CHIP_GAP / 2.0,
            (None, Some(last)) => last.end() + CHIP_GAP / 2.0,
            (None, None) => self.span.x,
        };
        x.clamp(
            self.span.x + 1.0,
            (self.span.end() - 1.0).max(self.span.x + 1.0),
        )
    }
}

/// The layout's place for the tab at `index` when room is made at `gap` (a tab on its way in):
/// the tabs from the gap on take the next place.
pub fn seat(index: usize, gap: Option<usize>) -> usize {
    index + usize::from(gap.is_some_and(|gap| index >= gap))
}

/// What letting a pane go between tabs did to the list ([`Tabs::pane_to_new_tab`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewTab {
    /// A tab was added: the shell builds it, holding the pane.
    Created,
    /// The pane was its tab's only one, so the tab itself moved to the place.
    Reordered,
    /// Nothing changed: the place is the tab's own, or the tab is not here.
    Unchanged,
}

/// Where a tab at `from` ends up when it is let go in the gap before tab `gap` (`len` is the
/// end): the index [`Tabs::move_to`] takes. The gap counts the tabs **before** the tab is taken
/// out, so a gap to its right is one less once it has gone — `[A, B, C]` with A let go in gap 2
/// is `[B, A, C]`, index 1.
pub fn gap_to_index(from: usize, gap: usize) -> usize {
    if gap > from { gap - 1 } else { gap }
}

/// Where a carried tab let go between two tabs of a window with no group goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// It stays in its window, at this place in the order.
    Reorder(usize),
    /// It joins another window, at this place.
    Join(usize),
}

/// The side column's width as a window first has it: a row at its widest ([`MAX_WIDTH`]) and
/// [`EDGE`] on both sides. The user drags the column's right edge to make it wider or narrower,
/// within [`side_width`]'s bounds; a double click there brings it back to this. Narrower than
/// [`SIDE_MIN`] it does not go: whoever wants less hides it (the sidebar button, ⌃⌘S).
pub const SIDE_WIDTH: f64 = MAX_WIDTH + 2.0 * EDGE;

/// Where the window's traffic lights end, from the window's left edge: the zoom button's right
/// edge, measured on macOS 26 (centres at 19, 42 and 65, 14 pt across). The sidebar button stands
/// [`LIGHTS_GAP`] right of it, in the column's head and in the title row while the column hides.
pub const LIGHTS_END: f64 = 72.0;

/// Space between the traffic lights and the sidebar button: wider than [`BUTTON_GAP`], so the
/// button does not read as a fourth light.
pub const LIGHTS_GAP: f64 = 12.0;

/// The narrowest column: what its head needs — the traffic lights, the sidebar button, and Show
/// Activity and New Tab at its right end, [`BUTTON_GAP`] apart, [`EDGE`] from the column's edge.
/// The tile, the deck, the ⌘ hint and `×` of a row keep their places there and the title gives
/// way to them, as on a narrow chip.
pub const SIDE_MIN: f64 = LIGHTS_END + LIGHTS_GAP + 3.0 * BUTTON + 2.0 * BUTTON_GAP + EDGE;

/// The widest column: twice the default. A design number — room for a long program title without
/// the column becoming most of the window.
pub const SIDE_MAX: f64 = 2.0 * SIDE_WIDTH;

/// What a wide column leaves the content at the least: in a narrow window the column gives way
/// before the panes do, down to [`SIDE_MIN`].
pub const SIDE_CONTENT_MIN: f64 = 300.0;

/// The column's width for a `wanted` one in a window `window` wide: within [`SIDE_MIN`] and
/// [`SIDE_MAX`], and no wider than leaves the content [`SIDE_CONTENT_MIN`] — but never under
/// [`SIDE_MIN`] for that (a window narrower than both narrows its content) and never wider than
/// the window. It is a whole number of points: a pointer drags by fractions, and a column edge
/// between two device pixels would put the content's edge there too — the line between them,
/// half a point wide, then rounds away to nothing and the panes start mid-pixel. The window's
/// layout, its stepped size and the edge's drag all ask this one rule; the window keeps
/// `wanted`, so a column the window narrowed comes back as the window widens.
pub fn side_width(wanted: f64, window: f64) -> f64 {
    let window = window.max(0.0).floor();
    let room = (window - SIDE_CONTENT_MIN).max(SIDE_MIN);
    wanted
        .round()
        .clamp(SIDE_MIN, SIDE_MAX.min(room))
        .min(window)
}

/// Space above the first row and below the last, in the scrolled content: the rows keep off the
/// title row's foot and off New Tab.
pub const LIST_PAD: f64 = 6.0;

/// How tall a group's header is in the side column. The header is a row's width ([`EDGE`] in from
/// the column's sides) and a [`GAP`] stands between it and the first row below it.
pub const HEADER_HEIGHT: f64 = 24.0;

/// What a group's header keeps above it, beyond the [`GAP`] every row keeps, when anything stands
/// above it: the groups read as separate blocks. A header that opens the list has none.
pub const GROUP_GAP: f64 = 10.0;

/// Where a row's leading element (its icon with the deck, or the indicator) starts, from the row's
/// left edge.
pub const ROW_LEAD: f64 = 6.5;

/// What a row keeps free at its right end while neither `×` nor the ⌘ hint shows.
pub const ROW_END: f64 = 8.0;

/// What a row keeps free at its right end while `×` or the ⌘ hint shows: the title gives way to
/// it. The hint's box is the bar's — [`CHIP_PAD`] wide, [`CLOSE_INSET`] in from the end — so a
/// hint that fits a chip fits a row (a narrower box cut "⌘1" to "…").
pub const ROW_CROWDED: f64 = CHIP_PAD + CLOSE_INSET;

/// Side of the `×` that closes a row, and its space from the row's right edge.
pub const CLOSE_SIDE: f64 = 20.0;
pub const CLOSE_INSET: f64 = 4.0;

/// The `×`'s and the ⌘ key's space from a chip's right edge in the title row's strip.
pub const CHIP_CLOSE_INSET: f64 = 6.0;

/// What a chip keeps free at its right end while `×` or the ⌘ key shows: the title gives way.
pub const CHIP_CROWDED: f64 = CHIP_PAD + CHIP_CLOSE_INSET;

/// What the side column is laid out from ([`Side::layout`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    /// The column's width, as the window gives it ([`side_width`]).
    pub width: f64,
    /// The column's height — the window's, full: there is no title row above it.
    pub height: f64,
    /// Where the list starts: the height of the window's title row, the traffic lights' row. The
    /// caller reads it from the window, as for the strip's `leading`, and it is the same in full
    /// screen — the rows do not move as the window enters or leaves it.
    pub top: f64,
    /// How many tabs [`Side::layout`] stands in the list: all rows, no headers. A single tab is a
    /// row like the rest: there is no title to centre. [`Side::layout_with`] lays a list with
    /// headers and ignores this.
    pub count: usize,
    /// The list's scroll, as last stored; clamped here.
    pub scroll: f64,
    /// A settings diagnostic is showing: its warning button stands on the column's foot.
    pub warning: bool,
    /// Something waits for the user ([`tally`]): its counts stand at the list's end.
    pub tally: bool,
    /// The radius of the window's bottom-left corner, the one the warning sits in; 0 where the
    /// corner is square (full screen). The caller gives what it measured for its window
    /// ([`Fit::of`]).
    pub corner: f64,
    /// The window's traffic lights stand in the column's head: the sidebar button stands right of
    /// them. A window that hides them (the hotkey window) has the button meet its top-left corner
    /// as New Tab meets the top-right one in the title row ([`Head::start`]).
    pub lights: bool,
}

impl Side {
    /// Lays the column out: its head in the title row — the sidebar button right of the traffic
    /// lights, Show Activity and New Tab at the column's right end — and the list from `top`
    /// down to [`EDGE`] above the column's foot, or above the settings warning, which stands in
    /// the window's bottom-left corner while a diagnostic shows. Rows are [`TAB_HEIGHT`] high with
    /// [`GAP`] between them and [`EDGE`] in from the column's sides, and the list scrolls when
    /// they do not fit.
    ///
    /// The warning's corner towards the window's shares the window corner's centre ([`Fit::of`]:
    /// the inset and the radius add up to the corner, so the space round the corner does not pinch
    /// at the diagonal) and its other three are [`BUTTON_RADIUS`]. Its [`Fit::inset`] is
    /// its space from the column's left edge and from the window's foot alike.
    pub fn layout(&self) -> Column {
        self.lay(std::iter::repeat_n(Entry::Tab, self.count))
    }

    /// [`Self::layout`] for a list that has headers in it: `entries` are what stands in the list,
    /// top to bottom. A header is [`HEADER_HEIGHT`] high with a [`GAP`] under it, and
    /// [`GROUP_GAP`] more above it when anything stands above; a list of rows only comes out as
    /// [`Self::layout`]'s, [`Side::count`] aside.
    ///
    /// [`Column::rows`] and everything indexed like it are the **tabs'**, headers not counted —
    /// the places a point can be over and a tab can be carried to are the tabs'; the headers are
    /// [`Column::headers`], each knowing the row that follows it.
    pub fn layout_with(&self, entries: &[Entry]) -> Column {
        self.lay(entries.iter().copied())
    }

    fn lay(&self, entries: impl Iterator<Item = Entry>) -> Column {
        let fit = Fit::of(self.corner);
        let foot = self.height - fit.inset - BUTTON;
        let width = self.width;
        let warning = self
            .warning
            .then(|| Rect::new(fit.inset, foot, BUTTON, BUTTON));
        let list_end = warning.map_or(self.height, |button| button.y) - EDGE;
        let mut list = Rect::new(0.0, self.top, width, (list_end - self.top).max(0.0));
        let head = Head::of(self.top, Head::start(self.lights, self.corner));
        let new_tab = Rect::new(width - EDGE - BUTTON, head.y, BUTTON, BUTTON);
        let activity = Rect::new(new_tab.x - BUTTON_GAP - BUTTON, head.y, BUTTON, BUTTON);

        let slot = TAB_HEIGHT + GAP;
        // The list from the top of its content, unscrolled: the rows' tops, the headers' tops with
        // the row each is followed by, and the line each "a tab here" gap sits at.
        let mut cursor = LIST_PAD;
        let mut started = false;
        let mut block: Option<f64> = None;
        let mut rows_at = Vec::new();
        let mut heads_at = Vec::new();
        let mut marks_at = Vec::new();
        for entry in entries {
            match entry {
                Entry::Tab | Entry::Tall(_) => {
                    let height = match entry {
                        Entry::Tall(height) => height,
                        _ => TAB_HEIGHT,
                    };
                    marks_at.push(block.take().unwrap_or(cursor) - GAP);
                    rows_at.push((cursor, height));
                    cursor += height + GAP;
                }
                Entry::Header => {
                    if started {
                        cursor += GROUP_GAP;
                    }
                    // The headers in a row (a closed group shows no row of its own) and the row
                    // after them are one block: the gap before the row is above the first.
                    block.get_or_insert(cursor);
                    heads_at.push((cursor, rows_at.len()));
                    cursor += HEADER_HEIGHT + GAP;
                }
            }
            started = true;
        }
        marks_at.push(cursor - GAP);
        let content = if started {
            cursor - GAP + LIST_PAD
        } else {
            0.0
        };
        // The counts follow the last row, two gaps under it; where they would not fit they stand
        // at the column's foot and the list scrolls above them, its fade ending on them.
        let counts = self.tally.then(|| {
            let room = TAB_HEIGHT + 2.0 * GAP;
            let pinned = content + room > list.height;
            if pinned {
                list.height = (list.height - room).max(0.0);
            }
            let y = list.y + content.min(list.height) + 2.0 * GAP;
            Counts {
                rect: Rect::new(EDGE, y, (width - 2.0 * EDGE).max(0.0), TAB_HEIGHT),
                corner: (pinned && warning.is_none()).then_some(fit.radius),
            }
        });
        let max_scroll = (content - list.height).max(0.0);
        let scroll = self.scroll.clamp(0.0, max_scroll);
        let overflow = max_scroll > 0.0;
        let along: Vec<Span> = rows_at
            .iter()
            .map(|&(at, height)| Span::new(list.y + at - scroll, height))
            .collect();
        let rows = along
            .iter()
            .map(|row| Rect::new(EDGE, row.x, (width - 2.0 * EDGE).max(0.0), row.width))
            .collect();
        let headers = heads_at
            .iter()
            .map(|&(at, first_row)| Header {
                rect: Rect::new(
                    EDGE,
                    list.y + at - scroll,
                    (width - 2.0 * EDGE).max(0.0),
                    HEADER_HEIGHT,
                ),
                first_row,
            })
            .collect();
        let marks = marks_at.iter().map(|&at| list.y + at - scroll).collect();
        Column {
            width,
            list,
            rows,
            headers,
            overflow,
            scroll,
            max_scroll,
            fade_top: overflow && scroll > SCROLL_SLACK,
            fade_bottom: overflow && scroll < max_scroll - SCROLL_SLACK,
            sidebar: head.sidebar,
            activity,
            new_tab,
            warning,
            counts,
            fit,
            along,
            marks,
            slot,
        }
    }
}

/// Where the counts at the list's end stand ([`Column::counts`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Counts {
    /// Their row: a row's width and height, [`EDGE`] in from the column's sides.
    pub rect: Rect,
    /// At the window's foot with nothing under them, the first count's bottom-left corner
    /// shares the window corner's centre ([`Fit::of`]): its radius.
    pub corner: Option<f64>,
}

/// The title row's parts while the side column hides: the sidebar button where the column's head
/// has it, the tab's name in the middle of the window and New Tab in the window's top-right
/// corner ([`Head::row`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Head {
    /// The buttons' top: centred in the title row.
    pub y: f64,
    /// The sidebar button, [`LIGHTS_GAP`] right of the traffic lights, or in the window's top-left
    /// corner when it has none ([`Head::start`]).
    pub sidebar: Rect,
    /// New Tab, in the window's top-right corner ([`Fit::of`]); `None` in the column's head,
    /// where New Tab stands at the column's end ([`Column::new_tab`]).
    pub new_tab: Option<Rect>,
    /// The name's room, centred on the window and clear of both buttons by [`EDGE`]; the name is
    /// centred in it.
    pub title: Span,
}

impl Head {
    /// Where the sidebar button starts: [`LIGHTS_GAP`] right of the traffic lights, or, in a
    /// window that hides them, as far from its left edge as New Tab is from the right one in a
    /// corner of radius `corner` ([`Fit::of`]) — the lights' room does not stay empty.
    pub fn start(lights: bool, corner: f64) -> f64 {
        if lights {
            LIGHTS_END + LIGHTS_GAP
        } else {
            Fit::of(corner).inset
        }
    }

    /// The head's buttons in a title row `top` high, the sidebar button at `start`
    /// ([`Head::start`]): the column's head ([`Side::layout`]).
    pub fn of(top: f64, start: f64) -> Self {
        let y = ((top - BUTTON) / 2.0).max(0.0);
        let sidebar = Rect::new(start, y, BUTTON, BUTTON);
        Self {
            y,
            sidebar,
            new_tab: None,
            title: Span::new(sidebar.x + BUTTON, 0.0),
        }
    }

    /// The title row of a window `width` wide while its column hides: the sidebar button, New
    /// Tab meeting the window's top-right corner of radius `corner` as the bar's `+` does
    /// ([`Fit::of`]), and the name between them, centred on the window. `lights` is
    /// [`Side::lights`].
    pub fn row(width: f64, top: f64, corner: f64, lights: bool) -> Self {
        let head = Self::of(top, Self::start(lights, corner));
        let fit = Fit::of(corner);
        let new_tab = Rect::new(width - fit.inset - BUTTON, head.y, BUTTON, BUTTON);
        let middle = width / 2.0;
        let start = head.sidebar.x + BUTTON + EDGE;
        let end = new_tab.x - EDGE;
        let half = (middle - start).min(end - middle).max(0.0);
        Self {
            new_tab: Some(new_tab),
            title: Span::new(middle - half, 2.0 * half),
            ..head
        }
    }
}

/// What stands in the side column's list, in one place of it ([`Side::layout_with`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    /// A tab's row.
    Tab,
    /// A tab's row of its own height: in Activity, its agents' lines one under the other on one
    /// face ([`AGENT_ROW`] each). A place like [`Entry::Tab`]'s; only its height differs.
    Tall(f64),
    /// A group's header.
    Header,
}

/// The height of an agent's line in the side column's Activity: its name and, under it, what it
/// is doing and for how long.
pub const AGENT_ROW: f64 = 44.0;

/// What waits for the user at the side column's list end: a question, a failure, a finish
/// ([`tally`]). Running and resting programs ask nothing and are not counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Asking,
    Failed,
    Finished,
}

impl Wait {
    /// In the order of urgency, [`group_indicator`]'s.
    pub const ALL: [Wait; 3] = [Wait::Asking, Wait::Failed, Wait::Finished];

    /// The word beside the count.
    pub fn word(self) -> &'static str {
        match self {
            Wait::Asking => "Asking",
            Wait::Failed => "Failed",
            Wait::Finished => "Finished",
        }
    }

    /// The indicator a row wears for it, drawn small beside the count.
    pub fn indicator(self) -> Indicator {
        match self {
            Wait::Asking => Indicator::Question,
            Wait::Failed => Indicator::Failed,
            Wait::Finished => Indicator::Finished,
        }
    }
}

/// What one tab has waiting for the user ([`tally`]'s input), in the column's order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waiting<K> {
    pub tab: K,
    /// How many of its panes ask — on the tab on screen too: a question waits until it is
    /// answered.
    pub asking: usize,
    /// A failure, a finish not yet looked at: the tab's own marks, which looking at it clears and
    /// the tab on screen never takes.
    pub failed: bool,
    pub finished: bool,
    /// How long its oldest question has waited; the longest waiting comes first.
    pub waited: Duration,
}

/// One count at the list's end: what waits, how much, and the tabs it waits in, the longest
/// waiting first ([`next_waiting`] goes through them in that order).
#[derive(Clone, Debug, PartialEq)]
pub struct Count<K> {
    pub wait: Wait,
    pub n: usize,
    pub tabs: Vec<K>,
}

/// The counts at the side column's list end: Asking counts the panes that ask, Failed and
/// Finished the tabs marked so — none where nothing waits, so no count at all when nothing does.
pub fn tally<K: Copy>(tabs: &[Waiting<K>]) -> Vec<Count<K>> {
    Wait::ALL
        .into_iter()
        .filter_map(|wait| {
            let mut those: Vec<&Waiting<K>> = tabs
                .iter()
                .filter(|tab| match wait {
                    Wait::Asking => tab.asking > 0,
                    Wait::Failed => tab.failed,
                    Wait::Finished => tab.finished,
                })
                .collect();
            // Longest waiting first; equals keep the column's order (a stable sort).
            those.sort_by_key(|a| std::cmp::Reverse(a.waited));
            let n = match wait {
                Wait::Asking => those.iter().map(|tab| tab.asking).sum(),
                Wait::Failed | Wait::Finished => those.len(),
            };
            (n > 0).then(|| Count {
                wait,
                n,
                tabs: those.iter().map(|tab| tab.tab).collect(),
            })
        })
        .collect()
}

/// The tab a press on a count — or Go to Waiting Tab, over `order` — goes to from `current`: the
/// one after it in `order`, round again; the first when `current` is not in it; none when the
/// only one waiting is the tab on screen.
pub fn next_waiting<K: Copy + Eq>(order: &[K], current: Option<K>) -> Option<K> {
    let at = current.and_then(|current| order.iter().position(|&tab| tab == current));
    match at {
        None => order.first().copied(),
        Some(_) if order.len() < 2 => None,
        Some(at) => Some(order[(at + 1) % order.len()]),
    }
}

/// The height of a detail's line under a row (`[appearance] tab_details`): where the program
/// stands, the folder and the branch or the server.
pub const PLACE_ROW: f64 = 16.0;

/// The height of a line of what a program asks — or, where it asks nothing, of what an agent last
/// said — under a row; it takes [`ASK_LINES`] at the most.
pub const ASK_ROW: f64 = 15.0;

/// What a program asks, or an agent last said, is cut at this many lines.
pub const ASK_LINES: usize = 2;

/// How tall a row with details is (`[appearance] tab_details`): its own height `top` — a tab's
/// [`TAB_HEIGHT`], an agent's [`AGENT_ROW`] — and under it the place's line when there is one
/// and `asks` lines of what the program asks or the agent last said (at most [`ASK_LINES`]).
pub fn detail_height(top: f64, place: bool, asks: usize) -> f64 {
    top + if place { PLACE_ROW } else { 0.0 } + asks.min(ASK_LINES) as f64 * ASK_ROW
}

/// The places a tab's agents' lines say, top to bottom: a line whose place is the one above's
/// says none — the line above says it for both.
pub fn said_places<T: PartialEq>(places: Vec<Option<T>>) -> Vec<Option<T>> {
    let mut said: Vec<Option<T>> = Vec::with_capacity(places.len());
    let mut before: Option<usize> = None;
    for (index, place) in places.into_iter().enumerate() {
        let repeated =
            place.is_some() && before.is_some_and(|at| said[at].as_ref() == place.as_ref());
        if place.is_some() && !repeated {
            before = Some(index);
        }
        said.push(if repeated { None } else { place });
    }
    said
}

/// How many lines a question `width` wide takes in a row whose text has `room`: none for none,
/// one where it fits, else [`ASK_LINES`] — the rest is cut.
pub fn ask_lines(width: Option<f64>, room: f64) -> usize {
    match width {
        None => 0,
        Some(width) if width <= room => 1,
        Some(_) => ASK_LINES,
    }
}

/// Which agent ⌘`tag` reaches in Activity, where the keys count agents, not tabs: `counts` are
/// the listed tabs' agents in the order the column lists them. `(tab, agent)` — the listed tab's
/// index and the agent's among its own — by [`tab_index`]'s rule over all of them.
pub fn agent_at(tag: u8, counts: &[usize]) -> Option<(usize, usize)> {
    let total = counts.iter().sum();
    let mut index = tab_index(tag, total)?;
    for (tab, &count) in counts.iter().enumerate() {
        if index < count {
            return Some((tab, index));
        }
        index -= count;
    }
    None
}

/// The digit that reaches the `agent`th agent of the `tab`th listed tab in Activity
/// ([`agent_at`]'s inverse; [`shortcut_digit`] over all agents).
pub fn agent_digit(tab: usize, agent: usize, counts: &[usize]) -> Option<u8> {
    if agent >= *counts.get(tab)? {
        return None;
    }
    let before: usize = counts[..tab].iter().sum();
    shortcut_digit(before + agent, counts.iter().sum())
}

/// A group's header in the side column, where it sits ([`Column::headers`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    /// The header, scrolled: a row's width and [`HEADER_HEIGHT`] high.
    pub rect: Rect,
    /// The index in [`Column::rows`] of the first row below it. The header of a closed group that
    /// shows no row has the index of the next row that does, `rows.len()` at the end.
    pub first_row: usize,
}

/// Where everything in the side column sits ([`Side::layout`]), in the window's space.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// The column's width, [`Side::width`]; it spans the window's full height.
    pub width: f64,
    /// The list's visible extent; rows outside it are clipped, and the ends where rows run under
    /// fade.
    pub list: Rect,
    /// Every row, scrolled. Only the tabs' rows: the places a point can be over, and the indices
    /// everything here answers in.
    pub rows: Vec<Rect>,
    /// Every group's header, scrolled; none in a list laid by [`Side::layout`].
    pub headers: Vec<Header>,
    /// The rows no longer fit: the list scrolls.
    pub overflow: bool,
    /// The scroll actually applied, within `0..=max_scroll`.
    pub scroll: f64,
    pub max_scroll: f64,
    /// The fades at the list's top and bottom ([`FADE`] high): lit only where rows run under the
    /// edge. They are a mask on the rows, not a colour painted over them.
    pub fade_top: bool,
    pub fade_bottom: bool,
    /// The sidebar button in the column's head, right of the traffic lights ([`Head::of`]).
    pub sidebar: Rect,
    /// Show Activity, left of New Tab.
    pub activity: Rect,
    /// New Tab, at the head's right end, [`EDGE`] from the column's edge.
    pub new_tab: Rect,
    /// The settings warning, in the window's bottom-left corner. Its bottom-left radius is
    /// [`Fit::radius`] of [`Column::fit`], the other three [`BUTTON_RADIUS`].
    pub warning: Option<Rect>,
    /// Where the counts of what waits stand ([`Side::tally`]); `None` without any.
    pub counts: Option<Counts>,
    /// How the warning meets the window's corner.
    pub fit: Fit,
    /// The rows' extents along y, which [`Run`] reads.
    along: Vec<Span>,
    /// Where the line that marks "a tab here" runs for each place `0..=rows.len()`, scrolled
    /// ([`Column::between`]).
    marks: Vec<f64>,
    /// A row's height plus [`GAP`]: the step from one row to the next.
    slot: f64,
}

impl Laid for Column {
    /// The rows along y, wherever the list put them ([`LIST_PAD`] in from the list's top, headers
    /// in between).
    fn run(&self) -> Run<'_> {
        Run {
            span: Span::new(self.list.y, self.list.height),
            places: &self.along,
            overflow: self.overflow,
            scroll: self.scroll,
            max_scroll: self.max_scroll,
            slot: self.slot,
            gap: GAP,
        }
    }
}

impl Column {
    /// A row's width: the column less its [`EDGE`] on both sides.
    pub fn row_width(&self) -> f64 {
        (self.width - 2.0 * EDGE).max(0.0)
    }

    /// The scroll that brings row `index` into view, [`REVEAL_MARGIN`] from the edge it was
    /// beyond ([`Run::revealing`]).
    pub fn revealing(&self, index: usize) -> f64 {
        self.run().revealing(index)
    }

    /// The scroll after a wheel or trackpad step `dy`, positive towards the later tabs, clamped to
    /// the ends. Only the vertical axis scrolls an upright list.
    pub fn wheeled(&self, dy: f64) -> f64 {
        self.run().scrolled(dy)
    }

    /// The row under `y` (the window's space): the first above the list, the last from its
    /// visible end on ([`Run::slot_at`]).
    pub fn slot_at(&self, y: f64) -> usize {
        self.run().slot_at(y)
    }

    /// What a carried pane at `y` is over: the middle of a row means that tab, anywhere else a
    /// new tab at the place the point stands between ([`Run::pane_over`]).
    pub fn pane_over(&self, y: f64) -> PaneOver {
        self.run().pane_over(y)
    }

    /// Where the line that marks "a new tab here" runs (the window's space): in the [`GAP`] above
    /// the row at `gap`, below the last for `gap` at the end. Above a row that a header stands
    /// over, it is above the header — the line is in the gap between two groups, not between the
    /// header and its row. It marks the place a carried pane would become a tab
    /// ([`PaneOver::Between`]) without moving a row — a pane's drop is a line, where a tab brought
    /// from another window opens room (`tabs::seat`). A `gap` past the end continues at the pace
    /// of rows.
    pub fn between(&self, gap: usize) -> f64 {
        let last = self.marks.len().saturating_sub(1);
        self.marks.get(gap.min(last)).map_or(0.0, |mark| {
            mark + gap.saturating_sub(last) as f64 * self.slot
        })
    }
}

/// Where the parts of a row sit, from the row's own top-left corner ([`Row::of`]). A row is
/// [`Column::row_width`] wide and [`TAB_HEIGHT`] high; the parts that are centred up and down (the
/// leading element, the title) have no y here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    /// The leading element — the icon with its deck, or the indicator — from [`ROW_LEAD`], as wide
    /// as it was said to be; `None` for a row with none.
    pub lead: Option<Span>,
    /// The title's box: after the leading element, as wide as the text wants within what the
    /// row's end leaves it.
    pub title: Span,
    /// The `×`, at the row's right end, centred up and down.
    pub close: Rect,
    /// The ⌘ hint's box: it is right-aligned in it, and the title ends where it starts while the
    /// hint (or the `×`) shows.
    pub key: Span,
}

impl Row {
    /// The row `width` wide ([`Column::row_width`]) for a leading element `lead` wide (the front
    /// tile and its deck edges — [`lead_width`]; the indicator's side where icons are off; `None`
    /// for nothing, so a title does not move as an indicator comes and goes, the shell gives the
    /// indicator's room while it shows nothing) and a title `text` wide. `crowded` while `×` or
    /// the ⌘ hint shows: the title gives way to it.
    pub fn of(width: f64, lead: Option<f64>, text: f64, crowded: bool) -> Self {
        Self::inset_by(width, lead, text, crowded, CLOSE_INSET)
    }

    /// A chip of the title row's strip laid out as a row: the icon [`ROW_LEAD`] in, the title
    /// after it, `×` and the ⌘ key at the right end [`CHIP_CLOSE_INSET`] in; the title keeps
    /// [`ROW_END`] at rest and gives [`CHIP_CROWDED`] to them while one shows.
    pub fn chip(width: f64, lead: Option<f64>, text: f64, crowded: bool) -> Self {
        Self::inset_by(width, lead, text, crowded, CHIP_CLOSE_INSET)
    }

    fn inset_by(width: f64, lead: Option<f64>, text: f64, crowded: bool, inset: f64) -> Self {
        let reserve = if crowded { CHIP_PAD + inset } else { ROW_END };
        let inner = (width - ROW_LEAD - reserve).max(0.0);
        let start = lead.map_or(ROW_LEAD, |lead| ROW_LEAD + lead + ICON_GAP);
        let title = text.ceil().min(title_room(inner, lead));
        Self {
            lead: lead.map(|lead| Span::new(ROW_LEAD, lead)),
            title: Span::new(start, title),
            close: Rect::new(
                width - inset - CLOSE_SIDE,
                (TAB_HEIGHT - CLOSE_SIDE) / 2.0,
                CLOSE_SIDE,
                CLOSE_SIDE,
            ),
            key: Span::new(width - inset - CHIP_PAD, CHIP_PAD),
        }
    }

    /// What a name field covers while a row `width` wide with a leading element `lead` wide (as
    /// [`Row::of`] takes it) is renamed: the title's place, from where the title starts to the
    /// row's end; the leading element stays beside it. The same bounds [`Row::of`] cuts a title
    /// at, so the field's text starts where the title's did and ends where it would have ended.
    pub fn field(width: f64, lead: Option<f64>) -> Span {
        let start = lead.map_or(ROW_LEAD, |lead| ROW_LEAD + lead + ICON_GAP);
        Span::new(start, (width - start - ROW_END).max(0.0))
    }
}

/// What a tab's indicator slot shows, left of its title: one glyph, the most urgent of the tab's
/// signals ([`indicator`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indicator {
    /// A question of the tab waits for an answer the user cannot see — asked while the tab was in
    /// the background, or left up when the user switched away — or a program in it reported itself
    /// blocked on the user (`OSC 7501`: a permission, a question, a login). First: nothing goes on
    /// in that tab until it is answered.
    Question,
    /// A command runs.
    Running,
    /// A command failed and the user has not looked at the tab since.
    Failed,
    /// A command finished and the user has not looked at the tab since.
    Finished,
    /// An upload or download flows.
    Uploading,
}

impl Indicator {
    /// What VoiceOver says after the tab's title.
    pub fn spoken(self) -> &'static str {
        match self {
            Indicator::Question => "waiting for an answer",
            Indicator::Running => "running",
            Indicator::Failed => "failed",
            Indicator::Finished => "finished",
            Indicator::Uploading => "uploading",
        }
    }
}

/// The facts a tab's indicator comes from; the platform shell reads each from the tab's panes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    pub question: bool,
    pub running: bool,
    pub failed: bool,
    pub finished: bool,
    pub uploading: bool,
}

impl Signals {
    /// What a tab reports from what each of its panes does: a signal is on when it is on in any
    /// pane. The chip's indicator and the states on the summary card's map ([`CardPane`]) are
    /// both read from the panes' signals, so the chip never says what none of the panes does.
    pub fn union(panes: impl IntoIterator<Item = Signals>) -> Signals {
        panes
            .into_iter()
            .fold(Signals::default(), |all, pane| Signals {
                question: all.question || pane.question,
                running: all.running || pane.running,
                failed: all.failed || pane.failed,
                finished: all.finished || pane.finished,
                uploading: all.uploading || pane.uploading,
            })
    }
}

/// The tab's one indicator: question > running > failed > finished > uploading; `None` when
/// nothing is going on. A question outranks everything because the tab is stuck until it is
/// answered; a failure outranks a success because it is the one the user must not miss; an
/// upload is last because its progress also shows elsewhere (the underline, the Dock icon).
pub fn indicator(signals: Signals) -> Option<Indicator> {
    let Signals {
        question,
        running,
        failed,
        finished,
        uploading,
    } = signals;
    [
        (question, Indicator::Question),
        (running, Indicator::Running),
        (failed, Indicator::Failed),
        (finished, Indicator::Finished),
        (uploading, Indicator::Uploading),
    ]
    .into_iter()
    .find_map(|(on, indicator)| on.then_some(indicator))
}

/// A group's one indicator, from the signals of all its tabs ([`Signals::union`]): only what asks
/// for the user — question > failed > finished — and `None` for the rest. A running command and
/// a transfer are not shown on a group: they say nothing the user has to do, and a group with
/// tabs in it is always running something. The order is [`indicator`]'s, so the two cannot rank
/// the same signals differently.
pub fn group_indicator(signals: Signals) -> Option<Indicator> {
    indicator(Signals {
        running: false,
        uploading: false,
        ..signals
    })
}

// ─── The group button and its list ───────────────────────────────────────

/// The group button's width while the tabs on screen are the ungrouped ones: the stack alone.
pub const GROUP_LOOSE_WIDTH: f64 = 32.0;

/// The narrowest a button that names its group gets, and the narrowest while the name is being
/// typed in it.
pub const GROUP_BUTTON_MIN: f64 = 72.0;
pub const GROUP_RENAME_MIN: f64 = 120.0;

/// What a named button holds beside the name: its padding, the stack and the space after it
/// (10 + 14 + 6) and what the name keeps from the right end (4 + 10).
pub const GROUP_BUTTON_CHROME: f64 = 44.0;

/// The space between the button and the first tab.
pub const GROUP_BUTTON_GAP: f64 = 8.0;

/// The group button's width, in whole points: `name` is the width of the group's name as set in
/// the button's type, `None` for the ungrouped tabs, which have no name to give. A name makes it
/// grow from [`GROUP_BUTTON_MIN`] to a tab's widest ([`MAX_WIDTH`]); while it is typed
/// (`naming`) the button is at least [`GROUP_RENAME_MIN`], so there is room for the field and
/// the tabs move aside with what is typed. The one width the button is drawn at and the tabs
/// lead from ([`Bar::leading`]).
pub fn group_button_width(name: Option<f64>, naming: bool) -> f64 {
    match name {
        None => GROUP_LOOSE_WIDTH,
        Some(text) => (GROUP_BUTTON_CHROME + text).ceil().clamp(
            if naming {
                GROUP_RENAME_MIN
            } else {
                GROUP_BUTTON_MIN
            },
            MAX_WIDTH,
        ),
    }
}

/// The list of the window's groups under the button: its padding, a row's height and the
/// space between two rows, and what stands between a row and the rule under it.
pub const GROUP_LIST_PAD: f64 = 6.0;
pub const GROUP_ROW: f64 = 30.0;
const GROUP_ROW_GAP: f64 = 1.0;
const GROUP_RULE: f64 = 9.0;

/// The list's narrowest and widest, and what a row keeps beside its name (the check, the
/// indicator, the key and the space between them).
pub const GROUP_LIST_MIN: f64 = 252.0;
pub const GROUP_LIST_MAX: f64 = 340.0;
const GROUP_ROW_CHROME: f64 = 110.0;

/// Where everything in the group list stands ([`group_list`]); the vertical extents are
/// [`Span`]s whose `x` is the distance from the list's top.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupList {
    pub width: f64,
    pub height: f64,
    /// The ungrouped tabs' row, then each group's.
    pub rows: Vec<Span>,
    /// The rules: under the ungrouped row and above New Group.
    pub rules: Vec<f64>,
    /// The New Group row.
    pub new_row: Span,
}

impl GroupList {
    /// The slot among the groups a group's row held by the pointer at `y` (the list's space)
    /// would be let go at: before the group at that index of the rows as they are, `len` at the
    /// end — a pointer above a row's middle is before it, below it after. The ungrouped tabs' row
    /// is first and fixed, so slot 0 is the one under it.
    pub fn group_slot(&self, y: f64) -> usize {
        self.rows
            .iter()
            .skip(1)
            .filter(|row| row.x + row.width / 2.0 < y)
            .count()
    }

    /// Where the line that marks slot `slot` runs (the list's space): in the gap above the group's
    /// row it stands before, below the last row for the end.
    pub fn slot_line(&self, slot: usize) -> f64 {
        match self.rows.get(slot + 1) {
            Some(row) => row.x - GROUP_ROW_GAP / 2.0,
            None => self.rows.last().map_or(GROUP_LIST_PAD, |row| {
                row.x + row.width + GROUP_ROW_GAP / 2.0
            }),
        }
    }
}

/// The list's width for its longest name (set in the row's type): wide enough for it, within
/// [`GROUP_LIST_MIN`] and [`GROUP_LIST_MAX`]; a longer name is cut there.
pub fn group_list_width(widest: f64) -> f64 {
    (GROUP_ROW_CHROME + widest)
        .ceil()
        .clamp(GROUP_LIST_MIN, GROUP_LIST_MAX)
}

/// The list for `rows` rows (the ungrouped tabs' first, then one per group) and a longest name
/// of `widest`: the rows, a rule under the first and another above New Group.
pub fn group_list(rows: usize, widest: f64) -> GroupList {
    let mut y = GROUP_LIST_PAD;
    let mut laid = Vec::with_capacity(rows);
    let mut rules = Vec::new();
    for index in 0..rows {
        laid.push(Span::new(y, GROUP_ROW));
        y += GROUP_ROW + GROUP_ROW_GAP;
        if index == 0 {
            rules.push(y + GROUP_RULE / 2.0);
            y += GROUP_RULE + GROUP_ROW_GAP;
        }
    }
    rules.push(y + GROUP_RULE / 2.0);
    y += GROUP_RULE + GROUP_ROW_GAP;
    GroupList {
        width: group_list_width(widest),
        height: y + GROUP_ROW + GROUP_LIST_PAD,
        rows: laid,
        rules,
        new_row: Span::new(y, GROUP_ROW),
    }
}

// ─── How an icon's indicator comes and goes ──────────────────────────────

/// The badge on a tile's corner (a question, a tick, a dot, an arrow) comes by growing from
/// [`BADGE_FROM`] of its size past its own to [`BADGE_PEAK`] of it and settling, in
/// [`BADGE_COME`] seconds; it is clear of transparency [`BADGE_OPAQUE_AT`] of the way in and
/// peaks [`BADGE_PEAK_AT`] of the way in. It goes by shrinking to [`BADGE_GO_TO`] of its size
/// as it fades, in [`BADGE_GO`] seconds: shorter than the way in, but not much, or on a real
/// window it reads as gone at once.
pub const BADGE_COME: f64 = 0.32;
pub const BADGE_FROM: f64 = 0.3;
pub const BADGE_PEAK: f64 = 1.14;
pub const BADGE_PEAK_AT: f64 = 0.7;
pub const BADGE_OPAQUE_AT: f64 = 0.35;
pub const BADGE_GO: f64 = 0.24;
pub const BADGE_GO_TO: f64 = 0.4;
/// A badge that turns into another keeps its circle: the colour passes and the size slides
/// (the failure's dot is smaller than the rest) in this many seconds, and the new sign grows
/// from [`SIGN_FROM`] of its size in [`SIGN_GROW`] seconds.
pub const BADGE_TURN: f64 = 0.24;
pub const SIGN_FROM: f64 = 0.4;
pub const SIGN_GROW: f64 = 0.24;
/// The line round a tile (a command runs) fades in over [`LINE_COME`] seconds and out over
/// [`LINE_GO`].
pub const LINE_COME: f64 = 0.28;
pub const LINE_GO: f64 = 0.24;
/// A tick or a dot stays this long after the tab is looked at, so the user sees what they
/// looked at before it goes.
pub const LOOKED_HOLD: f64 = 0.6;
/// Under Reduce Motion nothing grows, slides or springs: whatever comes or goes does it in
/// this one short fade.
pub const REDUCED_FADE: f64 = 0.15;

// The motion's numbers keep their order: it comes up from small past its size and settles, it goes
// down to less than its size, and it is opaque before it peaks.
const _: () = assert!(BADGE_FROM < BADGE_GO_TO && BADGE_GO_TO < 1.0 && 1.0 < BADGE_PEAK);
const _: () = assert!(BADGE_OPAQUE_AT < BADGE_PEAK_AT && BADGE_PEAK_AT < 1.0);

/// What happens to the line round a tile while a command runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tide {
    /// It stands as it is, shown or not.
    Still,
    /// It fades in: a command began.
    Comes,
    /// It fades out: the command is over.
    Goes,
}

/// What happens to the badge on a tile's corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stir {
    /// It stands as it is, shown or not.
    Still,
    /// A badge comes where there was none.
    Comes,
    /// The badge goes, after `wait` seconds.
    Goes { wait: f64 },
    /// One badge becomes another: the circle stays.
    Turns,
}

/// What an icon plays when its indicator changes from `from` to `to` ([`passage`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Passage {
    pub line: Tide,
    pub badge: Stir,
}

/// Whether `indicator` is a badge on the tile's corner: all of them but a running command,
/// which is the line round the tile.
pub fn is_badge(indicator: Indicator) -> bool {
    indicator != Indicator::Running
}

/// What an icon plays when its indicator changes from `from` to `to`. One rule for every
/// shell, so the comings and goings of a tile are the same wherever it is drawn.
///
/// A change plays once: the same indicator again plays nothing. A badge that goes because the
/// tab was looked at — the only way a tick or a dot goes with nothing else coming — waits
/// [`LOOKED_HOLD`] seconds first, so that the user sees what they looked at; a question does
/// not wait, because it is up in the pane in front of them already, and a badge that goes for
/// something else (a command began, a transfer's arrow gives way to its end) goes at once.
pub fn passage(from: Option<Indicator>, to: Option<Indicator>) -> Passage {
    let running = |indicator: Option<Indicator>| indicator == Some(Indicator::Running);
    let badge = |indicator: Option<Indicator>| indicator.filter(|&indicator| is_badge(indicator));
    let line = match (running(from), running(to)) {
        (false, true) => Tide::Comes,
        (true, false) => Tide::Goes,
        _ => Tide::Still,
    };
    let badge = match (badge(from), badge(to)) {
        (None, Some(_)) => Stir::Comes,
        (Some(was), None) => Stir::Goes {
            wait: if to.is_none() && matches!(was, Indicator::Finished | Indicator::Failed) {
                LOOKED_HOLD
            } else {
                0.0
            },
        },
        (Some(was), Some(now)) if was != now => Stir::Turns,
        _ => Stir::Still,
    };
    Passage { line, badge }
}

/// A marked host's kind as the bar says it — the summary card's line and VoiceOver; `None` for an
/// unmarked host (it must not water down Production's red).
pub fn host_name(mark: HostMark) -> Option<&'static str> {
    match mark {
        HostMark::Production => Some("Production"),
        HostMark::Staging => Some("Staging"),
        HostMark::Development => Some("Development"),
        HostMark::Rgb(_) => Some("Marked"),
        HostMark::None => None,
    }
}

/// The percentage that belongs to what a tab or a pane reports: a transfer's beside its own
/// indicator, a program's (`work`, `bt_core::ProgramActivity::progress`) while it runs, and none
/// beside a question, a failure or a finish.
pub fn percent_of(
    indicator: Option<Indicator>,
    upload: Option<u8>,
    work: Option<u8>,
) -> Option<u8> {
    match indicator? {
        Indicator::Uploading => upload,
        Indicator::Running => work,
        Indicator::Question | Indicator::Failed | Indicator::Finished => None,
    }
}

/// What VoiceOver says for a chip: its title, its indicator — with the percentage that is its own
/// ([`percent_of`]) — and a marked host's kind ("Production host"), the things the chip shows
/// beside its title.
pub fn spoken(
    title: &str,
    indicator: Option<Indicator>,
    percent: Option<u8>,
    mark: HostMark,
) -> String {
    let mut said = title.to_owned();
    if let Some(indicator) = indicator {
        said.push_str(", ");
        said.push_str(indicator.spoken());
        if let Some(percent) = percent {
            said.push_str(&format!(" {percent}%"));
        }
    }
    if let Some(name) = host_name(mark) {
        said.push_str(&format!(", {name} host"));
    }
    said
}

/// What a tab's newest command did, for its summary card ([`Card`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardCommand {
    /// It runs for `elapsed`. `command` is its row's text, empty where the row cannot be read (a
    /// full-screen program covers it).
    Running { command: String, elapsed: Duration },
    /// It ended with `0`; `duration` is the duration counter's settled text.
    Finished {
        command: String,
        duration: Option<String>,
    },
    /// It ended with another code.
    Failed { command: String, exit: i32 },
}

/// What a tab's summary card tells ([`card_lines`]); the platform shell reads each from the tab's
/// focused pane. The card also carries a picture of its tab ([`Card::panes`]): the map of its
/// panes — one tile for a tab of one pane, the same tile a split tab's panes have — which takes
/// over what the lines say about a command and a transfer (each pane tells its own).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    /// The shell's directory, absolute; shown with the home as `~`.
    pub directory: Option<PathBuf>,
    pub home: Option<PathBuf>,
    /// In a remote session: the host and the remote directory, empty when the server says none.
    pub remote: Option<(String, String)>,
    pub command: Option<CardCommand>,
    /// A transfer flowing: the item's name, the percentage, and `true` when it is a download.
    pub upload: Option<(String, u8, bool)>,
    pub mark: HostMark,
    /// Who asked for the tab's pane, when a program on a server did (`bateri split`): the words
    /// that name it, "Claude (t4)".
    pub opened_by: Option<String>,
    /// The tab's panes in tree order, each a tile of the map — a tab of one pane is a map of one
    /// tile, the same tile a split tab's panes have; empty only for a card with no picture.
    pub panes: Vec<CardPane>,
    /// The tab's content area, its height over its width: the map takes the area's shape
    /// ([`map_height`]).
    pub aspect: f64,
}

impl Card {
    /// The card carries a map of its tab under its lines, one tile per pane: each names its
    /// pane's program and state, and the lines leave out the command and the transfer it tells.
    pub fn pictured(&self) -> bool {
        !self.panes.is_empty()
    }
}

/// One pane on a summary card's map: where it stands, the program it runs, its name and what it
/// is doing.
#[derive(Clone, Debug, PartialEq)]
pub struct CardPane {
    /// The pane's identity in its window — what a press on the map names.
    pub id: u64,
    /// Where it stands in the tab, as fractions of the content area (0 to 1, top-down): the
    /// split tree's own proportions even while one pane is zoomed.
    pub place: Rect,
    /// The program it shows; while it reports an ended command, the one that ended.
    pub kind: Kind,
    /// The program's own icon, as the shell names the picture it keeps, while the pane shows
    /// the program's view and reports no ended command: drawn instead of [`kind`](Self::kind)'s
    /// mark.
    pub face: Option<u64>,
    pub name: String,
    /// What it reports, by the rule that picks the tab's own ([`indicator`], over this pane's
    /// signals alone).
    pub indicator: Option<Indicator>,
    /// The exit code of the failed command, when known.
    pub exit: Option<i32>,
    /// How far what it reports is, when that is known ([`percent_of`]).
    pub percent: Option<u8>,
    /// The tab's focused pane.
    pub focused: bool,
    /// The host the pane's shell is on when it is a remote session (as displayed, `user@`
    /// included, [`bt_core::Session::remote_mark`]); `None` for a pane on this computer.
    pub host: Option<String>,
    /// The folder the pane's shell is in, without its host (the home as `~`); `None` while
    /// nothing says. The big view finds a pane by it.
    pub directory: Option<String>,
    /// The kablo account of the server the pane is a door to ([`crate::ssh_wrap::host_key`]),
    /// `None` for a pane on this computer and for a plain ssh pane (no load is measured there).
    pub account: Option<String>,
    /// Its floating card is minimized to a capsule: a picture of the tab leaves it out, as the
    /// window does, and a search of the big view still finds it.
    pub minimized: bool,
    /// It stands in a floating card: a picture of the tab sets it off from what is under it.
    pub floating: bool,
}

impl CardPane {
    /// The word under its name and the role it is drawn in: "Running", "Asking" (a question
    /// waits), "Finished", "Exit 2" (or "Failed" where the code is not known) and "Uploading";
    /// work that says how far it is has its number too ("Running · 42%"). `None` for a pane with
    /// nothing to report.
    pub fn state(&self) -> Option<(String, Tone)> {
        let indicator = self.indicator?;
        let word = match (indicator, self.exit) {
            (Indicator::Running, _) => "Running".to_owned(),
            (Indicator::Question, _) => "Asking".to_owned(),
            (Indicator::Finished, _) => "Finished".to_owned(),
            (Indicator::Failed, Some(exit)) => format!("Exit {exit}"),
            (Indicator::Failed, None) => "Failed".to_owned(),
            (Indicator::Uploading, _) => "Uploading".to_owned(),
        };
        let word = match self.percent {
            Some(percent) => format!("{word} · {percent}%"),
            None => word,
        };
        Some((word, list_dot(indicator)))
    }
}

/// The summary card's width without a picture, its inner margins and the space between its lines,
/// points (the design's).
pub const CARD_WIDTH: f64 = 272.0;
pub const CARD_PAD_X: f64 = 12.0;
pub const CARD_PAD_Y: f64 = 10.0;
pub const CARD_LINE_GAP: f64 = 3.0;
/// A picture stands under the lines their own gap below the last one and this much more.
pub const MAP_LEAD: f64 = 7.0;
/// How often the map's pictures of its panes are taken afresh while the card is open: twice a
/// second, a pace at which a prompt typed or a build's output reads as live and a pane costs
/// next to nothing.
pub const MAP_REFRESH: Duration = Duration::from_millis(500);
/// The map's width on the summary card, in points.
pub const MAP_WIDTH: f64 = 276.0;
/// The map's height stays between these, whatever shape the tab's area has: a wide window's map
/// would be a sliver and a tall one's would push the card off the screen.
pub const MAP_MIN_HEIGHT: f64 = 120.0;
pub const MAP_MAX_HEIGHT: f64 = 180.0;
/// The space between two panes on the map, which each pane takes half of at an inner edge.
const MAP_GAP: f64 = 3.0;
/// The corner of a pane on the map.
pub const MAP_RADIUS: f64 = 6.0;

/// A card with a picture is as wide as the map and its margins.
pub const CARD_MAP_WIDTH: f64 = MAP_WIDTH + 2.0 * CARD_PAD_X;

/// The card's width: [`CARD_MAP_WIDTH`] with a picture, [`CARD_WIDTH`] without.
pub fn card_width(pictured: bool) -> f64 {
    if pictured { CARD_MAP_WIDTH } else { CARD_WIDTH }
}

/// Where the picture starts, from the card's top, when its lines end at `lines_bottom` (the foot
/// of the last one, no gap after it): [`CARD_LINE_GAP`] and [`MAP_LEAD`] below.
pub fn map_top(lines_bottom: f64) -> f64 {
    lines_bottom + CARD_LINE_GAP + MAP_LEAD
}

/// The card's height for lines ending at `lines_bottom`: the margin under them without a picture;
/// with one (`Some(aspect)`, the tab area's height over its width) the picture's own height
/// ([`map_height`] — a tab of one pane and a split tab have the same rule) under the gap, and
/// the margin under that.
pub fn card_height(lines_bottom: f64, aspect: Option<f64>) -> f64 {
    match aspect {
        Some(aspect) => map_top(lines_bottom) + map_height(aspect) + CARD_PAD_Y,
        None => lines_bottom + CARD_PAD_Y,
    }
}

/// The map's height for a tab area whose height over width is `aspect`: [`MAP_WIDTH`] times it,
/// kept within [`MAP_MIN_HEIGHT`] and [`MAP_MAX_HEIGHT`], in whole points.
pub fn map_height(aspect: f64) -> f64 {
    if !aspect.is_finite() {
        return MAP_MIN_HEIGHT;
    }
    (MAP_WIDTH * aspect)
        .clamp(MAP_MIN_HEIGHT, MAP_MAX_HEIGHT)
        .round()
}

/// Where a pane standing at `place` (fractions of the area) is drawn on a map [`MAP_WIDTH`] wide
/// and `height` tall: its share of the map less half of [`MAP_GAP`] at each inner edge, so two
/// neighbours are a gap apart and a pane at the map's edge reaches it.
pub fn map_tile(place: Rect, height: f64) -> Rect {
    inset_tile(place, MAP_WIDTH, height, MAP_GAP)
}

/// Where a pane standing at `place` (fractions of the area) is drawn on a picture of its tab
/// `width` by `height` points: its share of the picture less half of `gap` at each inner edge,
/// so two neighbours are a gap apart and a pane at the picture's edge reaches it. The card's
/// map ([`map_tile`]) and the big view's tabs ([`crate::overview`]) both place their panes by it.
pub fn inset_tile(place: Rect, width: f64, height: f64, gap: f64) -> Rect {
    const EDGE: f64 = 0.001;
    let half = gap / 2.0;
    let left = if place.x > EDGE { half } else { 0.0 };
    let top = if place.y > EDGE { half } else { 0.0 };
    let right = if place.x + place.width < 1.0 - EDGE {
        half
    } else {
        0.0
    };
    let bottom = if place.y + place.height < 1.0 - EDGE {
        half
    } else {
        0.0
    };
    Rect::new(
        place.x * width + left,
        place.y * height + top,
        place.width * width - left - right,
        place.height * height - top - bottom,
    )
}

/// The theme role a card line is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Title,
    Dim,
    Accent,
    /// The theme's `warning` role — a program waiting for the user.
    Warning,
    Success,
    Error,
    /// The host mark's own colour.
    Mark,
}

/// Where a tab's shell is, in words: `host:path` in a remote session (the host alone when the
/// server says no directory), else the shell's directory with the home as `~`; `None` when
/// nothing is known. The summary card's directory line and the command palette's tab rows both
/// say it this way.
pub fn place(
    remote: Option<(&str, &str)>,
    directory: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> Option<String> {
    match remote {
        Some((host, "")) => Some(host.to_owned()),
        Some((host, dir)) => Some(format!("{host}:{dir}")),
        None => directory.map(|dir| crate::program::tilde(dir, home)),
    }
}

/// The card's lines, top to bottom: the title; the directory (`host:path` in a remote session);
/// what the newest command did — "Running · {command} · {time}", "Finished · {command} · {time}",
/// "Exit {n} · {command}"; a flowing transfer; a marked host's kind; who opened the pane when a
/// program asked for it. A card with a map keeps only the title, the directory, the host's kind
/// and who opened it: what each pane is doing is on its map, a tab of one pane's as much as a
/// split tab's. A card with no picture keeps all of them. A part nobody
/// knows is left out rather than shown empty.
pub fn card_lines(card: &Card) -> Vec<(String, Tone)> {
    let mut lines = vec![(card.title.clone(), Tone::Title)];
    let directory = place(
        card.remote
            .as_ref()
            .map(|(host, dir)| (host.as_str(), dir.as_str())),
        card.directory.as_deref(),
        card.home.as_deref(),
    );
    if let Some(directory) = directory {
        lines.push((directory, Tone::Dim));
    }
    let joined = |parts: &[&str]| {
        parts
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let mapped = card.pictured();
    match card.command.as_ref().filter(|_| !mapped) {
        Some(CardCommand::Running { command, elapsed }) => {
            let time = bt_core::running_counter(*elapsed).unwrap_or_default();
            lines.push((joined(&["Running", command, &time]), Tone::Accent));
        }
        Some(CardCommand::Finished { command, duration }) => {
            let time = duration.as_deref().unwrap_or_default();
            lines.push((joined(&["Finished", command, time]), Tone::Success));
        }
        Some(CardCommand::Failed { command, exit }) => {
            lines.push((joined(&[&format!("Exit {exit}"), command]), Tone::Error));
        }
        None => {}
    }
    if let Some((name, percent, down)) = card.upload.as_ref().filter(|_| !mapped) {
        let verb = if *down {
            "↓ Downloading"
        } else {
            "↑ Uploading"
        };
        lines.push((
            joined(&[&format!("{verb} {name}"), &format!("{percent}%")]),
            Tone::Accent,
        ));
    }
    if let Some(name) = host_name(card.mark) {
        lines.push((format!("{name} host"), Tone::Mark));
    }
    if let Some(who) = &card.opened_by {
        lines.push((format!("Opened by {who}"), Tone::Dim));
    }
    lines
}

/// How many of a pane's commands have ended, by outcome, as last looked at — `bt_core::Activity`'s
/// two counts. Counts only grow, so the difference between two looks is what ended in between,
/// however fast: a command that started and ended between them still counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub finished: u64,
    pub failed: u64,
}

/// A tab's commands that ended while the user was not looking at it: the "finished" tick and the
/// "failed" dot, until the tab is selected ([`Unseen::looked`]) — and the program each of them
/// ran, so the chip keeps showing what ended rather than the shell it fell back to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unseen {
    pub finished: bool,
    pub failed: bool,
    /// What the latest unseen failure ran.
    failed_kind: Option<Kind>,
    /// What the latest unseen success ran.
    finished_kind: Option<Kind>,
}

impl Unseen {
    /// A pane of the tab moved from `seen` to `now`; `ended` is what its command ran. What ended
    /// while the tab was **not selected** marks it — a failure as failed, a success as finished,
    /// both kept until the tab is looked at, so a later success does not hide an earlier
    /// failure. While the tab is selected nothing is marked, even with its window behind another:
    /// the tab is the one the user left on screen.
    ///
    /// `ended` is read **when the end is noticed**, not later: by then the pane is back at its
    /// prompt and what it runs is the shell again.
    pub fn observe(&mut self, seen: Tally, now: Tally, selected: bool, ended: Kind) {
        if selected {
            return;
        }
        if now.failed != seen.failed {
            self.failed = true;
            self.failed_kind = Some(ended);
        }
        if now.finished != seen.finished {
            self.finished = true;
            self.finished_kind = Some(ended);
        }
    }

    /// A transfer of a pane of the tab ended as `finish` says, and `ended` is what the pane runs
    /// (the program its tick or dot is of, as for a command's end). Like a command's end, what
    /// ends while the tab is **not selected** marks it — a success as finished, a failure as
    /// failed, both kept until the tab is looked at ([`Self::looked`]); a transfer the user
    /// stopped leaves nothing behind. A second transfer flowing does not take the tick away: the
    /// indicator ranks a finished tab above an uploading one ([`indicator`]).
    pub fn observe_transfer(&mut self, finish: Finish, selected: bool, ended: Kind) {
        if selected {
            return;
        }
        match finish {
            Finish::Done => {
                self.finished = true;
                self.finished_kind = Some(ended);
            }
            Finish::Failed => {
                self.failed = true;
                self.failed_kind = Some(ended);
            }
            Finish::Stopped => {}
        }
    }

    /// A program of the tab asked the user for a look (`bateri notify`, whose words are a
    /// notification when bateri is behind): the tab is marked as something finished that was not
    /// seen, until it is looked at ([`Self::looked`]). Like an end, nothing is marked while the
    /// tab is selected — it is the one the user left on screen.
    pub fn noted(&mut self, selected: bool, ran: Kind) {
        self.observe_transfer(Finish::Done, selected, ran);
    }

    /// What the mark on the chip is of: the failure's program while one is marked (the dot is
    /// what the chip shows then), else the success's. `None` when nothing is marked.
    pub fn kind(&self) -> Option<Kind> {
        if self.failed {
            self.failed_kind
        } else if self.finished {
            self.finished_kind
        } else {
            None
        }
    }

    /// The tab came on screen: what it showed is seen.
    pub fn looked(&mut self) {
        *self = Self::default();
    }
}

/// How a transfer queue ended, as a tab takes it: what its chip's fill plays out ([`Ending`])
/// and what it leaves on the tab ([`Unseen::observe_transfer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// Everything arrived.
    Done,
    /// The remote disk filled, the session closed or the stream failed.
    Failed,
    /// The user stopped it: nothing went wrong, so nothing is left to see.
    Stopped,
}

impl Finish {
    /// The way a queue ended ([`crate::upload::Ended::end`]) as a tab takes it.
    pub fn of(end: &End) -> Self {
        match end {
            End::Done => Self::Done,
            End::Cancelled => Self::Stopped,
            End::DiskFull | End::Closed | End::Failed(_) => Self::Failed,
        }
    }

    /// The way a program's work that said its percentage ended.
    fn of_work(worked: Worked) -> Self {
        match worked {
            Worked::Done => Self::Done,
            Worked::Failed => Self::Failed,
            Worked::Stopped => Self::Stopped,
        }
    }
}

/// What a program's work gives a tab's ground ([`Filled::read`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// How far it is, in percent; `None` when none says.
    pub percent: Option<u8>,
    /// How it ended, once the work that filled the ground is over; `None` while it goes on, and
    /// when no program's work filled it.
    pub ended: Option<Finish>,
}

/// One pane's side of a tab's [`Work`], read from its session in one turn (`bt_core::Activity`):
/// a percentage and the end that took it away are never of two moments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneWork {
    pub pane: u64,
    pub percent: Option<u8>,
    pub worked: Option<Worked>,
}

/// The pane whose program's work fills its tab's ground, or did last. The end the ground plays is
/// that pane's: what ends in another pane meanwhile is not the end of this work.
///
/// A reading, not an event: the end stays read until something else fills the ground, so it does
/// not matter who reads the tab first or how often.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filled(Option<u64>);

impl Filled {
    /// The tab's work as its panes stand now. `sending`: a transfer of bateri's own flows in the
    /// tab, and the ground and its end are the transfer's. The percentage is the focused pane's,
    /// else that of the pane furthest behind.
    pub fn read(&mut self, panes: &[PaneWork], focused: u64, sending: bool) -> Work {
        let far = |work: &&PaneWork| work.percent.is_some();
        let fills = panes
            .iter()
            .filter(far)
            .find(|work| work.pane == focused)
            .or_else(|| panes.iter().filter(far).min_by_key(|work| work.percent));
        if sending || fills.is_some() {
            self.0 = fills.filter(|_| !sending).map(|work| work.pane);
            return Work {
                percent: fills.and_then(|work| work.percent),
                ended: None,
            };
        }
        // A pane that is gone was closed with its work: a stop.
        let ended = self.0.map(|pane| {
            panes
                .iter()
                .find(|work| work.pane == pane)
                .and_then(|work| work.worked)
                .map_or(Finish::Stopped, Finish::of_work)
        });
        Work {
            percent: None,
            ended,
        }
    }
}

/// The seconds a chip's fill takes to follow a progress report: the reports come every
/// [`crate::upload::TICK`], so the fill is always on its way and never waits at a step.
pub const FILL_FLOW: f64 = 0.2;

/// How long a finished transfer's fill rests before it fades: the whole way filled, a failure
/// turned to the error colour — a failure is read before it goes, so it stays a little longer.
const FILL_HOLD: f64 = 0.4;
const FILL_HOLD_FAILED: f64 = 0.7;
/// How long the fill takes to fade away, and under Reduce Motion the one short fade that is left.
const FILL_FADE: f64 = 0.4;
const FILL_FADE_REDUCED: f64 = 0.15;

/// How a chip's fill ends once its transfer has: the run to the far end, the rest, the fade. All
/// in seconds, from the moment the end is told. Under Reduce Motion there is no run and no rest,
/// only a short fade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ending {
    /// The fill runs to the far end first (a transfer that arrived) before it rests.
    pub fills_up: bool,
    /// The fill turns to the error colour (a transfer that failed).
    pub failed: bool,
    /// The run to the far end; 0 when the fill stays where it is.
    pub run: f64,
    pub hold: f64,
    pub fade: f64,
}

impl Ending {
    pub fn of(finish: Finish, reduce_motion: bool) -> Self {
        let (fills_up, failed) = (finish == Finish::Done, finish == Finish::Failed);
        if reduce_motion {
            return Self {
                fills_up,
                failed,
                run: 0.0,
                hold: 0.0,
                fade: FILL_FADE_REDUCED,
            };
        }
        Self {
            fills_up,
            failed,
            run: if fills_up { FILL_FLOW } else { 0.0 },
            hold: match finish {
                Finish::Done => FILL_HOLD,
                Finish::Failed => FILL_HOLD_FAILED,
                Finish::Stopped => 0.0,
            },
            fade: FILL_FADE,
        }
    }

    /// How long the fill is still the tab's ground — the run and the rest. The tab is lit until
    /// then: its title is in full ink and no separator touches it. A fading fill is not a ground.
    pub fn lit(&self) -> f64 {
        self.run + self.hold
    }

    /// How long until the fill is gone.
    pub fn total(&self) -> f64 {
        self.lit() + self.fade
    }
}

/// How long a pane has worked **as the tab's ring counts it**. A program that reports its status
/// (`program`, `bt_core::Activity::program`) **owns** the ring: it turns while the program says it
/// works and stands still while it waits for its user — the shell's command stays open for as long
/// as the program does, and a ring turning beside an agent that has asked a question, or that has
/// said `done` at the end of its turn, reads as a tab that is still working. Without a report in
/// the command still open it is the command: `running` (the pane's
/// `bt_core::Activity::running`), `None` while the pane is on the alternate screen. A full-screen
/// program — an editor, a pager, `htop`, an agent's full-screen interface — runs for as long as it
/// is open, and a ring turning beside it for hours reads as a tab that is still loading. Only the
/// ring forgets it: the summary card reads the pane itself and still says how long it has been
/// open, and its end marks the tab like any command's.
pub fn ring_running(
    running: Option<Duration>,
    program: Option<ProgramActivity>,
    full_screen: bool,
) -> Option<Duration> {
    match program {
        Some(program) => program.working,
        None => running.filter(|_| !full_screen),
    }
}

/// How long the running line takes to go round once, however long the command has run: a line
/// that slowed with the command's age looked stopped after the hour.
const TURN_PERIOD: Duration = Duration::from_secs(4);

/// How long the whole line takes to fade out and back in (`TabRunning::Breathe`).
const BREATHE_PERIOD: Duration = Duration::from_millis(2500);

/// How far back round the tile the running line's tail reaches from its head, in degrees, and how
/// much of that is the head's own soft rise.
const TAIL_DEGREES: f64 = 200.0;
const TAIL_SOFT: f64 = 8.0;

/// How strong the line that stands under the tail is (`TabRunning::TailRing`).
const RING_STRENGTH: f64 = 0.16;

/// How much of the running line shows `behind` degrees back from its head (`0.0..=360.0`): nothing
/// at the head's very tip, all of it [`TAIL_SOFT`] back, then a tail that thins out to nothing at
/// [`TAIL_DEGREES`]; over a faint line all the way round where `ring` stands under it.
pub fn tail_strength(behind: f64, ring: bool) -> f64 {
    let tail = if behind <= TAIL_SOFT {
        behind / TAIL_SOFT
    } else if behind < TAIL_DEGREES {
        let left = (TAIL_DEGREES - behind) / (TAIL_DEGREES - TAIL_SOFT);
        left * left
    } else {
        0.0
    };
    if ring {
        RING_STRENGTH + (1.0 - RING_STRENGTH) * tail
    } else {
        tail
    }
}

/// How the running ring turns now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    /// How long one whole turn takes.
    pub period: Duration,
    /// How far round the ring is, as a share of a turn: `0.0..1.0`, clockwise from the top.
    pub phase: f64,
}

/// The turn of the running ring for a command that has run `elapsed`: one even pace from start to
/// end ([`TURN_PERIOD`], or [`BREATHE_PERIOD`] for a line that breathes); `phase` is where in the
/// turn the command's age puts it, so a row drawn again keeps its line where it was. The ring is
/// handed to the window server to turn at that pace, not stepped from here. Under Reduce Motion it
/// does not turn: `None`, the ring stands still at the top.
pub fn ring_turn(elapsed: Duration, reduce_motion: bool, running: TabRunning) -> Option<Turn> {
    if reduce_motion {
        return None;
    }
    let period = match running {
        TabRunning::Tail | TabRunning::TailRing => TURN_PERIOD,
        TabRunning::Breathe => BREATHE_PERIOD,
    };
    let whole = period.as_secs_f64();
    Some(Turn {
        period,
        phase: elapsed.as_secs_f64() % whole / whole,
    })
}

/// The angle, in radians clockwise from the top, of the ray from a tile's centre to the point
/// `fraction` (a share of a turn, any real number) of the way along its edge: the edge is a
/// rectangle `half_width` and `half_height` out from its centre with corners rounded to `radius`,
/// and the way starts at the middle of the top side and runs clockwise.
///
/// The line running round a tile's edge while a command runs is the edge seen through a tail that
/// turns about the tile's centre. A tail turned at an even rate would race through the corners (the
/// edge is farther off there) at twice the pace it keeps along the sides; turned by this angle at
/// an even rate in `fraction`, its head keeps an even pace along the edge.
pub fn edge_angle(half_width: f64, half_height: f64, radius: f64, fraction: f64) -> f64 {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    enum Piece {
        /// From one point to another.
        Line((f64, f64), (f64, f64)),
        /// A quarter circle about a centre, from this angle (clockwise on a screen whose y goes
        /// down).
        Arc((f64, f64), f64),
    }
    let (hw, hh) = (half_width, half_height);
    let round = radius.min(hw).min(hh);
    // The corners' centres: how far the straight runs reach from the middle across and down.
    let (fw, fh) = (hw - round, hh - round);
    let pieces = [
        Piece::Line((0.0, -hh), (fw, -hh)),
        Piece::Arc((fw, -fh), -FRAC_PI_2),
        Piece::Line((hw, -fh), (hw, fh)),
        Piece::Arc((fw, fh), 0.0),
        Piece::Line((fw, hh), (-fw, hh)),
        Piece::Arc((-fw, fh), FRAC_PI_2),
        Piece::Line((-hw, fh), (-hw, -fh)),
        Piece::Arc((-fw, -fh), PI),
        Piece::Line((-fw, -hh), (0.0, -hh)),
    ];
    let length = |piece: &Piece| match *piece {
        Piece::Line((x0, y0), (x1, y1)) => (x1 - x0).hypot(y1 - y0),
        Piece::Arc(..) => round * FRAC_PI_2,
    };
    let total: f64 = pieces.iter().map(length).sum();
    let mut left = fraction.rem_euclid(1.0) * total;
    let mut at = (0.0, -hh);
    for piece in &pieces {
        let run = length(piece);
        if left <= run {
            let share = if run > 0.0 { left / run } else { 0.0 };
            at = match *piece {
                Piece::Line((x0, y0), (x1, y1)) => (x0 + (x1 - x0) * share, y0 + (y1 - y0) * share),
                Piece::Arc((cx, cy), from) => {
                    let angle = from + FRAC_PI_2 * share;
                    (cx + round * angle.cos(), cy + round * angle.sin())
                }
            };
            break;
        }
        left -= run;
    }
    let angle = at.0.atan2(-at.1);
    if angle < 0.0 { angle + TAU } else { angle }
}

/// One turn of the line round a tile's edge, in `steps` runs: the angles [`edge_angle`] gives from
/// the top round to the top again. The last is a whole turn and not the top's own `0`: between two
/// angles the window server turns evenly, and from just short of a turn to `0` it would whip the line
/// all the way back at the end of every turn.
pub fn edge_turn(half_width: f64, half_height: f64, radius: f64, steps: usize) -> Vec<f64> {
    (0..=steps)
        .map(|step| {
            if step == steps {
                std::f64::consts::TAU
            } else {
                edge_angle(half_width, half_height, radius, step as f64 / steps as f64)
            }
        })
        .collect()
}

/// What the bar's one delayed wake is set from ([`Clock::delay`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clock {
    /// The window is on screen (its occlusion state): an occluded or minimized window's bar
    /// changes nothing anybody sees.
    pub visible: bool,
    /// How long the command of the tab whose summary card is open has run, when it runs.
    pub card: Option<Duration>,
    /// The open card carries a map of its tab's panes: each pane's picture is taken afresh every
    /// [`MAP_REFRESH`] for as long as it is open.
    pub map: bool,
}

impl Clock {
    /// When the bar must look again, `None` for never: the nearest moment something it shows
    /// changes with time — the open card's running time changes (`bt_core::next_tick`, the duration
    /// counter's own clock) or the open card's map is due its panes' pictures ([`MAP_REFRESH`]).
    ///
    /// **Two arms, one wake.** A ring turns by itself at one pace, so it asks for no wake at all.
    /// The card's seconds are text, not motion, so they go on under Reduce Motion — only while the
    /// window is visible. So do the map's pictures: they are what the panes show, not an
    /// animation. **A map's wake stops when the card does** (`map` is false without a card) and
    /// when the window is not on screen. No card: no wake, the bar is idle.
    pub fn delay(&self) -> Option<Duration> {
        if !self.visible {
            return None;
        }
        self.card
            .map(bt_core::next_tick)
            .into_iter()
            .chain(self.map.then_some(MAP_REFRESH))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::identity::Agent;

    fn tabs(ids: &[u32], selected: u32) -> Tabs<u32> {
        let mut tabs = Tabs::new(ids[0]);
        for &id in &ids[1..] {
            tabs.insert(id);
        }
        tabs.select(selected);
        tabs
    }

    #[test]
    fn a_new_tab_opens_right_of_the_selected_one_and_is_selected() {
        let mut t = tabs(&[1, 2, 3], 1);
        t.insert(9);
        assert_eq!(t.ids(), &[1, 9, 2, 3]);
        assert_eq!(t.selected(), Some(9));
        t.select(3);
        t.insert(8);
        assert_eq!(
            t.ids(),
            &[1, 9, 2, 3, 8],
            "after the last tab it is the new last"
        );
        t.insert(2);
        assert_eq!(t.ids(), &[1, 9, 2, 3, 8], "a known id is not added twice");
        assert_eq!(t.selected(), Some(2), "it is selected instead");
    }

    #[test]
    fn closing_the_selected_tab_selects_its_right_neighbour_else_the_left() {
        let mut t = tabs(&[1, 2, 3], 2);
        assert!(t.close(2));
        assert_eq!((t.ids(), t.selected()), (&[1, 3][..], Some(3)));
        assert!(t.close(3));
        assert_eq!(
            (t.ids(), t.selected()),
            (&[1][..], Some(1)),
            "the last: left neighbour"
        );
        assert!(t.close(1));
        assert!(t.is_empty());
        assert_eq!(t.selected(), None);
        assert!(!t.close(1), "an absent tab is a no-op");
    }

    #[test]
    fn closing_another_tab_keeps_the_selection() {
        let mut t = tabs(&[1, 2, 3, 4], 3);
        assert!(t.close(1));
        assert_eq!((t.selected(), t.selected_index()), (Some(3), Some(1)));
        assert!(t.close(4));
        assert_eq!((t.selected(), t.selected_index()), (Some(3), Some(1)));
    }

    #[test]
    fn a_moved_tab_takes_the_selection_with_it() {
        let mut t = tabs(&[1, 2, 3, 4], 2);
        assert!(t.move_to(2, 3));
        assert_eq!(t.ids(), &[1, 3, 4, 2]);
        assert_eq!(t.selected(), Some(2));
        assert!(t.move_to(4, 0));
        assert_eq!(t.ids(), &[4, 1, 3, 2]);
        assert_eq!((t.selected(), t.selected_index()), (Some(2), Some(3)));
        assert!(t.move_to(4, 99), "past the end is the end");
        assert_eq!(t.ids(), &[1, 3, 2, 4]);
        assert!(!t.move_to(4, 3), "already there");
        assert!(!t.move_to(7, 0), "absent");
    }

    #[test]
    fn next_and_previous_wrap_around() {
        let t = tabs(&[1, 2, 3], 3);
        assert_eq!(t.adjacent(true), Some(1));
        assert_eq!(t.adjacent(false), Some(2));
        let t = tabs(&[1, 2, 3], 1);
        assert_eq!(t.adjacent(false), Some(3));
        assert_eq!(Tabs::new(5).adjacent(true), Some(5), "one tab: itself");
        let mut empty = Tabs::new(5);
        empty.close(5);
        assert_eq!(empty.adjacent(true), None);
        assert!(!empty.select(5));
    }

    #[test]
    fn selecting_reports_a_change_only() {
        let mut t = tabs(&[1, 2], 1);
        assert!(t.select(2));
        assert!(!t.select(2), "already selected");
        assert!(!t.select(7), "absent");
        assert_eq!(t.selected(), Some(2));
    }

    #[test]
    fn numbered_tabs_select_the_nth_or_nothing() {
        assert_eq!(tab_index(1, 3), Some(0));
        assert_eq!(tab_index(3, 3), Some(2));
        assert_eq!(tab_index(4, 3), None, "a nonexistent tab is a no-op");
        assert_eq!(tab_index(8, 8), Some(7));
        assert_eq!(
            tab_index(8, 20),
            Some(7),
            "⌘8 is the eighth even with more than nine tabs"
        );
    }

    #[test]
    fn nine_selects_the_last_tab() {
        assert_eq!(tab_index(9, 1), Some(0), "with a single tab ⌘9 is that tab");
        assert_eq!(tab_index(9, 3), Some(2));
        assert_eq!(tab_index(9, 20), Some(19));
    }

    #[test]
    fn no_tabs_or_unknown_tags_select_nothing() {
        assert_eq!(tab_index(1, 0), None);
        assert_eq!(tab_index(9, 0), None);
        assert_eq!(tab_index(0, 3), None);
        assert_eq!(tab_index(10, 12), None);
    }

    #[test]
    fn the_shortcut_reaches_the_tab_by_its_order() {
        let t = tabs(&[10, 20, 30], 10);
        assert_eq!(t.by_shortcut(2), Some(20));
        assert_eq!(t.by_shortcut(9), Some(30));
        assert_eq!(t.by_shortcut(4), None);
    }

    #[test]
    fn hints_name_the_first_eight_and_the_last() {
        let hints = |count| -> Vec<Option<String>> {
            (0..count)
                .map(|index| shortcut_hint(index, count, Mods::CMD))
                .collect()
        };
        let three: Vec<_> = hints(3).into_iter().flatten().collect();
        assert_eq!(
            three,
            ["⌘1", "⌘2", "⌘3"],
            "the last of three is ⌘3, its own key"
        );
        let twelve = hints(12);
        assert_eq!(twelve[7].as_deref(), Some("⌘8"));
        assert_eq!(
            &twelve[8..11],
            &[None, None, None],
            "the ones in between have none"
        );
        assert_eq!(twelve[11].as_deref(), Some("⌘9"));
        assert_eq!(shortcut_hint(8, 9, Mods::CMD).as_deref(), Some("⌘9"));
        assert_eq!(shortcut_hint(3, 3, Mods::CMD), None, "past the end");
        // The modifiers are the family's: the file moves them, the hint follows.
        let option = Mods::NONE.with(bt_core::Modifier::Option);
        assert_eq!(shortcut_hint(2, 3, option).as_deref(), Some("⌥3"));
        let both = Mods::CMD.with(bt_core::Modifier::Ctrl);
        assert_eq!(shortcut_hint(0, 3, both).as_deref(), Some("⌃⌘1"));
    }

    #[test]
    fn every_hint_names_the_key_that_reaches_its_tab() {
        for count in 1..=20 {
            for index in 0..count {
                let Some(hint) = shortcut_hint(index, count, Mods::CMD) else {
                    continue;
                };
                let digit = hint.trim_start_matches('⌘').parse::<u8>().unwrap();
                assert_eq!(tab_index(digit, count), Some(index), "{hint} of {count}");
            }
        }
    }

    /// A tab that joins from another window goes to the end and leaves the selection where
    /// it was — Merge All Windows brings tabs in without changing what the window shows.
    #[test]
    fn an_appended_tab_goes_last_and_selects_nothing() {
        let mut t = tabs(&[1, 2, 3], 2);
        assert!(t.append(9));
        assert_eq!(t.ids(), &[1, 2, 3, 9]);
        assert_eq!((t.selected(), t.selected_index()), (Some(2), Some(1)));
        assert!(!t.append(2), "a known id is not added twice");
        assert_eq!(t.ids(), &[1, 2, 3, 9]);
        assert_eq!(t.selected(), Some(2));
    }

    /// A tab let go on a strip lands where the pointer let it go and is the one on screen.
    #[test]
    fn a_dropped_tab_lands_at_its_place_and_is_selected() {
        let mut t = tabs(&[1, 2, 3], 2);
        t.insert_at(9, 1);
        assert_eq!(t.ids(), &[1, 9, 2, 3]);
        assert_eq!((t.selected(), t.selected_index()), (Some(9), Some(1)));
        t.insert_at(8, 0);
        assert_eq!(t.ids(), &[8, 1, 9, 2, 3], "before the first");
        t.insert_at(7, 99);
        assert_eq!(t.ids(), &[8, 1, 9, 2, 3, 7], "past the end is the end");
        assert_eq!(t.selected(), Some(7));
        t.insert_at(8, 5);
        assert_eq!(
            t.ids(),
            &[1, 9, 2, 3, 7, 8],
            "a known id moves instead of being added twice"
        );
        assert_eq!(t.selected(), Some(8));
    }

    /// One unit a character: a title's width is how many it has.
    fn counted(text: &str) -> f64 {
        text.chars().count() as f64
    }

    #[test]
    fn a_title_that_fits_is_left_whole() {
        assert_eq!(fit_title("zsh", 10.0, counted), "zsh");
        assert_eq!(
            fit_title("exactly10!", 10.0, counted),
            "exactly10!",
            "to the edge"
        );
        assert_eq!(fit_title("", 0.0, counted), "");
    }

    #[test]
    fn a_title_that_fits_its_room_does_not_fade() {
        assert!(!title_overflows(100.0, 100.0), "to the edge");
        assert!(!title_overflows(99.2, 100.0));
        assert!(!title_overflows(0.0, 0.0), "no room, nothing to show");
        assert!(
            !title_overflows(40.0, 0.5),
            "a room under a point is no room"
        );
    }

    #[test]
    fn a_title_that_does_not_fit_fades() {
        assert!(title_overflows(160.0, 140.0));
        // The type's width is whole points to the frame that holds it.
        assert!(title_overflows(140.2, 140.0));
    }

    #[test]
    fn the_fade_never_takes_more_than_the_room() {
        assert_eq!(title_fade(140.0), TITLE_FADE);
        assert_eq!(title_fade(10.0), 10.0);
        assert_eq!(title_fade(-4.0), 0.0);
    }

    #[test]
    fn a_fading_title_goes_smoothly_from_whole_to_gone() {
        assert_eq!(title_faded(0.0, TITLE_FADE), 0.0);
        assert_eq!(title_faded(TITLE_FADE, TITLE_FADE), 1.0);
        assert_eq!(title_faded(TITLE_FADE / 2.0, TITLE_FADE), 0.5);
        assert_eq!(title_faded(-3.0, TITLE_FADE), 0.0, "before the fade");
        assert_eq!(title_faded(40.0, TITLE_FADE), 1.0, "past the room's end");
        assert_eq!(title_faded(0.0, 0.0), 1.0, "no fade: no room to show it in");
        let mut last = 0.0;
        for at in 1..22 {
            let gone = title_faded(f64::from(at), TITLE_FADE);
            assert!(gone > last, "it only ever goes");
            last = gone;
        }
    }

    #[test]
    fn a_long_title_is_cut_to_fit_with_an_ellipsis() {
        let fitted = fit_title("Reviewing the tab drag in the title bar", 12.0, counted);
        assert_eq!(fitted, "Reviewing t…");
        assert!(counted(&fitted) <= 12.0);
        // Nothing dangles before the ellipsis: the space before a word goes.
        assert_eq!(fit_title("abc def ghi", 5.0, counted), "abc…");
        // Too narrow for any of it: the ellipsis alone.
        assert_eq!(fit_title("abcdef", 1.0, counted), "…");
    }

    #[test]
    fn a_cut_falls_between_characters_and_takes_back_an_emojis_joiner() {
        // Two-byte letters are cut whole.
        assert_eq!(fit_title("çğıöşüçğıöşü", 5.0, counted), "çğıö…");
        // The family emoji's joiner, left at the end of a cut, goes too.
        let family = "ab\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}cdef";
        let fitted = fit_title(family, 5.0, counted);
        assert_eq!(fitted, "ab\u{1f468}…");
        assert_eq!(
            fit_title("ab\u{2764}\u{fe0f}cdefgh", 4.0, counted),
            "ab\u{2764}…"
        );
    }

    #[test]
    fn the_cut_is_the_longest_that_fits_whatever_the_widths() {
        // Wide and narrow characters: the cut is measured, not counted.
        let width =
            |text: &str| -> f64 { text.chars().map(|c| if c == 'W' { 3.0 } else { 1.0 }).sum() };
        let fitted = fit_title("WWiiiiiiiiii", 9.0, width);
        assert_eq!(fitted, "WWii…");
        assert!(width(&fitted) <= 9.0);
        assert!(width("WWiii…") > 9.0, "one more would not fit");
    }

    /// The name a rename field's text asks for: trimmed, and no name at all when it is empty or
    /// says what the tab's own title already says — the tab goes back to its title.
    #[test]
    fn a_name_is_the_trimmed_draft_unless_it_is_empty_or_the_title() {
        assert_eq!(custom_name("build", "zsh"), Some("build".to_owned()));
        assert_eq!(
            custom_name("  build server\t", "zsh"),
            Some("build server".to_owned())
        );
        assert_eq!(custom_name("", "zsh"), None);
        assert_eq!(custom_name(" \t\n ", "zsh"), None, "blank is empty");
        assert_eq!(custom_name("zsh", "zsh"), None, "the title is no name");
        assert_eq!(
            custom_name(" zsh ", "zsh "),
            None,
            "up to the edges of both"
        );
        assert_eq!(
            custom_name("Zsh", "zsh"),
            Some("Zsh".to_owned()),
            "case counts"
        );
        assert_eq!(custom_name("ünï çode", ""), Some("ünï çode".to_owned()));
    }

    /// A menu item carries a tab in its `tag`; zero is the selected tab, which no tab id may
    /// be taken for (ids count from zero).
    #[test]
    fn a_menu_tag_names_a_tab_and_zero_names_none() {
        assert_eq!(tab_of_menu_tag(0), None);
        assert_eq!(tab_of_menu_tag(-1), None);
        for id in [0, 1, 7, 12_345, u32::MAX.into()] {
            assert_eq!(tab_of_menu_tag(menu_tag(id)), Some(id));
            assert_ne!(menu_tag(id), 0);
        }
    }

    #[test]
    fn the_list_dot_wears_the_role_of_what_the_tab_reports() {
        assert_eq!(list_dot(Indicator::Running), Tone::Accent);
        assert_eq!(list_dot(Indicator::Question), Tone::Warning);
        assert_eq!(list_dot(Indicator::Uploading), Tone::Accent);
        assert_eq!(list_dot(Indicator::Failed), Tone::Error);
        assert_eq!(list_dot(Indicator::Finished), Tone::Success);
    }

    /// The list's row key is the digit of the hint, for exactly the tabs that have a hint.
    #[test]
    fn a_list_row_has_the_digit_its_hint_names() {
        for count in 1..=12 {
            for index in 0..count {
                let digit = shortcut_digit(index, count);
                let hint = shortcut_hint(index, count, Mods::CMD);
                assert_eq!(
                    hint,
                    digit.map(|digit| format!("⌘{digit}")),
                    "{index}/{count}"
                );
            }
        }
        assert_eq!(shortcut_digit(3, 3), None);
    }

    /// Show All Tabs opens where its button is — or would be, when the tabs fit and the button
    /// is not there: one place for both, the same step left of `+`.
    #[test]
    fn the_list_has_a_place_even_when_no_button_shows() {
        let overflowing = bar(720.0, 12).layout();
        assert_eq!(overflowing.list, Some(652.0));
        assert_eq!(overflowing.list_slot(), 652.0);
        let fitting = bar(1000.0, 3).layout();
        assert_eq!(fitting.list, None);
        assert_eq!(fitting.list_slot(), fitting.new_tab - BUTTON_GAP - BUTTON);
        let single = bar(1000.0, 1).layout();
        assert_eq!(single.list_slot(), single.new_tab - BUTTON_GAP - BUTTON);
    }

    fn bar(width: f64, count: usize) -> Bar {
        Bar {
            width,
            leading: 84.0,
            count,
            selected: 0,
            hovered: None,
            dragged: None,
            scroll: 0.0,
            warning: false,
            corner: 20.0,
        }
    }

    fn xs(strip: &Strip) -> Vec<(f64, f64)> {
        strip
            .chips
            .iter()
            .map(|chip| (chip.x, chip.width))
            .collect()
    }

    #[test]
    fn a_lone_tab_under_a_group_button_is_a_chip() {
        let leading = 84.0 + 72.0 + GROUP_BUTTON_GAP;
        let lone = Bar {
            leading,
            ..bar(1000.0, 1)
        };
        let strip = lone.layout_chips_with(|_| false);
        assert_eq!(
            xs(&strip),
            [(leading, MAX_WIDTH)],
            "a tab like any other, at its widest, where the button leaves room"
        );
        assert!(!strip.overflow && strip.separators.is_empty());
        assert_eq!(strip.new_tab, 964.0);
        assert_ne!(
            lone.layout().chips,
            strip.chips,
            "the window's title is the other reading of one tab"
        );
        for count in [2, 5, 12] {
            let many = bar(1000.0, count);
            assert_eq!(
                many.layout_chips_with(|_| false),
                many.layout(),
                "two tabs or more lay out as they always did"
            );
        }
    }

    #[test]
    fn the_group_button_grows_with_its_name_between_72_and_a_tabs_widest() {
        assert_eq!(group_button_width(None, false), 32.0, "the stack alone");
        assert_eq!(group_button_width(Some(10.0), false), 72.0);
        assert_eq!(group_button_width(Some(50.2), false), 95.0, "whole points");
        assert_eq!(group_button_width(Some(400.0), false), MAX_WIDTH);
        assert_eq!(
            group_button_width(Some(10.0), true),
            120.0,
            "room for the field while the name is typed"
        );
        assert_eq!(group_button_width(Some(90.0), true), 134.0);
        assert_eq!(group_button_width(Some(400.0), true), MAX_WIDTH);
    }

    #[test]
    fn the_group_list_stands_in_rows_with_a_rule_under_the_ungrouped_one() {
        let list = group_list(3, 100.0);
        assert_eq!(
            list.rows,
            [
                Span::new(6.0, 30.0),
                Span::new(47.0, 30.0),
                Span::new(78.0, 30.0)
            ],
            "rows 30 pt high, a point apart; the ungrouped row's rule makes room under it"
        );
        assert_eq!(list.rules, [41.5, 113.5]);
        assert_eq!(list.new_row, Span::new(119.0, 30.0));
        assert_eq!(list.height, 155.0);
        assert_eq!(list.width, GROUP_LIST_MIN);
        assert_eq!(group_list(5, 100.0).height, list.height + 2.0 * 31.0);
        assert_eq!(group_list_width(150.0), 260.0, "wide enough for the name");
        assert_eq!(group_list_width(300.0), GROUP_LIST_MAX);
    }

    #[test]
    fn a_group_row_held_over_the_list_is_let_go_by_the_middles_of_the_rows() {
        // Rows: ungrouped (6..36), api (47..77), web (78..108): two groups, three slots.
        let list = group_list(3, 100.0);
        // Over the ungrouped row and the upper half of api's: before api.
        assert_eq!(list.group_slot(10.0), 0);
        assert_eq!(list.group_slot(50.0), 0);
        // Below api's middle, above web's: between them.
        assert_eq!(list.group_slot(70.0), 1);
        assert_eq!(list.group_slot(80.0), 1);
        // Below web's middle and past the rows: the end.
        assert_eq!(list.group_slot(100.0), 2);
        assert_eq!(list.group_slot(500.0), 2);
        // The lines: in the gap above api's row, above web's, and under the last.
        assert_eq!(list.slot_line(0), 46.5);
        assert_eq!(list.slot_line(1), 77.5);
        assert_eq!(list.slot_line(2), 108.5);
    }

    #[test]
    fn one_tab_is_a_centred_title_and_a_plus() {
        let strip = bar(1000.0, 1).layout();
        assert_eq!(strip.new_tab, 964.0, "8 from the right edge");
        assert_eq!(
            xs(&strip),
            [(84.0, 832.0)],
            "as far from both edges as the lights"
        );
        assert_eq!(
            strip.span,
            Span::new(84.0, 872.0),
            "no drag margin with one tab"
        );
        assert!(!strip.overflow && strip.separators.is_empty());
        assert_eq!((strip.list, strip.warning), (None, None));
        let warned = Bar {
            warning: true,
            ..bar(1000.0, 1)
        }
        .layout();
        assert_eq!(
            warned.warning, None,
            "the diagnostic stays beside the title"
        );
    }

    #[test]
    fn the_buttons_follow_the_windows_corner() {
        let fit = |inset: f64, radius: f64| Fit { inset, radius };
        assert_eq!(
            Fit::of(0.0),
            fit(EDGE, BUTTON_RADIUS),
            "square: the tabs' look"
        );
        assert_eq!(
            Fit::of(12.0),
            fit(EDGE, BUTTON_RADIUS),
            "small: still the tabs' look"
        );
        assert_eq!(Fit::of(20.0), fit(EDGE, 12.0), "the radius gives way first");
        assert_eq!(Fit::of(30.0), fit(16.0, BUTTON / 2.0), "then the inset");
        for corner in [16.0, 20.0, 24.0, 30.0] {
            let Fit { inset, radius } = Fit::of(corner);
            assert_eq!(
                inset + radius,
                corner,
                "a {corner} pt corner shares its centre across"
            );
        }

        // The whole right side moves with `+`; the strip yields the space.
        let square = Bar {
            warning: true,
            corner: 0.0,
            ..bar(1000.0, 3)
        }
        .layout();
        assert_eq!((square.new_tab, square.warning), (964.0, Some(932.0)));
        assert_eq!(square.fit.radius, BUTTON_RADIUS);
        let round = Bar {
            warning: true,
            corner: 30.0,
            ..bar(1000.0, 3)
        }
        .layout();
        assert_eq!((round.new_tab, round.warning), (956.0, Some(924.0)));
        assert_eq!(round.span, Span::new(84.0, 800.0));
        let single = Bar {
            corner: 30.0,
            ..bar(1000.0, 1)
        }
        .layout();
        assert_eq!(single.new_tab, 956.0);
        assert!(single.chips[0].end() <= single.new_tab - EDGE);
    }

    #[test]
    fn the_plus_keeps_an_even_gap_round_a_rounded_corner() {
        // macOS 26.4.1's: a 20 pt corner and a 40 pt title row the button is centred in.
        let (corner, row) = (20.0, 40.0);
        let Fit { inset, radius } = Fit::of(corner);
        let top = (row - BUTTON) / 2.0;
        // Distance from a point of the button's outline to the window's outline, in points
        // from the right edge (`x`) and from the top (`y`).
        let to_window = |x: f64, y: f64| {
            if x < corner && y < corner {
                corner - (x - corner).hypot(y - corner)
            } else {
                x.min(y)
            }
        };
        // The narrowest gap round the corner of a button `inset` from the right edge.
        let narrowest = |inset: f64, radius: f64| {
            let (cx, cy) = (inset + radius, top + radius);
            (0..=90)
                .map(|degree| f64::from(degree).to_radians())
                .map(|angle| to_window(cx - radius * angle.cos(), cy - radius * angle.sin()))
                .fold(f64::INFINITY, f64::min)
        };
        let gap = narrowest(inset, radius);
        assert!(
            gap >= top - 1e-9,
            "pinches to {gap} below the top gap {top}"
        );
        let pinched = narrowest(EDGE, BUTTON_RADIUS);
        assert!(pinched < top - 1.0, "the tabs' radius pinched: {pinched}");
    }

    #[test]
    fn the_centred_title_keeps_clear_of_the_plus_without_lights() {
        // Full screen: the lights are hidden and the strip may start near the edge.
        let strip = Bar {
            leading: 8.0,
            ..bar(1000.0, 1)
        }
        .layout();
        assert_eq!(xs(&strip), [(44.0, 912.0)]);
        assert!(strip.chips[0].end() <= strip.new_tab - EDGE);
    }

    #[test]
    fn a_few_tabs_sit_left_at_their_widest() {
        let strip = bar(1000.0, 3).layout();
        assert_eq!(
            strip.span,
            Span::new(84.0, 840.0),
            "plus − 8 − 32 is the strip's end: a 40 pt gap"
        );
        assert_eq!(xs(&strip), [(84.0, 184.0), (274.0, 184.0), (464.0, 184.0)]);
        assert!(!strip.overflow);
        assert_eq!((strip.max_scroll, strip.scroll), (0.0, 0.0));
        assert!(!strip.fade_leading && !strip.fade_trailing);
    }

    #[test]
    fn more_tabs_shrink_to_share_the_strip() {
        let strip = bar(1000.0, 5).layout();
        // (840 + 6) / 5 − 6 = 163.2, whole points.
        assert_eq!(strip.chips[0].width, 163.0);
        assert_eq!(strip.chips[4].x, 84.0 + 4.0 * 169.0);
        assert!(!strip.overflow);
        let six = bar(1000.0, 6).layout();
        assert!(!six.overflow, "135 still fits");
        assert_eq!(six.chips[0].width, 135.0);
        let seven = bar(1000.0, 7).layout();
        assert!(seven.overflow, "114.86 would be below the minimum");
        assert_eq!(seven.chips[0].width, MIN_WIDTH);
    }

    #[test]
    fn overflowing_tabs_stop_at_the_minimum_and_scroll() {
        // Twelve tabs in a 720 pt window: well past what fits.
        let strip = bar(720.0, 12).layout();
        assert!(strip.overflow);
        assert_eq!(strip.new_tab, 684.0);
        assert_eq!(strip.list, Some(652.0), "Show All Tabs, 4 left of +");
        assert_eq!(strip.span, Span::new(84.0, 528.0));
        assert!(strip.chips.iter().all(|chip| chip.width == MIN_WIDTH));
        assert_eq!(strip.chips[11].x, 84.0 + 11.0 * 126.0);
        // 12 × 126 − 6 = 1506 of tabs in a 528 strip.
        assert_eq!(strip.max_scroll, 978.0);
        assert!(!strip.fade_leading && strip.fade_trailing, "at the start");

        let end = Bar {
            scroll: 978.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert!(end.fade_leading && !end.fade_trailing, "at the end");
        assert_eq!(
            end.chips[11].end(),
            end.span.end(),
            "the last tab ends at the edge"
        );

        let middle = Bar {
            scroll: 400.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert!(middle.fade_leading && middle.fade_trailing);
        assert_eq!(middle.chips[0].x, 84.0 - 400.0);

        let past = Bar {
            scroll: 5000.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert_eq!(past.scroll, 978.0, "clamped");
        let before = Bar {
            scroll: -3.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert_eq!(before.scroll, 0.0);
        let almost = Bar {
            scroll: 977.5,
            ..bar(720.0, 12)
        }
        .layout();
        assert!(
            !almost.fade_trailing,
            "half a point from the end is the end"
        );
    }

    #[test]
    fn the_warning_joins_the_buttons_on_the_left() {
        let strip = Bar {
            warning: true,
            ..bar(1000.0, 3)
        }
        .layout();
        assert_eq!((strip.new_tab, strip.warning), (964.0, Some(932.0)));
        assert_eq!(
            strip.span,
            Span::new(84.0, 808.0),
            "the strip yields its space"
        );
        let overflowing = Bar {
            warning: true,
            ..bar(720.0, 12)
        }
        .layout();
        assert_eq!(
            overflowing.list,
            Some(652.0),
            "Show All Tabs stays next to +"
        );
        assert_eq!(overflowing.warning, Some(620.0));
        assert_eq!(overflowing.span, Span::new(84.0, 496.0));
    }

    #[test]
    fn a_window_too_narrow_for_its_tabs_still_lays_out() {
        let strip = bar(170.0, 3).layout();
        assert!(strip.overflow);
        assert_eq!(strip.span.width, 0.0, "no room left, not negative");
        assert_eq!(strip.max_scroll, 3.0 * 126.0 - 6.0);
        assert!(strip.chips.iter().all(|chip| chip.x.is_finite()));
        let none = bar(1000.0, 0).layout();
        assert!(none.chips.is_empty() && none.separators.is_empty() && !none.overflow);
    }

    #[test]
    fn separators_show_only_between_two_quiet_tabs() {
        let strip = Bar {
            selected: 1,
            ..bar(1000.0, 4)
        }
        .layout();
        // Gaps 0–1 and 1–2 touch the selected tab; only 2–3 shows, in the middle of its gap.
        assert_eq!(strip.separators, [strip.chips[2].end() + CHIP_GAP / 2.0]);
        let hovered = Bar {
            selected: 1,
            hovered: Some(3),
            ..bar(1000.0, 4)
        }
        .layout();
        assert!(hovered.separators.is_empty());
        let dragged = Bar {
            selected: 0,
            dragged: Some(2),
            ..bar(1000.0, 5)
        }
        .layout();
        assert_eq!(
            dragged.separators,
            [dragged.chips[3].end() + CHIP_GAP / 2.0]
        );
        // A tab whose ground fills with a transfer is lit like a hovered one: its two gaps go.
        let filling = Bar {
            selected: 0,
            ..bar(1000.0, 5)
        }
        .layout_with(|index| index == 3);
        assert_eq!(
            filling.separators,
            [filling.chips[1].end() + CHIP_GAP / 2.0]
        );
        assert_eq!(
            bar(1000.0, 5).layout_with(|_| false),
            bar(1000.0, 5).layout(),
            "nothing filling is the plain layout"
        );
    }

    #[test]
    fn selecting_a_tab_scrolls_it_into_view_with_a_margin() {
        let strip = bar(720.0, 12).layout();
        assert_eq!(strip.revealing(11), 978.0, "the last one: the strip's end");
        // Tab 5 spans 630..750; brought to 24 from the trailing edge.
        assert_eq!(strip.revealing(5), 750.0 - 528.0 + REVEAL_MARGIN);
        assert_eq!(strip.revealing(0), 0.0);
        let scrolled = Bar {
            scroll: 242.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert_eq!(scrolled.revealing(3), 242.0, "already in view");
        // Tab 2 spans 252..372: within 24 of the leading edge.
        assert_eq!(scrolled.revealing(2), 252.0 - REVEAL_MARGIN);
        assert_eq!(bar(1000.0, 3).layout().revealing(2), 0.0, "nothing scrolls");
    }

    #[test]
    fn the_wheel_moves_along_its_dominant_axis_within_the_ends() {
        let strip = Bar {
            scroll: 100.0,
            ..bar(720.0, 12)
        }
        .layout();
        assert_eq!(strip.wheeled(30.0, 5.0), 130.0);
        assert_eq!(
            strip.wheeled(-2.0, -40.0),
            60.0,
            "vertical wheels scroll too"
        );
        assert_eq!(strip.wheeled(-500.0, 0.0), 0.0);
        assert_eq!(strip.wheeled(0.0, 5000.0), 978.0);
        assert_eq!(bar(1000.0, 3).layout().wheeled(40.0, 0.0), 0.0);
    }

    #[test]
    fn a_press_becomes_a_carry_past_the_slop_whichever_way() {
        let strip = bar(1000.0, 3).layout();
        let press = (strip.chips[0].x + 16.0, 20.0);
        let grip = Grip::new(&strip, 0, press).unwrap();
        let moved = |along: f64, across: f64| grip.track((press.0 + along, press.1 + across));
        assert_eq!(moved(0.0, 0.0), Drag::Press);
        assert_eq!(moved(3.0, 0.0), Drag::Press);
        assert_eq!(moved(-3.0, 2.0), Drag::Press, "either way, under the slop");
        assert_eq!(moved(DRAG_SLOP, 0.0), Drag::Carry, "along the strip");
        assert_eq!(moved(0.0, -DRAG_SLOP), Drag::Carry, "out of it");
        assert_eq!(
            moved(3.0, 3.0),
            Drag::Carry,
            "the travel, not one axis of it"
        );
    }

    #[test]
    fn a_lone_tab_or_an_absent_one_cannot_be_gripped() {
        let single = bar(1000.0, 1).layout();
        assert_eq!(
            Grip::new(&single, 0, (500.0, 20.0)),
            None,
            "its title moves the window"
        );
        let three = bar(1000.0, 3).layout();
        assert_eq!(Grip::new(&three, 3, (500.0, 20.0)), None);
        let column = side(564.0, 4).layout();
        assert!(
            Grip::new(&column, 4, (100.0, 100.0)).is_none(),
            "no such row"
        );
    }

    #[test]
    fn a_carried_pane_over_a_tabs_middle_means_that_tab() {
        let strip = bar(1000.0, 3).layout();
        // Tabs are 184 wide from 84, 270 and 456; the middle is 18%..82% of a tab.
        let first = strip.chips[0];
        assert_eq!(
            strip.pane_over(first.x + first.width / 2.0),
            PaneOver::OnTab { index: 0 }
        );
        assert_eq!(
            strip.pane_over(strip.chips[1].x + 92.0),
            PaneOver::OnTab { index: 1 }
        );
        assert_eq!(
            strip.pane_over(strip.chips[2].x + 92.0),
            PaneOver::OnTab { index: 2 }
        );
        let core_from = first.x + TAB_CORE_FROM * first.width;
        let core_to = first.x + TAB_CORE_TO * first.width;
        assert_eq!(
            strip.pane_over(core_from - 1e-6),
            PaneOver::Between { gap: 0 }
        );
        assert_eq!(
            strip.pane_over(core_from + 1e-6),
            PaneOver::OnTab { index: 0 }
        );
        assert_eq!(
            strip.pane_over(core_to - 1e-6),
            PaneOver::OnTab { index: 0 }
        );
        assert_eq!(
            strip.pane_over(core_to + 1e-6),
            PaneOver::Between { gap: 1 }
        );
        assert_eq!(
            strip.pane_over(first.x),
            PaneOver::Between { gap: 0 },
            "a tab's own edge"
        );
    }

    #[test]
    fn a_carried_pane_between_tabs_means_a_new_tab_at_that_place() {
        let strip = bar(1000.0, 3).layout();
        // The 2 pt gaps: 268..270 and 454..456. A point there is between the tabs either side.
        assert_eq!(strip.pane_over(269.0), PaneOver::Between { gap: 1 });
        assert_eq!(strip.pane_over(455.0), PaneOver::Between { gap: 2 });
        // The edges of a tab lead to the gap on their side.
        assert_eq!(
            strip.pane_over(strip.chips[1].x + 5.0),
            PaneOver::Between { gap: 1 }
        );
        assert_eq!(
            strip.pane_over(strip.chips[1].end() - 5.0),
            PaneOver::Between { gap: 2 }
        );
        // Past the last tab but inside the strip, and outside the strip altogether.
        assert_eq!(
            strip.pane_over(strip.chips[2].end() + 10.0),
            PaneOver::Between { gap: 3 }
        );
        assert_eq!(
            strip.pane_over(strip.span.end()),
            PaneOver::Between { gap: 3 }
        );
        assert_eq!(strip.pane_over(9999.0), PaneOver::Between { gap: 3 });
        assert_eq!(strip.pane_over(10.0), PaneOver::Between { gap: 0 });
    }

    #[test]
    fn the_line_between_tabs_stands_in_the_gap_it_names() {
        let strip = bar(1000.0, 3).layout();
        for gap in 1..3 {
            let line = strip.between(gap);
            assert!(
                strip.chips[gap - 1].end() <= line && line <= strip.chips[gap].x,
                "gap {gap}: {line}"
            );
            assert_eq!(
                strip.pane_over(line),
                PaneOver::Between { gap },
                "the line is where letting go puts the tab"
            );
        }
        assert!(strip.between(3) >= strip.chips[2].end(), "past the last");
        assert!(strip.between(0) > strip.span.x, "inside the strip");
        assert!(strip.between(3) < strip.span.end());
    }

    #[test]
    fn a_lone_tabs_title_takes_a_carried_pane_like_any_tab() {
        let strip = bar(1000.0, 1).layout();
        let title = strip.chips[0];
        assert_eq!(
            strip.pane_over(title.x + title.width / 2.0),
            PaneOver::OnTab { index: 0 }
        );
        assert_eq!(
            strip.pane_over(title.x + 0.1 * title.width),
            PaneOver::Between { gap: 0 }
        );
        assert_eq!(
            strip.pane_over(title.end() - 0.1 * title.width),
            PaneOver::Between { gap: 1 }
        );
    }

    #[test]
    fn a_scrolled_strip_is_read_where_its_tabs_are_in_view() {
        let scrolled = Bar {
            scroll: 242.0,
            ..bar(720.0, 12)
        }
        .layout();
        // Tab 2 is 86..206 on screen.
        assert_eq!(scrolled.pane_over(146.0), PaneOver::OnTab { index: 2 });
        assert_eq!(scrolled.pane_over(100.0), PaneOver::Between { gap: 2 });
        assert_eq!(
            scrolled.pane_over(10.0),
            PaneOver::Between { gap: 0 },
            "left of the strip"
        );
        assert_eq!(SPRING_DELAY, Duration::from_millis(550));
    }

    #[test]
    fn a_pane_going_into_a_tab_does_not_select_it() {
        let mut t = tabs(&[1, 2, 3], 2);
        assert!(
            !t.pane_to_tab(2, false, 3),
            "the source tab keeps its other panes"
        );
        assert_eq!((t.ids(), t.selected()), (&[1, 2, 3][..], Some(2)));
        assert!(!t.pane_to_tab(2, true, 2), "into its own tab is no move");
        assert!(!t.pane_to_tab(2, true, 9), "into a tab that is not here");
        assert!(!t.pane_to_tab(9, true, 3), "out of a tab that is not here");
        assert_eq!((t.ids(), t.selected()), (&[1, 2, 3][..], Some(2)));
    }

    #[test]
    fn an_emptied_tab_closes_and_the_tab_the_pane_went_to_comes_forward() {
        // The selected tab emptied: the pane's new tab is selected, not the right neighbour.
        let mut t = tabs(&[1, 2, 3], 2);
        assert!(t.pane_to_tab(2, true, 3));
        assert_eq!((t.ids(), t.selected()), (&[1, 3][..], Some(3)));
        // The other side, so the choice is not the neighbour by luck.
        let mut t = tabs(&[1, 2, 3], 2);
        assert!(t.pane_to_tab(2, true, 1));
        assert_eq!((t.ids(), t.selected()), (&[1, 3][..], Some(1)));
        // A background tab emptied: what is on screen stays.
        let mut t = tabs(&[1, 2, 3], 3);
        assert!(t.pane_to_tab(1, true, 2));
        assert_eq!((t.ids(), t.selected()), (&[2, 3][..], Some(3)));
        // The target was opened by resting on it, and the source — behind it — empties.
        let mut t = tabs(&[1, 2, 3], 3);
        assert!(t.pane_to_tab(2, true, 3));
        assert_eq!((t.ids(), t.selected()), (&[1, 3][..], Some(3)));
    }

    #[test]
    fn a_pane_let_go_between_tabs_becomes_a_tab_that_is_not_selected() {
        let mut t = tabs(&[1, 2, 3], 2);
        assert_eq!(t.pane_to_new_tab(2, 3, 9, 0), NewTab::Created);
        assert_eq!((t.ids(), t.selected()), (&[9, 1, 2, 3][..], Some(2)));
        let mut t = tabs(&[1, 2, 3], 1);
        assert_eq!(t.pane_to_new_tab(1, 2, 9, 2), NewTab::Created);
        assert_eq!((t.ids(), t.selected()), (&[1, 2, 9, 3][..], Some(1)));
        let mut t = tabs(&[1, 2, 3], 1);
        assert_eq!(t.pane_to_new_tab(1, 2, 9, 99), NewTab::Created);
        assert_eq!(
            (t.ids(), t.selected()),
            (&[1, 2, 3, 9][..], Some(1)),
            "past the end is the end"
        );
        assert_eq!(
            t.pane_to_new_tab(1, 2, 9, 0),
            NewTab::Unchanged,
            "the id is taken"
        );
        assert_eq!(
            t.pane_to_new_tab(8, 2, 10, 0),
            NewTab::Unchanged,
            "no such source"
        );
    }

    #[test]
    fn a_tabs_only_pane_let_go_between_tabs_moves_the_tab() {
        // [A, B, C] with A let go in gap 2 — between B and C — is [B, A, C], not [B, C, A].
        let mut t = tabs(&[1, 2, 3], 1);
        assert_eq!(t.pane_to_new_tab(1, 1, 9, 2), NewTab::Reordered);
        assert_eq!(
            (t.ids(), t.selected()),
            (&[2, 1, 3][..], Some(1)),
            "the tab keeps its id"
        );
        assert_eq!(t.selected_index(), Some(1), "and the selection stays on it");
        let mut t = tabs(&[1, 2, 3], 2);
        assert_eq!(t.pane_to_new_tab(1, 1, 9, 3), NewTab::Reordered);
        assert_eq!((t.ids(), t.selected()), (&[2, 3, 1][..], Some(2)));
        // Its own place, either side of it, is no change.
        for gap in [0, 1] {
            let mut t = tabs(&[1, 2, 3], 1);
            assert_eq!(
                t.pane_to_new_tab(1, 1, 9, gap),
                NewTab::Unchanged,
                "gap {gap}"
            );
            assert_eq!(t.ids(), &[1, 2, 3]);
        }
        for gap in [2, 3] {
            let mut t = tabs(&[1, 2, 3], 1);
            assert_eq!(
                t.pane_to_new_tab(3, 1, 9, gap),
                NewTab::Unchanged,
                "gap {gap}"
            );
        }
        let mut t = tabs(&[1, 2, 3], 1);
        assert_eq!(t.pane_to_new_tab(3, 1, 9, 0), NewTab::Reordered);
        assert_eq!(t.ids(), &[3, 1, 2]);
        assert_eq!(
            (0..=3).map(|gap| gap_to_index(1, gap)).collect::<Vec<_>>(),
            vec![0, 1, 1, 2]
        );
    }

    #[test]
    fn an_empty_strip_selects_the_first_tab_that_comes() {
        let mut t: Tabs<u64> = Tabs::empty();
        assert!(t.is_empty());
        assert_eq!((t.selected(), t.adjacent(true)), (None, None));
        t.insert(4);
        assert_eq!((t.ids(), t.selected()), (&[4][..], Some(4)));
        let mut t: Tabs<u64> = Tabs::empty();
        assert!(t.append(5));
        assert_eq!(t.selected(), Some(5), "a strip with a tab has a selection");
        let mut t: Tabs<u64> = Tabs::empty();
        t.insert_at(6, 3);
        assert_eq!((t.ids(), t.selected()), (&[6][..], Some(6)));
    }

    #[test]
    fn a_new_tab_placed_between_tabs_leaves_the_selection() {
        let mut t = tabs(&[1, 2], 1);
        assert!(t.place_new(9, 0));
        assert_eq!((t.ids(), t.selected()), (&[9, 1, 2][..], Some(1)));
        assert!(t.place_new(8, 99));
        assert_eq!((t.ids(), t.selected_index()), (&[9, 1, 2, 8][..], Some(1)));
        assert!(!t.place_new(8, 0), "already here");
    }

    #[test]
    fn a_chip_stands_like_a_row_with_its_close_and_key_at_the_right() {
        // The narrowest chip: 6.5 in, the tile, 6, and the title to 8 from the end at rest.
        let rest = Row::chip(MIN_WIDTH, Some(TILE_WIDTH), 1000.0, false);
        assert_eq!(rest.lead, Some(Span::new(ROW_LEAD, TILE_WIDTH)));
        assert_eq!(rest.title, Span::new(34.5, 77.5));
        // Under the pointer or with ⌘ held the title gives 32 to `×` and the key.
        let crowded = Row::chip(MIN_WIDTH, Some(TILE_WIDTH), 1000.0, true);
        assert_eq!(crowded.title.end(), MIN_WIDTH - CHIP_CROWDED);
        assert_eq!(
            crowded.close.x + crowded.close.width,
            MIN_WIDTH - 6.0,
            "6 from the edge"
        );
        assert_eq!(crowded.key.end(), MIN_WIDTH - 6.0, "the key where `×` is");
    }

    #[test]
    fn the_slot_under_a_point_is_the_one_whose_extent_holds_it() {
        let strip = bar(1000.0, 3).layout();
        // Slots are 190 apart from 84: 84..274, 274..464, 464..654.
        assert_eq!(strip.slot_at(100.0), 0);
        assert_eq!(strip.slot_at(273.9), 0);
        assert_eq!(
            strip.slot_at(274.0),
            1,
            "the gap between two tabs is the later one's"
        );
        assert_eq!(strip.slot_at(500.0), 2);
        assert_eq!(strip.slot_at(9999.0), 2, "right of the strip: the last");
        assert_eq!(strip.slot_at(10.0), 0, "left of it: the first");
        let scrolled = Bar {
            scroll: 242.0,
            ..bar(720.0, 12)
        }
        .layout();
        // Slots of 126 from 84 − 242: tab 2 holds 94..220, so the places follow what is in view.
        assert_eq!(scrolled.slot_at(146.0), 2);
        assert_eq!(scrolled.slot_at(219.9), 2);
        assert_eq!(scrolled.slot_at(220.0), 3);
        assert_eq!(
            scrolled.slot_at(700.0),
            11,
            "over the buttons: the end, though the tabs there are scrolled out of sight"
        );
        let single = bar(1000.0, 1).layout();
        assert_eq!(single.slot_at(700.0), 0, "a lone title has one place");
    }

    #[test]
    fn room_made_for_a_tab_moves_the_places_not_the_answer() {
        // A tab carried over a strip of 5 is placed on the strip of 6 it will make: the room
        // opens under the pointer, whatever the tabs' widths become with one more.
        let six = bar(1000.0, 6).layout();
        let x = 400.0;
        let gap = six.slot_at(x);
        let seated: Vec<usize> = (0..5).map(|index| seat(index, Some(gap))).collect();
        assert!(
            !seated.contains(&gap),
            "no tab sits where the carried one goes: {seated:?} / {gap}"
        );
        assert!(
            six.chips[gap].x <= x && x < six.chips[gap].end() + GAP,
            "the pointer is over the room that opened"
        );
    }

    #[test]
    fn the_tabs_from_a_gap_on_take_the_next_place() {
        assert_eq!(seat(0, None), 0);
        assert_eq!(seat(3, None), 3);
        assert_eq!(seat(0, Some(2)), 0);
        assert_eq!(seat(1, Some(2)), 1);
        assert_eq!(seat(2, Some(2)), 3, "the tab at the gap moves on");
        assert_eq!(seat(4, Some(2)), 5);
        assert_eq!(seat(0, Some(0)), 1);
    }

    /// Every combination of the five signals: the indicator is the first one that is on, in
    /// the order question, running, failed, finished, uploading — and nothing when none is.
    #[test]
    fn the_most_urgent_signal_is_the_indicator() {
        let order = [
            Indicator::Question,
            Indicator::Running,
            Indicator::Failed,
            Indicator::Finished,
            Indicator::Uploading,
        ];
        for bits in 0u8..32 {
            let on = |index: usize| bits & (1 << index) != 0;
            let signals = Signals {
                question: on(0),
                running: on(1),
                failed: on(2),
                finished: on(3),
                uploading: on(4),
            };
            let expected = (0..order.len())
                .find(|&index| on(index))
                .map(|index| order[index]);
            assert_eq!(indicator(signals), expected, "{signals:?}");
        }
    }

    /// The table's named rows: what the user sees when two things happen in one tab.
    #[test]
    fn a_question_outranks_a_running_command_and_a_failure_a_success() {
        assert_eq!(indicator(Signals::default()), None);
        assert_eq!(
            indicator(Signals {
                question: true,
                running: true,
                ..Signals::default()
            }),
            Some(Indicator::Question)
        );
        assert_eq!(
            indicator(Signals {
                failed: true,
                finished: true,
                ..Signals::default()
            }),
            Some(Indicator::Failed)
        );
        assert_eq!(
            indicator(Signals {
                running: true,
                uploading: true,
                ..Signals::default()
            }),
            Some(Indicator::Running)
        );
        assert_eq!(
            indicator(Signals {
                uploading: true,
                ..Signals::default()
            }),
            Some(Indicator::Uploading)
        );
    }

    /// VoiceOver names every indicator, the question in words a listener acts on.
    #[test]
    fn every_indicator_is_spoken() {
        assert_eq!(Indicator::Question.spoken(), "waiting for an answer");
        for indicator in [
            Indicator::Running,
            Indicator::Failed,
            Indicator::Finished,
            Indicator::Uploading,
        ] {
            assert!(!indicator.spoken().is_empty());
        }
    }

    const EVERY: [Option<Indicator>; 6] = [
        None,
        Some(Indicator::Question),
        Some(Indicator::Running),
        Some(Indicator::Failed),
        Some(Indicator::Finished),
        Some(Indicator::Uploading),
    ];

    /// A change plays once: the same indicator again plays nothing, whatever it is.
    #[test]
    fn the_same_indicator_plays_nothing() {
        for indicator in EVERY {
            assert_eq!(
                passage(indicator, indicator),
                Passage {
                    line: Tide::Still,
                    badge: Stir::Still
                },
                "{indicator:?}"
            );
        }
    }

    /// A command's line and the badges are two halves: a running command is only the line, every
    /// other indicator only a badge, so a change touches each half by what it moves in and out of.
    #[test]
    fn a_change_moves_the_line_and_the_badge_apart() {
        let badges = [
            Indicator::Question,
            Indicator::Failed,
            Indicator::Finished,
            Indicator::Uploading,
        ];
        let running = Some(Indicator::Running);
        // Nothing to the line, a badge arriving; and the way back.
        for badge in badges {
            let come = passage(None, Some(badge));
            assert_eq!((come.line, come.badge), (Tide::Still, Stir::Comes));
            assert_eq!(passage(None, Some(badge)).line, Tide::Still);
            // The command's line coming in sends the badge out at once, whatever it was.
            let give_way = passage(Some(badge), running);
            assert_eq!(give_way.line, Tide::Comes, "{badge:?}");
            assert_eq!(give_way.badge, Stir::Goes { wait: 0.0 }, "{badge:?}");
            // The line going out lets the badge in at once.
            let end = passage(running, Some(badge));
            assert_eq!(
                (end.line, end.badge),
                (Tide::Goes, Stir::Comes),
                "{badge:?}"
            );
        }
        // A command alone is the line alone.
        assert_eq!(
            passage(None, running),
            Passage {
                line: Tide::Comes,
                badge: Stir::Still
            }
        );
        assert_eq!(
            passage(running, None),
            Passage {
                line: Tide::Goes,
                badge: Stir::Still
            }
        );
    }

    /// A badge that becomes another one keeps its circle, whichever two they are.
    #[test]
    fn one_badge_becoming_another_turns() {
        let badges = [
            Indicator::Question,
            Indicator::Failed,
            Indicator::Finished,
            Indicator::Uploading,
        ];
        for was in badges {
            for now in badges {
                let expected = if was == now { Stir::Still } else { Stir::Turns };
                let moved = passage(Some(was), Some(now));
                assert_eq!(moved.badge, expected, "{was:?} → {now:?}");
                assert_eq!(moved.line, Tide::Still, "{was:?} → {now:?}");
            }
        }
    }

    /// Looking at a tab ends its tick or its dot after a rest, so the user sees what they looked
    /// at; a question is up in the pane in front of them already and does not wait, nor does a
    /// transfer's arrow, which the user watched go.
    #[test]
    fn a_tick_and_a_dot_stay_a_moment_after_the_look_and_a_question_does_not() {
        let after = |was: Indicator| passage(Some(was), None).badge;
        assert_eq!(after(Indicator::Finished), Stir::Goes { wait: LOOKED_HOLD });
        assert_eq!(after(Indicator::Failed), Stir::Goes { wait: LOOKED_HOLD });
        assert_eq!(after(Indicator::Question), Stir::Goes { wait: 0.0 });
        assert_eq!(after(Indicator::Uploading), Stir::Goes { wait: 0.0 });
        assert_eq!(LOOKED_HOLD, 0.6);
    }

    /// A tick or a dot that goes for another reason — a command began — does not wait.
    #[test]
    fn a_tick_that_gives_way_to_a_command_does_not_wait() {
        for was in [Indicator::Finished, Indicator::Failed] {
            assert_eq!(
                passage(Some(was), Some(Indicator::Running)).badge,
                Stir::Goes { wait: 0.0 },
                "{was:?}"
            );
        }
    }

    /// Only a running command is a line; everything else is a badge.
    #[test]
    fn only_a_running_command_is_not_a_badge() {
        for indicator in EVERY.into_iter().flatten() {
            assert_eq!(is_badge(indicator), indicator != Indicator::Running);
        }
    }

    /// The motion's numbers are the design's.
    #[test]
    fn the_motion_follows_the_design() {
        assert_eq!(BADGE_COME, 0.32);
        assert_eq!(BADGE_PEAK, 1.14);
        assert_eq!(BADGE_GO, 0.24);
        assert_eq!(BADGE_GO_TO, 0.4);
        assert_eq!(LINE_COME, 0.28);
        assert_eq!(LINE_GO, 0.24);
    }

    /// What ends while the tab is in the background marks it, by outcome; what ends while it is
    /// selected — in a window behind another too — marks nothing; looking clears both.
    #[test]
    fn an_end_the_user_did_not_see_marks_the_tab_until_it_is_selected() {
        let seen = Tally::default();
        let one = Tally {
            finished: 1,
            failed: 0,
        };
        let mut unseen = Unseen::default();
        unseen.observe(seen, one, true, Kind::Task);
        assert_eq!(unseen, Unseen::default(), "the selected tab");
        assert_eq!(unseen.kind(), None);
        unseen.observe(seen, one, false, Kind::Task);
        assert!(unseen.finished && !unseen.failed);
        assert_eq!(unseen.kind(), Some(Kind::Task), "what ended stays");
        let both = Tally {
            finished: 1,
            failed: 1,
        };
        unseen.observe(one, both, false, Kind::Agent(Agent::Codex));
        assert!(unseen.failed && unseen.finished, "a failure joins");
        assert_eq!(
            unseen.kind(),
            Some(Kind::Agent(Agent::Codex)),
            "the failure's program, which the dot is of"
        );
        unseen.observe(
            both,
            Tally {
                finished: 2,
                failed: 1,
            },
            false,
            Kind::Shell,
        );
        assert!(unseen.failed, "a later success does not hide the failure");
        assert_eq!(
            unseen.kind(),
            Some(Kind::Agent(Agent::Codex)),
            "nor the program it was of"
        );
        assert_eq!(
            indicator(Signals {
                failed: unseen.failed,
                finished: unseen.finished,
                ..Signals::default()
            }),
            Some(Indicator::Failed)
        );
        unseen.looked();
        assert_eq!(unseen, Unseen::default(), "looking forgets the program too");
        assert_eq!(unseen.kind(), None);
        unseen.observe(both, both, false, Kind::Task);
        assert_eq!(unseen, Unseen::default(), "nothing ended");
    }

    /// With only successes marked, the chip is of the latest one's program.
    #[test]
    fn the_tick_is_of_the_program_that_finished_last() {
        let mut unseen = Unseen::default();
        let at = |finished| Tally {
            finished,
            failed: 0,
        };
        unseen.observe(at(0), at(1), false, Kind::Task);
        unseen.observe(at(1), at(2), false, Kind::Editor);
        assert_eq!(unseen.kind(), Some(Kind::Editor));
    }

    /// Several ends between two looks are one mark, the counts' wrap included.
    #[test]
    fn ends_between_two_looks_are_one_mark() {
        let mut unseen = Unseen::default();
        unseen.observe(
            Tally {
                finished: u64::MAX,
                failed: 3,
            },
            Tally {
                finished: 1,
                failed: 3,
            },
            false,
            Kind::Task,
        );
        assert!(unseen.finished && !unseen.failed);
        assert_eq!(unseen.kind(), Some(Kind::Task));
    }

    /// The way a queue ended, as a tab takes it: a stop is no news, the rest of the ways it can
    /// go wrong are one failure.
    #[test]
    fn a_queue_ends_as_done_stopped_or_failed() {
        assert_eq!(Finish::of(&End::Done), Finish::Done);
        assert_eq!(Finish::of(&End::Cancelled), Finish::Stopped);
        for end in [
            End::DiskFull,
            End::Closed,
            End::Failed("Connection reset".to_owned()),
        ] {
            assert_eq!(Finish::of(&end), Finish::Failed, "{end:?}");
        }
    }

    /// The ground's end is of the work that filled it, whatever else ends in the tab.
    #[test]
    fn a_ground_plays_the_end_of_the_work_that_filled_it() {
        let work = |pane, percent, worked| PaneWork {
            pane,
            percent,
            worked,
        };
        let going = |percent| Work {
            percent: Some(percent),
            ended: None,
        };
        let over = |finish| Work {
            percent: None,
            ended: Some(finish),
        };
        let mut filled = Filled::default();
        let quiet = [work(1, None, None), work(2, None, Some(Worked::Failed))];
        assert_eq!(filled.read(&quiet, 1, false), Work::default());
        // The focused pane's percentage, else the one furthest behind.
        let both = [work(1, Some(70), None), work(2, Some(20), None)];
        assert_eq!(filled.read(&both, 1, false), going(70));
        assert_eq!(filled.read(&both, 3, false), going(20));
        // Pane 2's work is over while pane 1's goes on: the ground follows what goes on.
        let one = [work(1, Some(80), None), work(2, None, Some(Worked::Failed))];
        assert_eq!(filled.read(&one, 2, false), going(80));
        // Now that is over too: its own end, not pane 2's, however often it is read.
        let none = [
            work(1, None, Some(Worked::Done)),
            work(2, None, Some(Worked::Failed)),
        ];
        assert_eq!(filled.read(&none, 2, false), over(Finish::Done));
        assert_eq!(filled.read(&none, 2, false), over(Finish::Done));
        // The pane was closed with its work.
        filled.read(&both, 1, false);
        assert_eq!(filled.read(&none[1..], 2, false), over(Finish::Stopped));
        // A transfer of bateri's own takes the ground, and its end is told by itself.
        assert_eq!(filled.read(&both, 1, true).ended, None);
        assert_eq!(filled.read(&none, 1, false), Work::default());
    }

    /// A transfer that ends while the tab is in the background leaves a tick (success) or a dot
    /// (failure) like a command's end; one that ends while the tab is selected leaves nothing,
    /// and neither does one the user stopped; looking clears the mark.
    #[test]
    fn a_transfer_the_user_did_not_see_end_marks_the_tab_until_it_is_selected() {
        let mut unseen = Unseen::default();
        unseen.observe_transfer(Finish::Done, true, Kind::Shell);
        unseen.observe_transfer(Finish::Failed, true, Kind::Shell);
        assert_eq!(unseen, Unseen::default(), "the selected tab");
        unseen.observe_transfer(Finish::Stopped, false, Kind::Shell);
        assert_eq!(unseen, Unseen::default(), "a stop is no news");
        unseen.observe_transfer(Finish::Done, false, Kind::Task);
        assert!(unseen.finished && !unseen.failed);
        assert_eq!(
            unseen.kind(),
            Some(Kind::Task),
            "the tick is of what the pane ran"
        );
        unseen.looked();
        assert_eq!(unseen, Unseen::default(), "looking clears it");
        unseen.observe_transfer(Finish::Failed, false, Kind::Shell);
        assert!(unseen.failed && !unseen.finished);
        assert_eq!(
            indicator(Signals {
                failed: unseen.failed,
                ..Signals::default()
            }),
            Some(Indicator::Failed)
        );
    }

    /// What an agent's `bateri notify` leaves on a tab it is not looking at: the tick, until the
    /// tab is selected; nothing on the selected one.
    #[test]
    fn a_notice_an_agent_asks_for_marks_a_tab_that_is_not_the_one_on_screen() {
        let mut unseen = Unseen::default();
        unseen.noted(true, Kind::Agent(Agent::Codex));
        assert_eq!(unseen, Unseen::default(), "the selected tab");
        unseen.noted(false, Kind::Agent(Agent::Codex));
        assert!(unseen.finished && !unseen.failed);
        assert_eq!(
            indicator(Signals {
                finished: true,
                ..Signals::default()
            }),
            Some(Indicator::Finished)
        );
        unseen.looked();
        assert_eq!(unseen, Unseen::default());
    }

    /// The tick a transfer left stays while another one flows, and a failure stays above a later
    /// success: the indicator ranks both above an upload still going.
    #[test]
    fn a_second_transfer_does_not_take_the_mark_away() {
        let mut unseen = Unseen::default();
        unseen.observe_transfer(Finish::Done, false, Kind::Shell);
        let flowing = |unseen: Unseen| {
            indicator(Signals {
                finished: unseen.finished,
                failed: unseen.failed,
                uploading: true,
                ..Signals::default()
            })
        };
        assert_eq!(flowing(unseen), Some(Indicator::Finished));
        unseen.observe_transfer(Finish::Failed, false, Kind::Shell);
        unseen.observe_transfer(Finish::Done, false, Kind::Shell);
        assert_eq!(flowing(unseen), Some(Indicator::Failed));
        // A command's end and a transfer's are one mark.
        let mut mixed = Unseen::default();
        mixed.observe(
            Tally::default(),
            Tally {
                finished: 1,
                failed: 0,
            },
            false,
            Kind::Task,
        );
        mixed.observe_transfer(Finish::Done, false, Kind::Shell);
        assert!(mixed.finished && !mixed.failed);
    }

    /// The fill's end: a success runs to the far end, rests, fades; a failure rests longer where
    /// it stands; a stop only fades; Reduce Motion leaves one short fade. The tab is lit until the
    /// fade begins, and the reports' pace is the transfer line's own.
    #[test]
    fn a_fill_ends_by_what_the_transfer_came_to() {
        let done = Ending::of(Finish::Done, false);
        assert!(done.fills_up && !done.failed);
        assert_eq!((done.run, done.hold, done.fade), (0.2, 0.4, 0.4));
        assert!((done.lit() - 0.6).abs() < 1e-9 && (done.total() - 1.0).abs() < 1e-9);
        let failed = Ending::of(Finish::Failed, false);
        assert!(!failed.fills_up && failed.failed);
        assert_eq!((failed.run, failed.hold, failed.fade), (0.0, 0.7, 0.4));
        let stopped = Ending::of(Finish::Stopped, false);
        assert!(!stopped.fills_up && !stopped.failed);
        assert_eq!(
            (stopped.lit(), stopped.total()),
            (0.0, 0.4),
            "lit no longer"
        );
        for finish in [Finish::Done, Finish::Failed, Finish::Stopped] {
            let reduced = Ending::of(finish, true);
            assert_eq!(
                (reduced.run, reduced.hold, reduced.lit()),
                (0.0, 0.0, 0.0),
                "{finish:?}"
            );
            assert!(reduced.fade > 0.0 && reduced.fade < 0.4, "a short fade");
        }
        assert_eq!(
            Duration::from_secs_f64(FILL_FLOW),
            crate::upload::TICK,
            "the fill follows one report in the time between two"
        );
    }

    /// The line round a tile's edge keeps an even pace along it: its angle from the centre passes
    /// each quarter of the way at the quarter turns, rises all the way round and never goes back.
    #[test]
    fn the_edge_angle_follows_the_edge_at_an_even_pace() {
        use std::f64::consts::{FRAC_PI_2, PI, TAU};
        for (half, radius) in [(8.8, 5.6), (8.0, 0.0), (8.0, 8.0)] {
            let at = |fraction| edge_angle(half, half, radius, fraction);
            assert!(at(0.0).abs() < 1e-9, "{half} {radius}");
            for (quarter, angle) in [(0.25, FRAC_PI_2), (0.5, PI), (0.75, PI + FRAC_PI_2)] {
                assert!(
                    (at(quarter) - angle).abs() < 1e-9,
                    "{half} {radius} {quarter}"
                );
            }
            let mut last = 0.0;
            for step in 1..=400 {
                let angle = at(f64::from(step) / 400.0 - 1e-9);
                assert!(angle > last, "{half} {radius} at {step}");
                assert!(angle <= TAU + 1e-9);
                last = angle;
            }
            assert!((at(1.0) - at(0.0)).abs() < 1e-9, "a turn is a turn");
        }
        // At an even pace along the edge the ray swings faster across a side's middle (the edge
        // is near) than through a corner (it is far, and slants away).
        let swing =
            |from: f64, to: f64| edge_angle(8.8, 8.8, 5.6, to) - edge_angle(8.8, 8.8, 5.6, from);
        assert!(swing(0.23, 0.27) > swing(0.105, 0.145));
    }

    /// A wide tile's edge is walked the same way, its width and its height each where they
    /// belong: the top's straight run ends `half_width - radius` across and `half_height` up.
    #[test]
    fn a_wide_tiles_edge_angle_keeps_its_width_and_height() {
        use std::f64::consts::{FRAC_PI_2, PI};
        let (hw, hh, r) = (11.8, 9.8, 5.8);
        let total = 4.0 * (hw - r) + 4.0 * (hh - r) + 4.0 * r * FRAC_PI_2;
        let run = (hw - r) / total;
        assert!((edge_angle(hw, hh, r, run) - (hw - r).atan2(hh)).abs() < 1e-9);
        assert!(
            (edge_angle(hw, hh, r, 0.25) - FRAC_PI_2).abs() < 1e-9,
            "the right's middle"
        );
        assert!(
            (edge_angle(hw, hh, r, 0.5) - PI).abs() < 1e-9,
            "the bottom's middle"
        );
    }

    /// A deck has an edge for every pane but the one in front, two at the most; a tab of one
    /// pane has none.
    #[test]
    fn a_deck_shows_an_edge_for_each_other_pane_up_to_two() {
        assert_eq!(deck_edges(0), 0);
        assert_eq!(deck_edges(1), 0);
        assert_eq!(deck_edges(2), 1);
        assert_eq!(deck_edges(3), 2);
        assert_eq!(deck_edges(9), DECK_EDGES);
        assert_eq!(lead_width(ICON_SIDE, 0), ICON_SIDE);
        assert_eq!(lead_width(ICON_SIDE, 2), ICON_SIDE + 2.0 * DECK_STEP);
        assert_eq!(lead_width(TILE_WIDTH, 1), TILE_WIDTH + DECK_STEP);
        assert_eq!(
            lead_width(ICON_SIDE, 7),
            lead_width(ICON_SIDE, DECK_EDGES),
            "no more than the deck shows"
        );
    }

    /// A deck's cards fall back smaller, each peeking out the same step beyond the one in front of
    /// it, so the deck is as wide as its lead; the card at the back stands straight, the ones over
    /// it lean further left a step at a time, and a lone card does not lean.
    #[test]
    fn a_decks_cards_fall_back_smaller_and_lean_from_the_back() {
        let right = |card: DeckCard| card.dx + TILE_WIDTH * card.scale / 2.0;
        for edges in 0..=DECK_EDGES {
            let back = deck_card(TILE_WIDTH, edges, edges);
            assert_eq!(back.turn, 0.0, "the back card stands straight ({edges})");
            assert!(
                (right(back) + TILE_WIDTH / 2.0 - lead_width(TILE_WIDTH, edges)).abs() < 1e-9,
                "the deck is as wide as its lead ({edges})"
            );
            for step in 1..=edges {
                let (card, over) = (
                    deck_card(TILE_WIDTH, step, edges),
                    deck_card(TILE_WIDTH, step - 1, edges),
                );
                assert!(card.scale < over.scale);
                assert!((right(card) - right(over) - DECK_STEP).abs() < 1e-9);
                assert!((over.turn - card.turn - DECK_TURN).abs() < 1e-9);
            }
        }
        assert_eq!(
            deck_card(TILE_WIDTH, 0, 0),
            DeckCard {
                dx: 0.0,
                scale: 1.0,
                turn: 0.0
            },
            "a tab of one pane"
        );
        assert_eq!(
            deck_card(TILE_WIDTH, 0, 7),
            deck_card(TILE_WIDTH, 0, DECK_EDGES)
        );
    }

    /// The icon and a short title are centred together; a long title gives way to the icon and
    /// is cut, never the icon, and a deck takes its steps from the title; without an icon the
    /// title has the whole width.
    #[test]
    fn the_title_gives_way_to_the_icon_and_its_deck() {
        let step = ICON_SIDE + ICON_GAP;
        let (lead, text, width) = title_row(132.0, 40.0, Some(ICON_SIDE));
        assert_eq!(lead, Some(((132.0 - step - 40.0) / 2.0_f64).round()));
        assert_eq!(text, lead.unwrap() + step);
        assert_eq!(width, 40.0);
        let (lead, text, width) = title_row(132.0, 300.0, Some(ICON_SIDE));
        assert_eq!(lead, Some(0.0));
        assert_eq!(text, step);
        assert_eq!(width, 132.0 - step, "the title is cut, not the icon");
        let deck = lead_width(ICON_SIDE, 2);
        let (lead, text, width) = title_row(132.0, 300.0, Some(deck));
        assert_eq!(lead, Some(0.0));
        assert_eq!(text, deck + ICON_GAP);
        assert_eq!(
            width,
            132.0 - deck - ICON_GAP,
            "the deck's edges take from the title"
        );
        let (lead, _, width) = title_row(10.0, 40.0, Some(ICON_SIDE));
        assert_eq!(lead, Some(0.0));
        assert_eq!(width, 0.0, "a chip too narrow keeps the icon alone");
        assert_eq!(title_row(132.0, 40.0, None), (None, 0.0, 132.0));
    }

    /// At the narrowest a chip gets, the title keeps room to be read beside the widest deck.
    #[test]
    fn the_narrowest_chip_still_reads_beside_the_widest_deck() {
        let inner = MIN_WIDTH - 2.0 * CHIP_PAD;
        let (_, _, width) = title_row(inner, 200.0, Some(lead_width(ICON_SIDE, DECK_EDGES)));
        assert!(width >= 36.0, "{width} pt for the title");
    }

    /// One even pace however long the command has run; the phase is the command's age within the
    /// turn; still under Reduce Motion.
    #[test]
    fn the_ring_keeps_one_pace() {
        let secs = Duration::from_secs;
        let turn = |elapsed| ring_turn(elapsed, false, TabRunning::Tail).expect("a turning ring");
        assert_eq!(turn(Duration::ZERO).period, secs(4));
        assert_eq!(
            turn(secs(86_400)).period,
            secs(4),
            "a day on, the same pace"
        );
        assert_eq!(turn(Duration::ZERO).phase, 0.0);
        assert_eq!(turn(secs(1)).phase, 0.25, "a quarter in");
        assert_eq!(turn(secs(4)).phase, 0.0, "a whole turn");
        let almost = turn(Duration::from_millis(3_999)).phase;
        assert!((0.0..1.0).contains(&almost), "{almost}");
        assert_eq!(
            ring_turn(secs(5), true, TabRunning::Tail),
            None,
            "Reduce Motion: still"
        );
        let breath = ring_turn(secs(1), false, TabRunning::Breathe).expect("a breathing line");
        assert_eq!(breath.period, Duration::from_millis(2500));
        assert_eq!(breath.phase, 0.4);
    }

    /// The line only ever goes forward: every step of a turn is ahead of the last, and the turn ends
    /// a whole turn from where it began, so that the next one starts where it stands.
    #[test]
    fn a_turn_only_goes_forward() {
        let turn = edge_turn(13.0, 11.0, 7.0, 64);
        assert_eq!(turn.len(), 65);
        assert_eq!(turn[0], 0.0);
        assert_eq!(turn[64], std::f64::consts::TAU);
        for pair in turn.windows(2) {
            assert!(pair[1] > pair[0], "{pair:?}");
        }
    }

    /// The tail: a soft head, all of it just behind, thinning out to nothing; the ring under it
    /// never goes out.
    #[test]
    fn the_tail_fades_back_from_its_head() {
        let tail = |behind| tail_strength(behind, false);
        assert_eq!(tail(0.0), 0.0, "the very tip");
        assert_eq!(tail(4.0), 0.5);
        assert_eq!(tail(8.0), 1.0, "the bright part");
        assert!(tail(100.0) > tail(150.0), "thinning out");
        assert_eq!(tail(200.0), 0.0, "its end");
        assert_eq!(tail(300.0), 0.0, "ahead of the head");
        assert_eq!(tail_strength(300.0, true), 0.16, "the line under it");
        assert_eq!(tail_strength(8.0, true), 1.0);
    }

    /// A corner's curve: on the superellipse, meeting the sides where a circle's would, and squarer
    /// than a circle between.
    #[test]
    fn a_corner_runs_on_its_curve() {
        use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        let n = 2.0_f64.powf(CORNER_SHAPE);
        for step in 0..=16 {
            let (x, y) = corner_point(f64::from(step) * PI / 8.0);
            let sum = x.abs().powf(n) + y.abs().powf(n);
            assert!((sum - 1.0).abs() < 1e-9, "{step}: {sum}");
        }
        let (x, y) = corner_point(0.0);
        assert!((x - 1.0).abs() < 1e-9 && y.abs() < 1e-9);
        let (x, y) = corner_point(FRAC_PI_2);
        assert!(x.abs() < 1e-6 && (y - 1.0).abs() < 1e-9);
        let (x, y) = corner_point(-FRAC_PI_4);
        assert!(
            x > FRAC_PI_4.cos() && y < -FRAC_PI_4.cos(),
            "squarer than a circle"
        );
    }

    fn clock(visible: bool, card: Option<u64>) -> Clock {
        Clock {
            visible,
            card: card.map(Duration::from_millis),
            map: false,
        }
    }

    /// The bar's clock: set only while something on a visible bar changes with time — the open
    /// card's seconds at the counter's tick. A ring turns by itself and asks for nothing.
    #[test]
    fn the_clock_wakes_for_a_cards_seconds() {
        let ms = Duration::from_millis;
        let hour = 3_600_000;
        assert_eq!(clock(true, None).delay(), None, "no card");
        assert_eq!(
            clock(false, Some(2_400)).delay(),
            None,
            "an occluded window"
        );
        assert_eq!(
            clock(true, Some(2_400)).delay(),
            Some(ms(600)),
            "the open card's seconds"
        );
        assert_eq!(clock(true, Some(4_900)).delay(), Some(ms(100)));
        assert_eq!(
            clock(true, Some(hour + 20_000)).delay(),
            Some(Duration::from_secs(40)),
            "an hour on, the card's counter moves once a minute"
        );
    }

    /// The open card's map asks for its pictures twice a second, and only for as long as it is
    /// open on a window that is seen — whatever the rings and the counter want.
    #[test]
    fn the_clock_wakes_a_mapped_card_for_its_pictures() {
        let ms = Duration::from_millis;
        let mapped = |visible, card| Clock {
            map: true,
            ..clock(visible, card)
        };
        assert_eq!(
            mapped(true, None).delay(),
            Some(MAP_REFRESH),
            "a card with a map and nothing else running"
        );
        assert_eq!(
            mapped(false, None).delay(),
            None,
            "a window nobody sees takes none"
        );
        assert_eq!(
            clock(true, None).delay(),
            None,
            "no card, no map: the bar is idle again"
        );
        assert_eq!(
            mapped(true, Some(4_900)).delay(),
            Some(ms(100)),
            "the counter's tick, when it is nearer"
        );
        assert_eq!(MAP_REFRESH, ms(500), "twice a second");
    }

    /// A full-screen program runs as long as it is open: no ring, and so no clock for it — but the
    /// tab's other signals are read as before.
    #[test]
    fn a_full_screen_program_turns_no_ring() {
        let ten = Some(Duration::from_secs(10));
        assert_eq!(
            ring_running(ten, None, false),
            ten,
            "a command on the main screen"
        );
        assert_eq!(
            ring_running(ten, None, true),
            None,
            "vim, htop, an agent's interface"
        );
        assert_eq!(
            ring_running(None, None, true),
            None,
            "a shell at its prompt"
        );
        let signals = |full_screen| Signals {
            running: ring_running(ten, None, full_screen).is_some(),
            failed: true,
            ..Signals::default()
        };
        assert_eq!(indicator(signals(false)), Some(Indicator::Running));
        assert_eq!(
            indicator(signals(true)),
            Some(Indicator::Failed),
            "an earlier failure shows through"
        );
    }

    /// A program that reports its status owns the ring: it turns while the program works, stands
    /// still while it waits, and the full-screen rule does not apply to what the program says.
    #[test]
    fn a_reporting_program_owns_the_ring() {
        let ten = Some(Duration::from_secs(10));
        let five = Some(Duration::from_secs(5));
        let program = |working, blocked| {
            Some(ProgramActivity {
                working,
                blocked,
                progress: None,
            })
        };
        assert_eq!(
            ring_running(ten, program(five, false), false),
            five,
            "the program's clock, not the command's"
        );
        assert_eq!(
            ring_running(ten, program(None, false), false),
            None,
            "an agent waiting for its user: the command is open, nothing turns"
        );
        assert_eq!(
            ring_running(ten, program(None, true), true),
            None,
            "blocked is a question, not work"
        );
        assert_eq!(
            ring_running(None, program(five, false), true),
            five,
            "a full-screen program that says it works turns the ring"
        );
    }

    /// VoiceOver hears what the chip shows: the indicator — an upload with its percentage — and
    /// a marked host; an unmarked host says nothing.
    #[test]
    fn a_chip_says_its_indicator_and_its_host() {
        assert_eq!(spoken("make", None, None, HostMark::None), "make");
        assert_eq!(
            spoken("make", Some(Indicator::Running), None, HostMark::None),
            "make, running"
        );
        assert_eq!(
            spoken(
                "scp",
                Some(Indicator::Uploading),
                Some(42),
                HostMark::Production
            ),
            "scp, uploading 42%, Production host"
        );
        assert_eq!(
            spoken("x", Some(Indicator::Failed), None, HostMark::Rgb(0x123456)),
            "x, failed, Marked host"
        );
        assert_eq!(
            spoken(
                "lspen photos",
                Some(Indicator::Running),
                Some(42),
                HostMark::None
            ),
            "lspen photos, running 42%"
        );
        assert_eq!(host_name(HostMark::None), None);
    }

    /// A percentage is said beside what it is of: a transfer's beside the arrow, a program's
    /// beside its ring, and a tab that asks, failed or finished says none.
    #[test]
    fn a_percentage_stands_beside_what_it_is_of() {
        let of = |indicator| percent_of(indicator, Some(7), Some(42));
        assert_eq!(of(Some(Indicator::Uploading)), Some(7));
        assert_eq!(of(Some(Indicator::Running)), Some(42));
        for quiet in [Indicator::Question, Indicator::Failed, Indicator::Finished] {
            assert_eq!(of(Some(quiet)), None, "{quiet:?}");
        }
        assert_eq!(of(None), None);
        assert_eq!(
            percent_of(Some(Indicator::Running), Some(7), None),
            None,
            "a command that runs beside a transfer has no number of its own"
        );
    }

    /// The card's lines in the design's order and roles; a part nobody knows is left out.
    #[test]
    fn a_place_is_the_host_and_directory_remotely_and_the_directory_with_home_as_tilde_here() {
        use std::path::Path;
        let home = Path::new("/Users/me");
        assert_eq!(
            place(
                Some(("prod", "/var/www")),
                Some(Path::new("/x")),
                Some(home)
            ),
            Some("prod:/var/www".to_owned())
        );
        assert_eq!(
            place(Some(("prod", "")), None, None),
            Some("prod".to_owned())
        );
        assert_eq!(
            place(None, Some(Path::new("/Users/me/src")), Some(home)),
            Some("~/src".to_owned())
        );
        assert_eq!(place(None, None, Some(home)), None);
    }

    #[test]
    fn the_card_tells_the_tabs_story_in_lines() {
        let card = Card {
            title: "api".into(),
            directory: Some("/Users/me/src/api".into()),
            home: Some("/Users/me".into()),
            command: Some(CardCommand::Running {
                command: "$ make test".into(),
                elapsed: Duration::from_secs(65),
            }),
            upload: Some(("logs.tgz".into(), 42, false)),
            mark: HostMark::Staging,
            ..Card::default()
        };
        assert_eq!(
            card_lines(&card),
            [
                ("api".to_owned(), Tone::Title),
                ("~/src/api".to_owned(), Tone::Dim),
                ("Running · $ make test · 1m 05s".to_owned(), Tone::Accent),
                ("↑ Uploading logs.tgz · 42%".to_owned(), Tone::Accent),
                ("Staging host".to_owned(), Tone::Mark),
            ]
        );
        let remote = Card {
            title: "prod".into(),
            remote: Some(("prod".into(), "/var/www".into())),
            directory: Some("/Users/me".into()),
            command: Some(CardCommand::Failed {
                command: "r$ false".into(),
                exit: 1,
            }),
            ..Card::default()
        };
        assert_eq!(
            card_lines(&remote),
            [
                ("prod".to_owned(), Tone::Title),
                ("prod:/var/www".to_owned(), Tone::Dim),
                ("Exit 1 · r$ false".to_owned(), Tone::Error),
            ]
        );
        let quiet = Card {
            title: "vim".into(),
            remote: Some(("prod".into(), String::new())),
            command: Some(CardCommand::Running {
                command: String::new(),
                elapsed: Duration::from_millis(400),
            }),
            upload: Some(("a.txt".into(), 7, true)),
            ..Card::default()
        };
        assert_eq!(
            card_lines(&quiet),
            [
                ("vim".to_owned(), Tone::Title),
                ("prod".to_owned(), Tone::Dim),
                ("Running".to_owned(), Tone::Accent),
                ("↓ Downloading a.txt · 7%".to_owned(), Tone::Accent),
            ],
            "no row, no time below the counter's floor, no remote directory"
        );
        let done = Card {
            title: "t".into(),
            command: Some(CardCommand::Finished {
                command: "$ ls".into(),
                duration: Some("0.2s".into()),
            }),
            ..Card::default()
        };
        assert_eq!(
            card_lines(&done)[1],
            ("Finished · $ ls · 0.2s".to_owned(), Tone::Success)
        );
    }

    fn pane_on_the_map(id: u64, place: Rect, indicator: Option<Indicator>) -> CardPane {
        CardPane {
            minimized: false,
            floating: false,
            id,
            place,
            kind: Kind::Shell,
            face: None,
            name: format!("pane {id}"),
            indicator,
            exit: None,
            percent: None,
            focused: id == 1,
            host: None,
            directory: None,
            account: None,
        }
    }

    /// A split tab's card keeps its name, its folder and its host's kind; what each pane does is
    /// on the map, so the command and the transfer lines are gone — and no "N panes" line.
    #[test]
    fn a_split_tabs_card_has_no_command_no_transfer_and_no_pane_count() {
        let card = Card {
            title: "api".into(),
            directory: Some("/Users/me/src/api".into()),
            home: Some("/Users/me".into()),
            command: Some(CardCommand::Running {
                command: "$ make test".into(),
                elapsed: Duration::from_secs(65),
            }),
            upload: Some(("logs.tgz".into(), 42, false)),
            mark: HostMark::Production,
            panes: vec![
                pane_on_the_map(1, Rect::new(0.0, 0.0, 0.5, 1.0), None),
                pane_on_the_map(2, Rect::new(0.5, 0.0, 0.5, 1.0), None),
            ],
            aspect: 0.6,
            ..Card::default()
        };
        assert_eq!(
            card_lines(&card),
            [
                ("api".to_owned(), Tone::Title),
                ("~/src/api".to_owned(), Tone::Dim),
                ("Production host".to_owned(), Tone::Mark),
            ]
        );
        assert!(card.pictured());
        // A pane a program asked for says so, picture or not.
        let asked = Card {
            opened_by: Some("Claude (t4)".to_owned()),
            ..card.clone()
        };
        assert_eq!(
            card_lines(&asked).last(),
            Some(&("Opened by Claude (t4)".to_owned(), Tone::Dim))
        );
        assert_eq!(card_lines(&asked).len(), card_lines(&card).len() + 1);
        // A tab of one pane is a map of one tile: the same lines as a split tab's.
        let one = Card {
            panes: vec![pane_on_the_map(1, Rect::new(0.0, 0.0, 1.0, 1.0), None)],
            ..card.clone()
        };
        assert!(one.pictured());
        assert_eq!(card_lines(&one), card_lines(&card));
        // With no picture the lines tell it all: the command, the transfer and the rest.
        let none = Card {
            panes: Vec::new(),
            ..one
        };
        assert!(!none.pictured());
        assert_eq!(card_lines(&none).len(), 5);
    }

    /// A card with a picture is the map's width, and as tall as its lines, the gap, the picture
    /// (the tab area's shape within the map's limits) and the margin; a card without is as it was.
    /// A tab of one pane and a split tab are the same in this.
    #[test]
    fn a_card_with_a_picture_is_as_wide_and_as_tall_as_the_picture_makes_it() {
        assert_eq!(card_width(false), 272.0);
        assert_eq!(card_width(true), 300.0, "the map and its margins");
        assert_eq!(card_width(true), MAP_WIDTH + 2.0 * CARD_PAD_X);
        // Lines ending 50 pt down: the picture starts the line gap and 7 pt below.
        assert_eq!(map_top(50.0), 60.0);
        assert_eq!(card_height(50.0, None), 60.0, "the margin under the lines");
        assert_eq!(
            card_height(50.0, Some(0.5)),
            60.0 + 138.0 + 10.0,
            "the picture 276 × 0.5 tall, and the margin under it"
        );
        assert_eq!(
            card_height(50.0, Some(0.2)),
            60.0 + MAP_MIN_HEIGHT + 10.0,
            "a wide window's picture is not a sliver"
        );
        assert_eq!(
            card_height(50.0, Some(3.0)),
            60.0 + MAP_MAX_HEIGHT + 10.0,
            "a tall one's does not push the card off the screen"
        );
        // The picture of a tab of one pane is the map's whole width and the area's height.
        let tile = map_tile(Rect::new(0.0, 0.0, 1.0, 1.0), map_height(0.5));
        assert_eq!(tile, Rect::new(0.0, 0.0, MAP_WIDTH, 138.0));
    }

    /// The tab says what its panes say, and nothing they do not: the union's indicator is the
    /// most urgent of the panes' own, whichever panes they are.
    #[test]
    fn a_tabs_signals_are_its_panes_signals_together() {
        let on = |question, running, failed, finished, uploading| Signals {
            question,
            running,
            failed,
            finished,
            uploading,
        };
        let rank = |indicator: Option<Indicator>| match indicator {
            Some(Indicator::Question) => 5,
            Some(Indicator::Running) => 4,
            Some(Indicator::Failed) => 3,
            Some(Indicator::Finished) => 2,
            Some(Indicator::Uploading) => 1,
            None => 0,
        };
        let every: Vec<Signals> = (0..32)
            .map(|bits: u32| {
                on(
                    bits & 1 != 0,
                    bits & 2 != 0,
                    bits & 4 != 0,
                    bits & 8 != 0,
                    bits & 16 != 0,
                )
            })
            .collect();
        for a in &every {
            for b in &every {
                let together = indicator(Signals::union([*a, *b]));
                let most = rank(indicator(*a)).max(rank(indicator(*b)));
                assert_eq!(rank(together), most, "{a:?} with {b:?}");
            }
        }
        assert_eq!(Signals::union([]), Signals::default(), "no pane, no signal");
        assert_eq!(
            indicator(Signals::union([
                Signals {
                    finished: true,
                    ..Signals::default()
                },
                Signals {
                    running: true,
                    ..Signals::default()
                },
            ])),
            Some(Indicator::Running),
            "a command running in one pane outranks a tick in another"
        );
    }

    /// What a pane's word says and in which role it is drawn: the roles of the chip's own
    /// indicators.
    #[test]
    fn a_pane_on_the_map_says_what_it_is_doing() {
        let state = |indicator, exit| {
            CardPane {
                minimized: false,
                floating: false,
                indicator,
                exit,
                ..pane_on_the_map(1, Rect::new(0.0, 0.0, 1.0, 1.0), None)
            }
            .state()
        };
        assert_eq!(state(None, None), None, "a quiet pane says nothing");
        assert_eq!(
            state(Some(Indicator::Running), None),
            Some(("Running".to_owned(), Tone::Accent))
        );
        assert_eq!(
            state(Some(Indicator::Question), None),
            Some(("Asking".to_owned(), Tone::Warning))
        );
        assert_eq!(
            state(Some(Indicator::Finished), None),
            Some(("Finished".to_owned(), Tone::Success))
        );
        assert_eq!(
            state(Some(Indicator::Failed), Some(2)),
            Some(("Exit 2".to_owned(), Tone::Error))
        );
        assert_eq!(
            state(Some(Indicator::Failed), None),
            Some(("Failed".to_owned(), Tone::Error)),
            "no code known, no made-up one"
        );
        assert_eq!(
            state(Some(Indicator::Uploading), None),
            Some(("Uploading".to_owned(), Tone::Accent))
        );
        let far = CardPane {
            percent: Some(42),
            ..pane_on_the_map(1, Rect::new(0.0, 0.0, 1.0, 1.0), Some(Indicator::Running))
        };
        assert_eq!(
            far.state(),
            Some(("Running · 42%".to_owned(), Tone::Accent))
        );
    }

    /// The map takes the area's shape within its limits, and its panes are a gap apart with no
    /// gap at the map's own edge.
    #[test]
    fn the_map_takes_the_areas_shape_and_its_panes_stand_a_gap_apart() {
        assert_eq!(map_height(0.2), MAP_MIN_HEIGHT, "a wide window");
        assert_eq!(map_height(2.0), MAP_MAX_HEIGHT, "a tall one");
        assert_eq!(map_height(0.5), 138.0, "276 × 0.5");
        assert_eq!(map_height(f64::NAN), MAP_MIN_HEIGHT);
        assert_eq!(map_height(f64::INFINITY), MAP_MIN_HEIGHT);

        let height = 140.0;
        let whole = map_tile(Rect::new(0.0, 0.0, 1.0, 1.0), height);
        assert_eq!(whole, Rect::new(0.0, 0.0, MAP_WIDTH, height));

        let left = map_tile(Rect::new(0.0, 0.0, 0.5, 1.0), height);
        let right = map_tile(Rect::new(0.5, 0.0, 0.5, 0.5), height);
        let below = map_tile(Rect::new(0.5, 0.5, 0.5, 0.5), height);
        assert_eq!(left.x, 0.0, "at the map's edge");
        assert_eq!(left.y, 0.0);
        assert_eq!(right.x - (left.x + left.width), MAP_GAP, "side by side");
        assert_eq!(below.y - (right.y + right.height), MAP_GAP, "stacked");
        assert_eq!(right.x + right.width, MAP_WIDTH, "at the far edge");
        assert_eq!(below.y + below.height, height);
    }

    // --- The side column ---

    fn side(height: f64, count: usize) -> Side {
        Side {
            width: SIDE_WIDTH,
            height,
            top: 40.0,
            count,
            scroll: 0.0,
            warning: false,
            tally: false,
            corner: 20.5,
            lights: true,
        }
    }

    #[test]
    fn the_columns_rows_stand_in_a_list_between_the_title_row_and_its_foot() {
        let column = side(600.0, 3).layout();
        assert_eq!(column.width, 200.0);
        assert_eq!(
            (SIDE_WIDTH, column.row_width()),
            (MAX_WIDTH + 16.0, MAX_WIDTH)
        );
        // No foot without a warning: the list runs to 8 above the window's foot.
        assert_eq!(column.list, Rect::new(0.0, 40.0, 200.0, 552.0));
        assert_eq!(
            column.rows,
            [
                Rect::new(8.0, 46.0, 184.0, 30.0),
                Rect::new(8.0, 78.0, 184.0, 30.0),
                Rect::new(8.0, 110.0, 184.0, 30.0),
            ],
            "30 high, 2 apart, 8 in from the sides, 6 under the title row"
        );
        assert!(!column.overflow && !column.fade_top && !column.fade_bottom);
        assert_eq!(column.warning, None);

        let warned = Side {
            warning: true,
            ..side(600.0, 3)
        }
        .layout();
        assert_eq!(
            warned.warning,
            Some(Rect::new(8.0, 564.0, 28.0, 28.0)),
            "in the window's bottom-left corner"
        );
        assert_eq!(
            warned.list,
            Rect::new(0.0, 40.0, 200.0, 516.0),
            "the list ends 8 above it"
        );
        assert_eq!(warned.rows, column.rows);

        let none = side(600.0, 0).layout();
        assert!(none.rows.is_empty() && !none.overflow);
        assert_eq!((none.scroll, none.max_scroll), (0.0, 0.0));
    }

    #[test]
    fn the_columns_head_holds_its_three_buttons_in_the_title_row() {
        let column = side(600.0, 3).layout();
        // Centred in the 40 pt title row; the sidebar button 12 right of the lights' 72.
        assert_eq!(column.sidebar, Rect::new(84.0, 6.0, 28.0, 28.0));
        assert_eq!(
            column.new_tab,
            Rect::new(164.0, 6.0, 28.0, 28.0),
            "8 from the edge"
        );
        assert_eq!(
            column.activity,
            Rect::new(132.0, 6.0, 28.0, 28.0),
            "4 left of New Tab"
        );
        // At the narrowest the three stand 4 apart, as the head's sum says.
        let narrow = Side {
            width: SIDE_MIN,
            ..side(600.0, 3)
        }
        .layout();
        assert_eq!(narrow.sidebar.x + BUTTON + BUTTON_GAP, narrow.activity.x);
        assert_eq!(narrow.new_tab.x + BUTTON + EDGE, SIDE_MIN);
    }

    #[test]
    fn a_hidden_columns_title_row_centres_the_name_between_its_buttons() {
        let row = Head::row(1000.0, 40.0, 20.5, true);
        assert_eq!(
            row.sidebar,
            Rect::new(84.0, 6.0, 28.0, 28.0),
            "where the column had it"
        );
        // `+` in the window's top-right corner, as the bar's: 8 in, 12.5 round.
        assert_eq!(row.new_tab, Some(Rect::new(964.0, 6.0, 28.0, 28.0)));
        // The name's room is centred on the window, as wide as the nearer button allows.
        assert_eq!(row.title, Span::new(120.0, 760.0));
        assert_eq!(row.title.x + row.title.width / 2.0, 500.0);
        // A window too narrow for any name gives it none.
        assert_eq!(Head::row(200.0, 40.0, 20.5, true).title.width, 0.0);
    }

    /// A window that hides its traffic lights (the hotkey window) does not keep their room empty:
    /// the sidebar button meets the top-left corner as New Tab meets the top-right one, in the
    /// column's head and in the title row of a hidden column, and nothing else of the column moves.
    #[test]
    fn without_traffic_lights_the_sidebar_button_takes_their_place() {
        let lit = side(600.0, 3).layout();
        let unlit = Side {
            lights: false,
            ..side(600.0, 3)
        }
        .layout();
        let inset = Fit::of(side(600.0, 3).corner).inset;
        assert_eq!(
            unlit.sidebar,
            Rect {
                x: inset,
                ..lit.sidebar
            }
        );
        assert_eq!(
            (unlit.rows.clone(), unlit.activity, unlit.new_tab),
            (lit.rows.clone(), lit.activity, lit.new_tab)
        );
        // The hidden column's title row: the button mirrors New Tab across the window.
        let row = Head::row(1000.0, 40.0, 20.5, false);
        let new_tab = row.new_tab.expect("the title row has New Tab");
        assert_eq!(row.sidebar.x, 1000.0 - new_tab.x - BUTTON);
        assert_eq!(row.sidebar.y, new_tab.y);
        // The name stays centred on the window, with the room the button gave back.
        assert_eq!(row.title.x + row.title.width / 2.0, 500.0);
        assert!(row.title.width > Head::row(1000.0, 40.0, 20.5, true).title.width);
        // Full screen: no lights and a square corner. The button keeps EDGE from the screen's
        // left edge, as New Tab does from the right one, in the column's head and the title row.
        assert_eq!(Head::start(false, 0.0), EDGE);
        let full = Head::row(2560.0, 40.0, 0.0, false);
        let new_tab = full.new_tab.expect("the title row has New Tab");
        assert_eq!(full.sidebar.x, EDGE);
        assert_eq!(full.sidebar.x, 2560.0 - new_tab.x - BUTTON);
        let column = Side {
            lights: false,
            corner: 0.0,
            ..side(600.0, 3)
        }
        .layout();
        assert_eq!(column.sidebar.x, EDGE);
    }

    #[test]
    fn a_tall_row_takes_its_own_height_and_pushes_the_rest_down() {
        // Activity: one tab of two agents, one of one.
        let column =
            side(600.0, 0).layout_with(&[Entry::Tall(2.0 * AGENT_ROW), Entry::Tall(AGENT_ROW)]);
        assert_eq!(
            column.rows,
            [
                Rect::new(8.0, 46.0, 184.0, 88.0),
                Rect::new(8.0, 136.0, 184.0, 44.0),
            ],
            "two lines on one face, then the next row a gap down"
        );
        assert_eq!(column.slot_at(150.0), 1);
    }

    #[test]
    fn the_counts_say_what_waits_the_longest_first() {
        let tab = |tab: u64, asking: usize, failed: bool, finished: bool, waited: u64| Waiting {
            tab,
            asking,
            failed,
            finished,
            waited: Duration::from_secs(waited),
        };
        // Two questions in one tab, one in another that waited longer; a failure; nothing in 4.
        let tabs = [
            tab(1, 2, false, false, 30),
            tab(2, 0, true, false, 0),
            tab(3, 1, false, true, 90),
            tab(4, 0, false, false, 0),
        ];
        assert_eq!(
            tally(&tabs),
            [
                Count {
                    wait: Wait::Asking,
                    n: 3,
                    tabs: vec![3, 1]
                },
                Count {
                    wait: Wait::Failed,
                    n: 1,
                    tabs: vec![2]
                },
                Count {
                    wait: Wait::Finished,
                    n: 1,
                    tabs: vec![3]
                },
            ],
            "panes for questions, tabs for the rest"
        );
        assert!(
            tally(&[tab(1, 0, false, false, 0)]).is_empty(),
            "nothing waits"
        );
        // Pressed again and again: round the order, from the tab on screen.
        let order = [3_u64, 1];
        assert_eq!(next_waiting(&order, None), Some(3));
        assert_eq!(next_waiting(&order, Some(3)), Some(1));
        assert_eq!(next_waiting(&order, Some(1)), Some(3));
        assert_eq!(
            next_waiting(&order, Some(7)),
            Some(3),
            "from elsewhere, the first"
        );
        assert_eq!(
            next_waiting(&[3_u64], Some(3)),
            None,
            "only the tab on screen"
        );
    }

    #[test]
    fn the_counts_follow_the_last_row_or_stand_at_the_foot() {
        // Three rows in a tall window: two gaps under the last row's end (6 + 94 + 6 = 106).
        let short = Side {
            tally: true,
            ..side(600.0, 3)
        }
        .layout();
        let tally = short.counts.expect("counts");
        assert_eq!(tally.rect, Rect::new(8.0, 40.0 + 106.0 + 4.0, 184.0, 30.0));
        assert_eq!(tally.corner, None);
        assert_eq!(
            short.list,
            side(600.0, 3).layout().list,
            "the list keeps its room"
        );
        // Thirty rows: at the foot, the list ends a row and two gaps above it.
        let long = Side {
            tally: true,
            ..side(600.0, 30)
        }
        .layout();
        let tally = long.counts.expect("counts");
        assert_eq!(
            tally.rect.y + tally.rect.height,
            600.0 - 8.0,
            "8 from the foot"
        );
        assert_eq!(long.list.y + long.list.height + 2.0 * GAP, tally.rect.y);
        assert_eq!(tally.corner, Some(12.5), "the window corner's centre");
        // With the warning in the corner the counts keep the buttons' radius.
        let warned = Side {
            tally: true,
            warning: true,
            ..side(600.0, 30)
        }
        .layout();
        assert_eq!(warned.counts.map(|tally| tally.corner), Some(None));
        assert_eq!(side(600.0, 3).layout().counts, None);
    }

    #[test]
    fn a_place_the_line_above_says_is_not_said_again() {
        let place = |text: &str| Some(text.to_owned());
        assert_eq!(
            said_places(vec![
                place("bateri · main"),
                place("bateri · main"),
                place("kablo")
            ]),
            [place("bateri · main"), None, place("kablo")]
        );
        // Three in a row say it once; a line without a place does not break the run's memory.
        assert_eq!(
            said_places(vec![place("a"), None, place("a"), place("b"), place("b")]),
            [place("a"), None, None, place("b"), None]
        );
    }

    #[test]
    fn a_row_with_details_grows_by_its_lines() {
        // An agent's line alone, with its place, with a question of one and of two lines.
        assert_eq!(detail_height(AGENT_ROW, false, 0), 44.0);
        assert_eq!(detail_height(AGENT_ROW, true, 0), 60.0);
        assert_eq!(detail_height(AGENT_ROW, true, 1), 75.0);
        assert_eq!(detail_height(AGENT_ROW, true, 2), 90.0);
        assert_eq!(detail_height(AGENT_ROW, false, 5), 74.0, "cut at two lines");
        // A plain row of the list, the same way.
        assert_eq!(detail_height(TAB_HEIGHT, true, 1), 61.0);
        // A question takes one line where it fits, two where it does not, none when absent.
        assert_eq!(ask_lines(None, 100.0), 0);
        assert_eq!(ask_lines(Some(80.0), 100.0), 1);
        assert_eq!(ask_lines(Some(180.0), 100.0), 2);
    }

    #[test]
    fn the_keys_count_agents_in_activity() {
        // Three listed tabs with 2, 1 and 3 agents: six places.
        let counts = [2, 1, 3];
        assert_eq!(agent_at(1, &counts), Some((0, 0)));
        assert_eq!(agent_at(2, &counts), Some((0, 1)), "the tab's second agent");
        assert_eq!(agent_at(3, &counts), Some((1, 0)));
        assert_eq!(agent_at(6, &counts), Some((2, 2)));
        assert_eq!(agent_at(7, &counts), None);
        assert_eq!(agent_at(9, &counts), Some((2, 2)), "⌘9 is the last");
        for tag in 1..=6 {
            let (tab, agent) = agent_at(tag, &counts).expect("a place");
            assert_eq!(agent_digit(tab, agent, &counts), Some(tag));
        }
        assert_eq!(agent_digit(1, 1, &counts), None, "no such agent");
    }

    #[test]
    fn a_single_tab_is_a_row_like_the_rest() {
        let column = side(600.0, 1).layout();
        assert_eq!(column.rows, [Rect::new(8.0, 46.0, 184.0, 30.0)]);
        assert_eq!(column.slot_at(300.0), 0);
    }

    #[test]
    fn a_list_of_rows_only_is_laid_the_same_with_or_without_entries() {
        for count in [0, 1, 3, 40] {
            let plain = side(600.0, count);
            let entries = vec![Entry::Tab; count];
            assert_eq!(plain.layout_with(&entries), plain.layout(), "{count} rows");
        }
        assert!(side(600.0, 3).layout().headers.is_empty());
    }

    /// Two tabs, a group of two, a group of one: headers at 116 and 212, rows at 46, 76, 142,
    /// 172 and 238 in a column whose list starts at 40.
    fn headed() -> Column {
        side(600.0, 0).layout_with(&[
            Entry::Tab,
            Entry::Tab,
            Entry::Header,
            Entry::Tab,
            Entry::Tab,
            Entry::Header,
            Entry::Tab,
        ])
    }

    #[test]
    fn a_header_pushes_the_rows_below_it_down() {
        let column = headed();
        assert_eq!(
            column.headers,
            [
                Header {
                    rect: Rect::new(8.0, 120.0, 184.0, 24.0),
                    first_row: 2
                },
                Header {
                    rect: Rect::new(8.0, 220.0, 184.0, 24.0),
                    first_row: 4
                },
            ],
            "24 high, 8 in from the sides, a gap and the groups' gap under the last row above"
        );
        let tops: Vec<f64> = column.rows.iter().map(|row| row.y).collect();
        assert_eq!(
            tops,
            [46.0, 78.0, 146.0, 178.0, 246.0],
            "rows are the tabs' only; a header and a gap come between groups"
        );
        assert_eq!(
            column.headers[0].rect.y - (column.rows[1].y + TAB_HEIGHT),
            GAP + GROUP_GAP
        );
        assert_eq!(
            column.rows[2].y - (column.headers[0].rect.y + HEADER_HEIGHT),
            GAP
        );
        assert!(!column.overflow);
    }

    #[test]
    fn a_header_that_opens_the_list_keeps_no_gap_above() {
        let column = side(600.0, 0).layout_with(&[Entry::Header, Entry::Tab]);
        assert_eq!(column.headers[0].rect.y, 40.0 + LIST_PAD);
        assert_eq!(column.headers[0].first_row, 0);
        assert_eq!(column.rows[0].y, 40.0 + LIST_PAD + HEADER_HEIGHT + GAP);
    }

    #[test]
    fn a_point_over_a_header_is_over_the_first_row_below_it() {
        let column = headed();
        // Rows: 46..76, 78..108, 146..176, 178..208, 246..276.
        assert_eq!(column.slot_at(60.0), 0);
        assert_eq!(column.slot_at(77.9), 0, "the gap after a row is the row's");
        assert_eq!(column.slot_at(78.0), 1);
        assert_eq!(column.slot_at(109.0), 1);
        assert_eq!(
            column.slot_at(114.0),
            2,
            "the gap above a header is the next group's"
        );
        assert_eq!(column.slot_at(120.0), 2, "the header's top");
        assert_eq!(column.slot_at(143.9), 2, "the header's foot");
        assert_eq!(column.slot_at(156.0), 2);
        assert_eq!(column.slot_at(178.0), 3);
        assert_eq!(column.slot_at(230.0), 4, "the second header");
        assert_eq!(
            column.slot_at(500.0),
            4,
            "below the list's last row: the last"
        );
        assert_eq!(column.slot_at(10.0), 0, "above the list: the first");
    }

    #[test]
    fn the_line_between_two_groups_is_above_the_header() {
        let column = headed();
        assert_eq!(
            column.between(0),
            44.0,
            "above the first row, as without groups"
        );
        assert_eq!(column.between(1), 76.0);
        assert_eq!(
            column.between(2),
            column.headers[0].rect.y - GAP,
            "a gap before the group's first row: above its header"
        );
        assert_eq!(column.between(3), 176.0);
        assert_eq!(column.between(4), column.headers[1].rect.y - GAP);
        assert_eq!(
            column.between(5),
            column.rows[4].y + TAB_HEIGHT,
            "the end: below the last row"
        );
        assert_eq!(
            column.between(6),
            column.between(5) + TAB_HEIGHT + GAP,
            "past the end the places go on at the rows' pace"
        );
    }

    #[test]
    fn headers_of_groups_that_show_no_row_belong_to_the_next_row() {
        // A tab, a closed group, a closed group, then a group with a row.
        let column =
            side(600.0, 0).layout_with(&[Entry::Tab, Entry::Header, Entry::Header, Entry::Tab]);
        assert_eq!(
            column
                .headers
                .iter()
                .map(|header| header.first_row)
                .collect::<Vec<_>>(),
            [1, 1]
        );
        assert_eq!(column.rows.len(), 2);
        assert_eq!(column.slot_at(column.headers[1].rect.y + 4.0), 1);
        assert_eq!(
            column.between(1),
            column.headers[0].rect.y - GAP,
            "the line stands over the first header of the block"
        );
        // A list that ends in headers: the end is below the last of them.
        let closed = side(600.0, 0).layout_with(&[Entry::Tab, Entry::Header]);
        assert_eq!(closed.between(1), closed.headers[0].rect.y + HEADER_HEIGHT);
        assert_eq!(closed.headers[0].first_row, 1);
    }

    #[test]
    fn a_headed_list_scrolls_by_what_it_holds() {
        let tall = Side {
            height: 164.0,
            ..side(564.0, 0)
        };
        let entries = [
            Entry::Tab,
            Entry::Tab,
            Entry::Header,
            Entry::Tab,
            Entry::Tab,
            Entry::Header,
            Entry::Tab,
        ];
        let column = tall.layout_with(&entries);
        // 242 high from the list's top, a list of 116.
        assert!(column.overflow);
        assert_eq!(column.max_scroll, 126.0);
        assert_eq!(column.revealing(0), 0.0);
        assert_eq!(column.revealing(4), 126.0, "the last row brings the end");
        let down = Side {
            scroll: 100.0,
            ..tall
        }
        .layout_with(&entries);
        assert_eq!(down.rows[0].y, 46.0 - 100.0);
        assert_eq!(down.headers[0].rect.y, 120.0 - 100.0);
        assert_eq!(down.between(2), column.between(2) - 100.0);
        assert_eq!(
            down.revealing(0),
            0.0,
            "a row scrolled out above comes back"
        );
        assert!(down.fade_top && down.fade_bottom);
    }

    #[test]
    fn a_group_shows_only_what_asks_for_the_user() {
        let on = |signals: Signals| group_indicator(signals);
        assert_eq!(on(Signals::default()), None);
        assert_eq!(
            on(Signals {
                running: true,
                uploading: true,
                ..Signals::default()
            }),
            None,
            "a command that runs and a transfer say nothing to act on"
        );
        assert_eq!(
            on(Signals {
                finished: true,
                running: true,
                ..Signals::default()
            }),
            Some(Indicator::Finished)
        );
        assert_eq!(
            on(Signals {
                finished: true,
                failed: true,
                running: true,
                ..Signals::default()
            }),
            Some(Indicator::Failed)
        );
        assert_eq!(
            on(Signals {
                question: true,
                failed: true,
                finished: true,
                running: true,
                uploading: true
            }),
            Some(Indicator::Question)
        );
        // The tab's own rule is untouched: a running command outranks a failure there.
        assert_eq!(
            indicator(Signals {
                running: true,
                failed: true,
                ..Signals::default()
            }),
            Some(Indicator::Running)
        );
    }

    #[test]
    fn the_warning_keeps_the_window_corners_centre() {
        // macOS 26's 20.5 pt corner: 12.5 + 8.
        let tall = Side {
            warning: true,
            ..side(600.0, 3)
        }
        .layout();
        let warning = tall.warning.expect("a warning shows");
        assert_eq!(
            tall.fit,
            Fit {
                inset: 8.0,
                radius: 12.5
            }
        );
        assert_eq!(tall.fit.inset + tall.fit.radius, 20.5, "concentric");
        assert_eq!(warning.x, 8.0, "from the column's left edge");
        assert_eq!(
            600.0 - (warning.y + warning.height),
            8.0,
            "and from the window's foot"
        );
        // A 10 pt corner and full screen: the tabs' 7 and the edge's 8.
        for corner in [10.0, 0.0] {
            let column = Side {
                corner,
                warning: true,
                ..side(600.0, 3)
            }
            .layout();
            assert_eq!(
                column.fit,
                Fit {
                    inset: EDGE,
                    radius: BUTTON_RADIUS
                },
                "corner {corner}"
            );
            assert_eq!(column.warning.map(|button| button.x), Some(8.0));
        }
    }

    #[test]
    fn the_list_scrolls_within_its_ends_and_fades_where_rows_run_under() {
        // 30 rows in a 316 pt list: 6 + 30 × 32 − 2 + 6 = 970 of content.
        let at = |scroll: f64| {
            Side {
                scroll,
                ..side(364.0, 30)
            }
            .layout()
        };
        let top = at(0.0);
        assert_eq!(top.list.height, 316.0);
        assert!(top.overflow);
        assert_eq!(top.max_scroll, 654.0);
        assert!(!top.fade_top && top.fade_bottom);
        assert!(!at(1.0).fade_top, "a point's remainder lights nothing");
        assert!(at(1.5).fade_top);
        let middle = at(100.0);
        assert!(middle.fade_top && middle.fade_bottom);
        assert_eq!(middle.rows[1].y, 46.0 + 32.0 - 100.0, "rows move with it");
        let end = at(1000.0);
        assert_eq!(end.scroll, 654.0, "clamped to the end");
        assert!(end.fade_top && !end.fade_bottom);
        assert!(at(652.5).fade_bottom && !at(653.5).fade_bottom);
        assert_eq!(at(-5.0).scroll, 0.0);
        assert_eq!(
            end.rows[29].y + end.rows[29].height,
            end.list.y + end.list.height - LIST_PAD,
            "the last row stops 6 above the list's foot"
        );
    }

    #[test]
    fn a_short_window_still_lays_out() {
        let column = side(14.0, 3).layout();
        assert_eq!(column.list.height, 0.0);
        assert!(column.overflow, "nothing fits, so everything scrolls");
        assert_eq!(column.slot_at(10.0), 0);
        assert!((0.0..=column.max_scroll).contains(&column.revealing(2)));
        assert_eq!(column.wheeled(1e9), column.max_scroll);
    }

    #[test]
    fn selecting_a_row_scrolls_it_into_view_with_a_margin() {
        let column = side(364.0, 30).layout();
        assert_eq!(column.revealing(29), 654.0, "the last one: the list's end");
        // Row 10 spans 326..356 of the content; brought to 24 from the foot of 316.
        assert_eq!(column.revealing(10), 356.0 - 316.0 + REVEAL_MARGIN);
        assert_eq!(column.revealing(8), 0.0, "in view already");
        assert_eq!(column.revealing(0), 0.0);
        let scrolled = Side {
            scroll: 300.0,
            ..side(364.0, 30)
        }
        .layout();
        assert_eq!(scrolled.revealing(15), 300.0, "in view");
        assert_eq!(scrolled.revealing(9), 294.0 - REVEAL_MARGIN);
        assert_eq!(scrolled.revealing(20), 676.0 - 316.0 + REVEAL_MARGIN);
        assert_eq!(side(564.0, 3).layout().revealing(2), 0.0, "nothing scrolls");
    }

    #[test]
    fn the_wheel_scrolls_the_column_within_its_ends() {
        let column = Side {
            scroll: 100.0,
            ..side(364.0, 30)
        }
        .layout();
        assert_eq!(column.wheeled(30.0), 130.0);
        assert_eq!(column.wheeled(-500.0), 0.0);
        assert_eq!(column.wheeled(5000.0), 654.0);
        assert_eq!(side(564.0, 3).layout().wheeled(40.0), 0.0);
    }

    /// The reading rules every list gives, by its own places: what is under a point and what a
    /// carried pane or tab is over. Run on the strip (along x) and the column (along y) alike —
    /// they are one function.
    fn reads_its_places(laid: &impl Laid) {
        let run = laid.run();
        let whole: Vec<usize> = (0..run.places.len())
            .filter(|&i| {
                let place = run.places[i];
                place.x >= run.span.x && place.end() <= run.span.end()
            })
            .collect();
        assert!(whole.len() >= 3, "a list to read");
        for &i in &whole {
            let place = run.places[i];
            let at = |share: f64| place.x + share * place.width;
            assert_eq!(run.slot_at(at(0.05)), i, "the place holds its own points");
            assert_eq!(run.slot_at(at(0.95)), i);
            assert_eq!(run.pane_over(at(0.5)), PaneOver::OnTab { index: i });
            assert_eq!(run.pane_over(at(0.1)), PaneOver::Between { gap: i });
            assert_eq!(run.pane_over(at(0.9)), PaneOver::Between { gap: i + 1 });
        }
        // The first before the list, the end past it.
        assert_eq!(run.slot_at(run.span.x - 50.0), 0);
        assert_eq!(run.slot_at(run.span.end() + 50.0), run.places.len() - 1);
        assert_eq!(
            run.pane_over(run.span.x - 50.0),
            PaneOver::Between { gap: 0 }
        );
        assert_eq!(
            run.pane_over(run.span.end() + 50.0),
            PaneOver::Between {
                gap: run.places.len()
            }
        );
    }

    #[test]
    fn the_column_reads_its_places_by_the_strips_rules_along_y() {
        reads_its_places(&bar(1000.0, 5).layout());
        let scrolled_strip = Bar {
            scroll: 300.0,
            ..bar(720.0, 12)
        }
        .layout();
        reads_its_places(&scrolled_strip);
        reads_its_places(&side(600.0, 5).layout());
        let scrolled_column = Side {
            scroll: 300.0,
            ..side(400.0, 30)
        }
        .layout();
        reads_its_places(&scrolled_column);
    }

    #[test]
    fn the_slot_under_a_y_is_the_row_whose_extent_holds_it() {
        let column = side(600.0, 4).layout();
        for y in 0..=600 {
            let y = f64::from(y);
            let started = column.rows.iter().filter(|row| row.y <= y).count();
            let expected = if y >= column.list.y + column.list.height {
                3
            } else {
                started.saturating_sub(1)
            };
            assert_eq!(column.slot_at(y), expected, "y = {y}");
        }
        // The two points between rows belong to the row above, as in the strip.
        assert_eq!(column.slot_at(76.5), 0);
        assert_eq!(column.slot_at(78.0), 1);
    }

    #[test]
    fn a_carried_pane_over_a_row_means_that_tab_and_between_rows_a_new_one() {
        let column = side(600.0, 4).layout();
        // Row 1 spans 78..108: the middle 64% is 83.4..102.6.
        assert_eq!(column.pane_over(93.0), PaneOver::OnTab { index: 1 });
        assert_eq!(column.pane_over(83.3), PaneOver::Between { gap: 1 });
        assert_eq!(column.pane_over(83.5), PaneOver::OnTab { index: 1 });
        assert_eq!(column.pane_over(102.7), PaneOver::Between { gap: 2 });
        assert_eq!(
            column.pane_over(77.0),
            PaneOver::Between { gap: 1 },
            "the gap"
        );
        assert_eq!(column.pane_over(20.0), PaneOver::Between { gap: 0 });
        assert_eq!(
            column.pane_over(45.0),
            PaneOver::Between { gap: 0 },
            "the pad"
        );
        assert_eq!(
            column.pane_over(200.0),
            PaneOver::Between { gap: 4 },
            "under the last"
        );
        assert_eq!(column.pane_over(590.0), PaneOver::Between { gap: 4 });
    }

    #[test]
    fn a_lone_row_is_held_and_carried_like_the_rest() {
        // The strip's lone title is the window's and cannot be held; a column's lone row is a row,
        // and the way to another window's list.
        let column = side(600.0, 1).layout();
        let grip = Grip::new(&column, 0, (60.0, 100.0)).expect("a lone row can be held");
        assert_eq!(grip.track((62.0, 100.0)), Drag::Press);
        assert_eq!(grip.track((300.0, 100.0)), Drag::Carry);
    }

    #[test]
    fn room_made_for_a_tab_in_the_column_moves_the_rows_not_the_answer() {
        // A tab carried over a column of 5 is placed on the column of 6 it will make: the room
        // opens under the pointer.
        let six = side(600.0, 6).layout();
        for y in [60.0, 100.0, 141.0, 200.0] {
            let gap = six.slot_at(y);
            let seated: Vec<usize> = (0..5).map(|index| seat(index, Some(gap))).collect();
            assert!(!seated.contains(&gap), "{seated:?} / {gap} at {y}");
            assert!(
                six.rows[gap].y <= y && y < six.rows[gap].y + six.rows[gap].height + GAP,
                "the pointer is over the room that opened at {y}"
            );
        }
        // Past the last row the tab goes to the end, and the end is a place the room can open at.
        assert_eq!(six.slot_at(580.0), 5);
    }

    #[test]
    fn the_line_for_a_new_tab_runs_in_the_gap_between_rows() {
        let column = side(600.0, 4).layout();
        // Rows are 46, 78, 110, 142, 30 high: the line is the 2 above a row, and below the last.
        assert_eq!(column.between(0), 44.0);
        assert_eq!(column.between(1), 76.0);
        assert_eq!(column.between(3), 140.0);
        assert_eq!(column.between(4), 172.0, "under the last row");
        for gap in 0..=4 {
            // It stands in the gap the pane means (`Between { gap }`) and over no row.
            let line = column.between(gap);
            assert!(
                column
                    .rows
                    .iter()
                    .all(|row| line + GAP <= row.y || row.y + row.height <= line),
                "{gap}"
            );
            assert_eq!(
                column.pane_over(line + GAP / 2.0),
                PaneOver::Between { gap }
            );
        }
        // A scrolled list carries the line with its rows.
        let scrolled = Side {
            scroll: 300.0,
            ..side(400.0, 30)
        }
        .layout();
        assert_eq!(scrolled.between(12), scrolled.rows[12].y - GAP);
    }

    #[test]
    fn a_rows_parts_make_room_for_the_deck_and_for_the_close_button() {
        // The tile alone, a title of 50.4 pt: 6.5 + 22 + 6 in, up to the 8 at the row's end.
        let width = SIDE_WIDTH - 2.0 * EDGE;
        let row = Row::of(width, Some(TILE_WIDTH), 50.4, false);
        assert_eq!(row.lead, Some(Span::new(6.5, 22.0)));
        assert_eq!(row.title, Span::new(34.5, 51.0), "the text, rounded up");
        let long = Row::of(width, Some(TILE_WIDTH), 500.0, false);
        assert_eq!(long.title.end(), width - ROW_END, "cut at the row's end");
        // × or ⌘ showing: the title ends where the hint's box begins.
        let crowded = Row::of(width, Some(TILE_WIDTH), 500.0, true);
        assert_eq!(crowded.title, Span::new(34.5, 119.5));
        assert_eq!(crowded.title.end(), crowded.key.x);
        assert!(crowded.title.end() <= crowded.close.x);
        assert_eq!(crowded.close, Rect::new(160.0, 5.0, 20.0, 20.0));
        assert_eq!(crowded.key, Span::new(154.0, 26.0));
        // The ⌘ hint's box is the bar's: as wide as a chip's padding, the same inset from the
        // end, so the hint that fits a chip fits a row; and it ends where the × does.
        assert_eq!(crowded.key.width, CHIP_PAD);
        assert_eq!(crowded.key.end(), width - CLOSE_INSET);
        assert_eq!(crowded.key.end(), crowded.close.x + crowded.close.width);
        // A deck of two edges takes its steps from the title.
        let deck = Row::of(width, Some(lead_width(TILE_WIDTH, 2)), 500.0, false);
        assert_eq!(deck.lead, Some(Span::new(6.5, 30.0)));
        assert_eq!(deck.title, Span::new(42.5, 133.5));
        assert_eq!(deck.title.end(), long.title.end(), "the same end");
        // Icons off: the indicator's room, kept while it shows nothing; or no element at all.
        assert_eq!(
            Row::of(width, Some(INDICATOR_SIDE), 500.0, false).title.x,
            24.5
        );
        let bare = Row::of(width, None, 500.0, false);
        assert_eq!((bare.lead, bare.title), (None, Span::new(6.5, 169.5)));
        // The title's room is the chip's rule: one copy.
        assert_eq!(
            title_row(169.5, 500.0, Some(22.0)).2,
            long.title.width,
            "the strip's title and the column's take the same room"
        );
        // The name field takes the longest title's place, beside the lead: the same ends.
        assert_eq!(
            Row::field(width, None).x,
            bare.title.x,
            "a row with no lead starts at the field"
        );
        assert_eq!(Row::field(width, Some(TILE_WIDTH)), long.title);
        let lead = Some(lead_width(TILE_WIDTH, 2));
        assert_eq!(
            Row::field(width, lead),
            deck.title,
            "a deck's title moves the field too"
        );
    }

    /// The column's width is the window's to give, within the bounds: a wide window takes what was
    /// asked, a narrow one narrows the column first so the content keeps its least, and nothing
    /// narrows it past the bar's narrowest tab.
    #[test]
    fn the_columns_width_keeps_its_bounds_and_gives_way_to_the_content() {
        assert_eq!((SIDE_MIN, SIDE_MAX), (184.0, 400.0));
        assert_eq!(side_width(SIDE_WIDTH, 900.0), SIDE_WIDTH, "as asked");
        assert_eq!(side_width(260.0, 900.0), 260.0);
        assert_eq!(
            side_width(50.0, 900.0),
            SIDE_MIN,
            "no narrower than its head"
        );
        assert_eq!(
            side_width(900.0, 1600.0),
            SIDE_MAX,
            "no wider than twice the default"
        );
        // The content keeps 300 pt while the column can give it.
        assert_eq!(side_width(400.0, 600.0), 300.0);
        assert_eq!(side_width(SIDE_WIDTH, 490.0), 190.0);
        assert_eq!(side_width(SIDE_WIDTH, 450.0), SIDE_MIN);
        assert_eq!(
            side_width(SIDE_WIDTH, 300.0),
            SIDE_MIN,
            "the column stops at its least"
        );
        assert_eq!(
            side_width(SIDE_WIDTH, 100.0),
            100.0,
            "never wider than the window"
        );
        // Whole points, so the content's edge and the line before it sit on device pixels.
        assert_eq!(side_width(230.37, 900.0), 230.0);
        assert_eq!(side_width(230.5, 900.0), 231.0);
        assert_eq!(side_width(400.0, 650.6), 350.0);
    }

    /// A wider or narrower column moves its rows' ends, New Tab's end and the warning with its
    /// edge, and a row's parts with the row's end: the right-hand ones stay at the end, the title
    /// takes or gives the difference.
    #[test]
    fn a_resized_column_carries_its_rows_and_their_ends() {
        for width in [SIDE_MIN, SIDE_WIDTH, 260.0, SIDE_MAX] {
            let column = Side {
                width,
                warning: true,
                ..side(600.0, 3)
            }
            .layout();
            assert_eq!(column.width, width);
            assert_eq!(column.list.width, width);
            assert_eq!(column.row_width(), width - 2.0 * EDGE);
            assert!(
                column
                    .rows
                    .iter()
                    .all(|row| row.x == EDGE && row.width == column.row_width())
            );
            let warning = column.warning.expect("a warning shows");
            assert_eq!(warning.x, EDGE, "{width}: the warning stays in the corner");
            assert_eq!(column.new_tab.x + column.new_tab.width, width - EDGE);
            assert_eq!(column.activity.x + BUTTON + BUTTON_GAP, column.new_tab.x);
            assert!(
                column.sidebar.x + BUTTON + BUTTON_GAP <= column.activity.x,
                "{width}: the head's buttons never meet"
            );

            let row = Row::of(column.row_width(), Some(TILE_WIDTH), 1000.0, true);
            assert_eq!(
                row.close.x + row.close.width,
                column.row_width() - CLOSE_INSET
            );
            assert_eq!(row.key.end(), column.row_width() - CLOSE_INSET);
            assert_eq!(row.title.end(), row.key.x, "{width}");
            assert_eq!(
                Row::field(column.row_width(), Some(TILE_WIDTH)).end(),
                column.row_width() - ROW_END
            );
        }
        // At the narrowest the title still has room beside the tile and the ⌘ box.
        let narrow = Row::of(
            SIDE_MIN - 2.0 * EDGE,
            Some(lead_width(TILE_WIDTH, 2)),
            1000.0,
            true,
        );
        assert!(narrow.title.width > 40.0, "{:?}", narrow.title);
    }
}
