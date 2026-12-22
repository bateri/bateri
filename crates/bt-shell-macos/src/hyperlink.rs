//! ⌘-hover and ⌘-click on a link in the grid, the fill band and the dock's
//! input line; the ⌘-less OSC 8 hover, the target label and the right-click
//! menu.
//!
//! `bt-core` finds the link (`Session::link_at`) and draws its underline from the
//! hover slot (`Session::set_link_hover`); `bt-shell-common::links` says what a
//! path is on disk and what a click does. This module is the AppKit half in
//! between, an `impl BateriView` block next to `view.rs` (the `uploader`
//! precedent):
//!
//! - **⌘ is read on every event** (`mouseMoved:`'s and `flagsChanged:`'s
//!   `modifierFlags`, `NSEvent.modifierFlags` on the asynchronous returns), so
//!   a ⌘ released in another application cannot leave the underline hanging —
//!   the window resigning key clears it too (`windowDidResignKey:`, which also
//!   fires when the application deactivates).
//! - **The hit test runs once per cell and ⌘ state**: motion inside the same
//!   cell does not touch the `Term` lock, motion inside the same link is a
//!   no-op `set_link_hover` (no frame). With ⌘ any link counts (solid
//!   underline, hand cursor); without it only an OSC 8 link does (a **dashed**
//!   underline, no hand — the text does not name its target, a plain-text link
//!   is its own target and every `ls` word would light up).
//! - **⌘ over an OSC 8 link shows its target** in the pane's bottom-left label
//!   ([`crate::pane::TerminalPane::set_link_target`]): AppKit's, outside
//!   the frame path.
//! - **A path is verified on a background queue** — a serial queue per view, so
//!   a `stat` hanging on a network disk stalls only this pane's next
//!   verifications, never the main thread or the frame. The answer comes back
//!   to the main queue by pane id ([`crate::pane::PaneLookup`]) and is taken
//!   only if the pointer is still on the same candidate. Until it is back the
//!   path is not underlined and a ⌘-press takes today's route (report or
//!   selection) — a known limit.
//! - **A remote path is verified remotely** (`LinkHit::remote`): its candidates name the remote disk, so instead of a local `stat` the
//!   pane's helper ssh session is asked ([`crate::remote_helper`], one round
//!   trip on an open connection, its answers cached per remote generation). A
//!   relative name needs the remote OSC 7 folder: without it there is no link
//!   and the pane's label says why; a helper that cannot connect says its
//!   reason there too. The right-click menu downloads it.
//! - **A stale stamp re-finds**: when output, a scroll or a clear moves the
//!   scrollback the frame drops the hover and says so (`Wake::link_hover_lost`);
//!   while the window is key the same point is asked again and, if the link is the
//!   same one, its earlier verification is reused (no second `stat` per output
//!   round). In the dock the stamp is the input line's text: a key that changes
//!   `BUFFER` drops it the same way (`Session::dock`).
//! - **The press is the link's in every mode** (`Gesture::pressed_link`): the
//!   verified hover is locked at the press and the release opens it if the
//!   pointer is still over the locked range and the click count is one.
//!
//! - **A right click on a link heads the terminal's context menu with the link's items**
//!   ([`crate::context_menu`]; mouse mode off; the band and the dock are never the
//!   application's): "Open Link"/"Copy Link", on a path "Open in <program>" (where the program
//!   takes it)/"Reveal in Finder"/"Copy Path", on a server's path the downloads too. The path is
//!   verified on the same background queue first, for [`MENU_WAIT`] at most — a missing one is
//!   no link, and its menu has the edit items alone.
//!
//! Opening — a click and the menu's "Open" alike — is the person's own act. **A path** (on this
//! Mac or on a server) opens in the program `[apps] open_with` names, on the computer it is on,
//! in a floating pane; where there is no such program it is no link, and nothing of a path is
//! handed to the system to open. Any other link follows `links::action`'s policy: a URL goes to
//! its default application, an uncommon OSC 8 scheme asks first and `bateri://` is swallowed.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use bt_core::{CellHalf, LinkHit, LinkKind, LinkPoint, LinkSpan, SelectionPoint, UnderlineStyle};
use bt_gpu::{CellMetrics, Origin};
use bt_shell_common::open_with::{Choice, Thing};
use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSEvent, NSMenu, NSMenuItem, NSModalResponse,
    NSModalResponseOK, NSOpenPanel, NSPasteboard, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLBookmarkResolutionOptions, ns_string,
};

use crate::child;
use crate::clipboard;
use crate::launch::{OpenProgram, OpenTarget};
use crate::links::{self, Entry, LinkAction, Resolved};
use crate::pane::{PaneMachine, TerminalPane};
use crate::pointer;
use crate::remote_files::{self, RemoteEntry};
use crate::remote_helper::{self, Answer, Query, Request};
use crate::sheets::{self, Asker};
use crate::uploader::{ESCAPE, add_key_monitor, remove_monitor};
use crate::view::{BateriView, OutOfGrid};

/// A link whose target is known to be one: a URL or OSC 8 link as found, a path
/// after the background `stat` found it.
#[derive(Clone, Debug)]
pub(crate) struct Verified {
    /// The link drawn and opened: for a path query the candidate that exists
    /// ([`LinkHit::choose`]), otherwise the hit itself.
    hit: LinkHit,
    /// What the path is on disk; `None` for a link that names no local path.
    resolved: Option<Resolved>,
    /// A remote path's absolute path and what it is on the remote disk;
    /// `None` for every local link.
    remote: Option<(String, RemoteEntry)>,
    /// The hit as the hit test gave it — a re-found link is matched against
    /// this, not against the narrowed one ([`Verified::refresh`]).
    query: LinkHit,
    /// Which of the query's candidates won (`0` for a non-path link).
    index: usize,
    /// The program a click on this path opens in; `None` for a link that is no path, and for a
    /// path the menu was asked for that no program opens (the menu has no "Open in" then).
    program: Option<String>,
}

impl Verified {
    /// A link that needs no `stat` (a URL, a non-file OSC 8 link).
    fn plain(hit: LinkHit) -> Self {
        Verified {
            query: hit.clone(),
            hit,
            resolved: None,
            remote: None,
            index: 0,
            program: None,
        }
    }

    /// The background answer for `query`: the winning candidate and what it is.
    fn found(query: LinkHit, index: usize, resolved: Resolved, program: Option<String>) -> Self {
        Verified {
            hit: narrowed(&query, index),
            resolved: Some(resolved),
            remote: None,
            query,
            index,
            program,
        }
    }

    /// The helper's answer for the remote `query`: the winning candidate, its
    /// remote absolute path and what it is.
    fn found_remote(
        query: LinkHit,
        index: usize,
        path: String,
        entry: RemoteEntry,
        program: Option<String>,
    ) -> Self {
        Verified {
            hit: narrowed(&query, index),
            resolved: None,
            remote: Some((path, entry)),
            query,
            index,
            program,
        }
    }

    /// The same link re-found as `query` (fresh stamp, `same_link` with
    /// [`Verified::query`]): the verification stands, the narrowed hit takes the
    /// new stamp.
    fn refresh(&self, query: LinkHit) -> Self {
        Verified {
            hit: narrowed(&query, self.index),
            resolved: self.resolved.clone(),
            remote: self.remote.clone(),
            query,
            index: self.index,
            program: self.program.clone(),
        }
    }
}

/// A path query narrowed to candidate `index`; any other hit as it is.
fn narrowed(query: &LinkHit, index: usize) -> LinkHit {
    query.choose(index).unwrap_or_else(|| query.clone())
}

/// The file-system paths a hit asks about, in order: a path query's
/// candidates (iTerm2's search), a `file://` link's path —
/// `None` for a link that names no local path.
fn local_paths(hit: &LinkHit) -> Option<Vec<std::path::PathBuf>> {
    if hit.candidates.is_empty() {
        links::local_path(&hit.target, &hit.kind).map(|path| vec![path])
    } else {
        Some(
            hit.candidates
                .iter()
                .map(|c| c.target.clone().into())
                .collect(),
        )
    }
}

/// What a path on this Mac is, as the rule for a click asks it.
fn thing_of(entry: &Entry) -> Thing {
    match entry {
        Entry::Dir => Thing::Folder,
        Entry::File { .. } => Thing::File,
    }
}

/// What a path on a server is, as the rule for a click asks it.
fn remote_thing(entry: RemoteEntry) -> Thing {
    match entry {
        RemoteEntry::File { .. } => Thing::File,
        RemoteEntry::Dir(_) => Thing::Folder,
    }
}

/// A remote hit's candidate names, in the order they are tried.
fn remote_candidates(hit: &LinkHit) -> Vec<String> {
    if hit.candidates.is_empty() {
        vec![hit.target.clone()]
    } else {
        hit.candidates.iter().map(|c| c.target.clone()).collect()
    }
}

/// How a hit is verified before it is a link.
enum Check {
    /// Nothing to verify: a URL, a non-file OSC 8 link.
    None,
    /// The local `stat`s of these paths, in order, and the program a click on one that is a file or
    /// a folder opens in ([`TerminalPane::open_choice`]): without one a path is no link, and
    /// the menu has no "Open in" for it.
    Local(Vec<std::path::PathBuf>, Option<Choice>),
    /// The helper session's answer for these remote candidates, and the program as for
    /// [`Check::Local`].
    Remote(Vec<String>, Option<Choice>),
    /// A remote hit that cannot be one: only relative names while the remote
    /// folder is unknown — the label says why.
    CwdUnknown,
    /// A remote hit while no remote session runs any more, or before the
    /// user's ssh logged in: no link.
    Gone,
}

/// A cell the link hit test can be asked about: a **signed** screen row
/// (negative is the fill band, [`link_cell_at`]) or a row of the dock's input
/// block inside its drawn vertical window (`window_point_dock`). Two variants,
/// so a dock row `0` and a screen row `0` never compare equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkCell {
    Screen(i32, u16),
    Dock(u16, u16),
}

impl LinkCell {
    fn point(self) -> LinkPoint {
        match self {
            LinkCell::Screen(row, col) => LinkPoint::Screen { row, col },
            LinkCell::Dock(row, col) => LinkPoint::Dock(SelectionPoint {
                col,
                row,
                half: CellHalf::Left,
            }),
        }
    }
}

/// The view's link state ([`BateriView::link_state`]); main thread only.
#[derive(Default)]
pub(crate) struct LinkState {
    /// The link cell the last motion asked about — the hit test's notch, with
    /// [`LinkState::command`].
    cell: Option<LinkCell>,
    /// Whether ⌘ was down when [`LinkState::cell`] was asked: pressing or
    /// releasing ⌘ over the same cell asks again, another modifier does not.
    command: bool,
    /// The drawn (verified) hover: a ⌘-press is matched against it.
    hover: Option<Verified>,
    /// Whether [`LinkState::hover`] is drawn the ⌘ way (solid, hand cursor) —
    /// `false` for the ⌘-less OSC 8 hover (dashed, no hand).
    command_hover: bool,
    /// A path candidate whose `stat` is in flight.
    pending: Option<LinkHit>,
    /// The last candidate the `stat` did not find: moving inside it does not ask again.
    missing: Option<LinkHit>,
    /// The hover locked at a ⌘-press; the release compares with it.
    pressed: Option<Verified>,
    /// A right click's path candidate whose `stat` is in flight: the menu pops
    /// only if it is still this one (a later press or a cleared hover forgets it,
    /// so a `stat` hanging on a network disk cannot pop a menu much later).
    menu_pending: Option<LinkHit>,
    /// The link the open context menu acts on; its items take it.
    menu: Option<Verified>,
    /// The serial queue of the path verifications, born at the first one.
    queue: Option<DispatchRetained<DispatchQueue>>,
    /// Whether the pane's label shows a note in place of a link — why a remote
    /// name is no link; cleared with the hover.
    note: bool,
}

impl LinkState {
    /// The serial queue what a path names is looked at on.
    fn queue(&mut self) -> &DispatchQueue {
        self.queue
            .get_or_insert_with(|| DispatchQueue::new("dev.bateri.link", None))
    }
}

/// Opens `path` in the program of `choice`, which takes what it is; a path the program does not
/// take beeps.
fn open_chosen(
    pane: &TerminalPane,
    choice: &Choice,
    thing: Thing,
    path: String,
    line: Option<u32>,
    server: bool,
) {
    if !choice.takes(thing) {
        return sheets::beep();
    }
    pane.open_program(OpenProgram {
        name: choice.name.clone(),
        target: OpenTarget::Path { thing, path, line },
        server,
    });
}

/// Whether two hits are the same link — the same cells, target, kind and path
/// candidates; the stamp is left out (it moves with every output round while
/// the link stays).
fn same_link(a: &LinkHit, b: &LinkHit) -> bool {
    a.spans == b.spans
        && a.target == b.target
        && a.kind == b.kind
        && a.candidates == b.candidates
        && a.remote == b.remote
}

/// Whether `cell` is one of the link's cells — on the surface the link was
/// found on ([`LinkHit::in_dock`]).
fn on_link(hit: &LinkHit, cell: LinkCell) -> bool {
    spans_contain(&hit.spans, hit.in_dock(), cell)
}

/// How a hit is drawn with ⌘ down or up: with ⌘ every link solid;
/// without it only an OSC 8 link, dashed — the plain-text link is not
/// highlighted at all. `None` → nothing to show.
fn hover_style(hit: &LinkHit, command: bool) -> Option<UnderlineStyle> {
    if command {
        Some(UnderlineStyle::Single)
    } else if hit.kind == LinkKind::Osc8 {
        Some(UnderlineStyle::Dashed)
    } else {
        None
    }
}

/// How long a right click waits for its path's verification ([`BateriView::wait_for_menu`])
/// before the menu pops without the link's items: the bound for a `stat` hanging on a network
/// disk and for a server whose helper is still connecting. A choice, not a measurement — short
/// enough that the menu still answers the click.
pub(crate) const MENU_WAIT: Duration = Duration::from_millis(300);

/// What a verification is for: the hover, or the context menu popping at a
/// point of the view.
#[derive(Clone, Copy)]
enum Then {
    Hover,
    Menu(NSPoint),
}

/// Whether `cell` is one of `spans`' cells, `in_dock` saying which surface's.
fn spans_contain(spans: &[LinkSpan], in_dock: bool, cell: LinkCell) -> bool {
    let (row, col) = match cell {
        LinkCell::Screen(row, col) if !in_dock => (row, col),
        LinkCell::Dock(row, col) if in_dock => (i32::from(row), col),
        _ => return false,
    };
    spans
        .iter()
        .any(|span| span.row == row && (span.first..=span.last).contains(&col))
}

/// Mouse point → the link hit test's cell ([`LinkPoint::Screen`]): a **signed**
/// screen row (negative is the fill band above the origin, `-1` its bottom row —
/// [`crate::view::cover_of`]'s arithmetic, floor instead of ceiling) and a column.
/// Pure, the inputs of [`crate::view::point_to_pointer`].
///
/// `None` outside the grid's columns, in the left padding and below the grid
/// (the dock band). Above the origin nothing is rejected here: whether a band
/// row stands on screen is `bt-core`'s question (`drawn_lines`), asked under the
/// `Term` lock with the frame's own numbers. **The top fade is a band row too**
/// here: a link in the text thinning away there underlines on ⌘-hover and
/// opens on ⌘-click, where the selection takes the fade for the window's edge
/// ([`crate::view::point_to_pointer`]) — the gesture aimed at what the eye sees
/// works where it sees it.
pub(crate) fn link_cell_at(
    view_px: (f64, f64),
    metrics: CellMetrics,
    origin_px: f64,
    scale: f64,
    cols: u16,
    rows: u16,
) -> Option<(i32, u16)> {
    let (cell_w, cell_h) = metrics.cell_px();
    let (cell_w, cell_h) = (f64::from(cell_w.max(1)), f64::from(cell_h.max(1)));
    let x = view_px.0 * scale - f64::from(metrics.grid_inset().left);
    let y = view_px.1 * scale - origin_px;
    if x < 0.0 || x >= cell_w * f64::from(cols) || !y.is_finite() {
        return None;
    }
    // `as` saturates: a giant negative y is a row no band has.
    let row = (y / cell_h).floor() as i32;
    (row < i32::from(rows)).then_some((row, (x / cell_w) as u16))
}

/// The link's cells as rectangles in **physical pixels** of the flipped view —
/// `(x, y, width, height)`, one per span: the inverse of [`link_cell_at`], so the
/// hand cursor covers exactly the cells the hit test answers for.
fn span_rects_px(spans: &[LinkSpan], metrics: CellMetrics, origin_px: f64) -> Vec<[f64; 4]> {
    let (cell_w, cell_h) = metrics.cell_px();
    let (cell_w, cell_h) = (f64::from(cell_w), f64::from(cell_h));
    spans
        .iter()
        .map(|span| {
            let width = f64::from(span.last.saturating_sub(span.first) + 1) * cell_w;
            [
                f64::from(metrics.grid_inset().left) + f64::from(span.first) * cell_w,
                origin_px + f64::from(span.row) * cell_h,
                width,
                cell_h,
            ]
        })
        .collect()
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// The macOS `stat` for `links::resolve`: a **Finder alias** is resolved first, then
/// `links::stat` follows the symlinks and reads what is there.
///
/// An alias is a regular file (a bookmark with the `kIsAlias` FinderInfo flag), so
/// `canonicalize` does not follow it — `notes.md` that is an alias to an `.app` would stay
/// a non-executable `.md` file and pass for a document — while Launch Services, handed it,
/// resolves it and launches the app (or runs the `.terminal` behind a `README.txt`). Plain
/// `tar` keeps the FinderInfo and a DMG carries aliases, neither quarantined. Resolved
/// here, the alias is judged and opened as what it names, like a symlink.
///
/// `URLByResolvingAliasFileAtURL` follows symlinks too and **whole chains** (alias → link →
/// alias, up to 32 hops; a loop or a longer chain is an error), and answers a path that is
/// no alias with itself. `WithoutUI` and `WithoutMounting`: never a dialog, never a volume
/// mounted for a hover. **An alias that does not resolve is no link** (`None`, as a dangling
/// symlink is): its target may be on a volume Launch Services would mount and launch from.
///
/// Blocking like `links::stat` — on the view's background queue ([`BateriView::verify_paths`])
/// and in [`folder_action`]; `NSURL` is thread-safe.
fn stat(path: &Path) -> Option<(links::Entry, std::path::PathBuf)> {
    let url = NSURL::from_file_path(path)?;
    let options =
        NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting;
    let resolved = NSURL::URLByResolvingAliasFileAtURL_options_error(&url, options).ok()?;
    links::stat(&resolved.to_file_path()?)
}

/// Opens the folder `path` in a Finder window (Shell ▸ Show Folder in Finder, the palette's ⌘⏎
/// on a folder); a path that is not a folder beeps ([`folder_action`]).
///
/// On the main thread: a few `lstat`s, an alias check and one `isFilePackageAtPath` on a
/// folder the user picked.
pub(crate) fn show_folder(path: &Path) {
    let workspace = NSWorkspace::sharedWorkspace();
    match folder_action(path) {
        Some(Show::Open(target)) => {
            workspace.openURL(&file_url(&target));
        }
        Some(Show::Reveal(path)) => {
            workspace
                .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[file_url(&path)]));
        }
        None => crate::sheets::beep(),
    }
}

/// What Show Folder in Finder does with a path.
#[derive(Debug, PartialEq, Eq)]
enum Show {
    /// Open the folder in a Finder window.
    Open(std::path::PathBuf),
    /// Show the item selected in Finder.
    Reveal(std::path::PathBuf),
}

/// [`show_folder`]'s decision: a folder opens at its real path, **a package is revealed** — the
/// folder comes from OSC 7 (a `cd Evil.app`, or any output that prints the sequence) or from the
/// palette, and `openURL` on `Evil.app` (or on a link or an alias to it) launches it. `None` for
/// anything that is not a folder.
fn folder_action(path: &Path) -> Option<Show> {
    let (links::Entry::Dir, target) = stat(path)? else {
        return None;
    };
    Some(if is_package(&target) {
        Show::Reveal(path.to_path_buf())
    } else {
        Show::Open(target)
    })
}

/// Whether `path` is a package (`.app`, `.pkg`, a bundle): a directory the system treats as one
/// file. Asked about a real path only ([`stat`] followed every symlink and Finder alias):
/// `isFilePackageAtPath` answers `false` for a symlink to an `.app`.
fn is_package(path: &Path) -> bool {
    let text = NSString::from_str(&path.to_string_lossy());
    NSWorkspace::sharedWorkspace().isFilePackageAtPath(&text)
}

/// Hands a URL string to its default application; a string `NSURL` rejects does nothing.
pub(crate) fn open_url(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Whether ⌘ is down **now** — the asynchronous returns have no event.
fn command_down() -> bool {
    pointer::link_command(NSEvent::modifierFlags_class())
}

impl BateriView {
    /// The pointer's link cell at a window point: the grid and the band
    /// ([`link_cell_at`]), below them the dock's input block (the dock
    /// selection's geometry, `window_point_dock`; the context line, the band's
    /// padding and the mark's columns are `bt-core`'s rejection).
    fn link_cell(&self, in_window: NSPoint) -> Option<LinkCell> {
        let (metrics, (cols, rows)) = self.metrics()?;
        let point = self.convertPoint_fromView(in_window, None);
        let scale = self.window()?.backingScaleFactor();
        let origin = self.origin().map_or(0.0, Origin::px);
        link_cell_at(
            (point.x, point.y),
            metrics,
            f64::from(origin),
            scale,
            cols,
            rows,
        )
        .map(|(row, col)| LinkCell::Screen(row, col))
        .or_else(|| {
            self.window_point_dock(in_window, OutOfGrid::Reject)
                .map(|point| LinkCell::Dock(point.row, point.col))
        })
    }

    /// The pointer's link cell now, without an event.
    fn pointer_link_cell(&self) -> Option<LinkCell> {
        self.link_cell(self.window()?.mouseLocationOutsideOfEventStream())
    }

    /// `mouseMoved:`: asks for the link under a **new** cell or a new ⌘ state
    /// ([`hover_style`] — any link with ⌘, an OSC 8 link without). Motion inside
    /// the same cell costs one flag test and one borrow — no `Term` lock.
    pub(crate) fn link_motion(&self, event: &NSEvent) {
        let command = pointer::link_command(event.modifierFlags());
        let at = self.link_cell(event.locationInWindow());
        self.ask_link(at, command);
    }

    /// `flagsChanged:`: ⌘ went down or up → the link under the pointer asked
    /// again with the new state (solid ↔ dashed, or cleared). A path candidate
    /// the `stat` did not find is forgotten when ⌘ goes up (it is asked again
    /// at the next ⌘ — a file created meanwhile is found).
    pub(crate) fn link_flags(&self, event: &NSEvent) {
        let command = pointer::link_command(event.modifierFlags());
        if !command {
            self.link_state().borrow_mut().missing = None;
        }
        self.ask_link(self.pointer_link_cell(), command);
    }

    /// The notch: the hit test runs only if the cell or the ⌘ state changed.
    fn ask_link(&self, at: Option<LinkCell>, command: bool) {
        {
            let mut state = self.link_state().borrow_mut();
            if state.cell == at && state.command == command {
                return;
            }
            state.cell = at;
            state.command = command;
        }
        self.find_link(at, command);
    }

    /// The frame dropped a stale hover (`Wake::link_hover_lost`): if the window
    /// is key the same point is asked again with ⌘'s state now, otherwise
    /// everything clears — the only thing that stops the drop → re-find cycle
    /// when the window is not the user's.
    pub(crate) fn link_lost(&self) {
        let key = self.pane().is_some_and(|pane| pane.is_active());
        if key {
            let (at, command) = (self.pointer_link_cell(), command_down());
            {
                let mut state = self.link_state().borrow_mut();
                state.cell = at;
                state.command = command;
            }
            self.find_link(at, command);
        } else {
            self.clear_link();
        }
    }

    /// Removes the hover and forgets the in-flight candidates; a press already
    /// locked stays (⌘ is read at the press). Idempotent and cheap when nothing is shown.
    pub(crate) fn clear_link(&self) {
        let shown = {
            let mut state = self.link_state().borrow_mut();
            state.cell = None;
            state.command = false;
            state.pending = None;
            state.missing = None;
            state.menu_pending = None;
            state.hover.take().is_some() || state.note
        };
        if shown {
            self.hide_hover();
        }
    }

    /// The hit test at `at` and what follows from it, `command` saying which
    /// links count and how they are drawn ([`hover_style`]).
    fn find_link(&self, at: Option<LinkCell>, command: bool) {
        let Some(session) = self.session() else {
            return;
        };
        let hit = at
            .and_then(|cell| session.link_at(cell.point()))
            .filter(|hit| hover_style(hit, command).is_some());
        let Some(hit) = hit else {
            let shown = {
                let mut state = self.link_state().borrow_mut();
                state.pending = None;
                state.hover.take().is_some() || state.note
            };
            if shown {
                self.hide_hover();
            }
            return;
        };
        // The same link as the shown one (re-found after output, the pointer
        // moved inside it or ⌘ changed its style): only the stamp may be new, the
        // verification stands.
        let reuse = {
            let state = self.link_state().borrow();
            state
                .hover
                .as_ref()
                .filter(|shown| same_link(&shown.query, &hit))
                // The setting may have changed under a shown path: it is verified again then.
                .filter(|shown| self.program_stands(shown))
                .map(|shown| shown.refresh(hit.clone()))
        };
        if let Some(link) = reuse {
            self.show_link(link, command);
            return;
        }
        let check = match self.check(&hit) {
            Check::None => {
                self.show_link(Verified::plain(hit), command);
                return;
            }
            Check::CwdUnknown => {
                self.link_state().borrow_mut().pending = None;
                self.show_note(remote_helper::remote_cwd_unknown(
                    session.remote_setup_fault(),
                ));
                return;
            }
            // A path no program opens is no link: not underlined, no hand.
            Check::Gone | Check::Local(_, None) | Check::Remote(_, None) => {
                let shown = {
                    let mut state = self.link_state().borrow_mut();
                    state.pending = None;
                    state.hover.take().is_some() || state.note
                };
                if shown {
                    self.hide_hover();
                }
                return;
            }
            check @ (Check::Local(_, Some(_)) | Check::Remote(_, Some(_))) => check,
        };
        let (in_flight, missing, shown) = {
            let mut state = self.link_state().borrow_mut();
            let in_flight = state.pending.as_ref().is_some_and(|p| same_link(p, &hit));
            let missing = state.missing.as_ref().is_some_and(|m| same_link(m, &hit));
            // Whatever is shown is another query (the same one returned above).
            // While the new one is in flight a shown name still under the
            // pointer stays (moving from `My` to `Drive` of `My Drive` must not
            // flicker); the answer replaces or removes it.
            let keep = !missing
                && at.is_some_and(|cell| {
                    state
                        .hover
                        .as_ref()
                        .is_some_and(|shown| on_link(&shown.hit, cell))
                });
            let shown = !keep && state.hover.take().is_some();
            // A new candidate, or the in-flight one with a fresher stamp; a
            // candidate known to be missing waits for nothing.
            state.pending = (!missing).then(|| hit.clone());
            (in_flight, missing, shown)
        };
        if shown {
            self.hide_hover();
        }
        if in_flight || missing {
            return;
        }
        self.verify(check, hit, Then::Hover);
    }

    /// Whether the program a shown path was verified for is the one the setting names now: the
    /// hover outlives a change of `[apps] open_with`, and an underline must not promise what the
    /// click will not do. A link that is no path has no program and stands.
    fn program_stands(&self, shown: &Verified) -> bool {
        if shown.resolved.is_none() && shown.remote.is_none() {
            return true;
        }
        let now = self
            .pane()
            .and_then(|pane| pane.open_choice(shown.remote.is_some()))
            .map(|choice| choice.name);
        shown.program == now
    }

    /// How `hit` is verified ([`Check`]): a remote hit by the helper session,
    /// relative names only if the remote folder is known.
    fn check(&self, hit: &LinkHit) -> Check {
        if hit.remote {
            let candidates = remote_candidates(hit);
            let Some(session) = self.session() else {
                return Check::Gone;
            };
            // Before the user's ssh has logged in nothing is asked:
            // the check would connect in the background. No link, nothing
            // remembered as missing — the next hover after the login asks.
            let served = self.pane().and_then(|pane| pane.server_target());
            if served.is_none() || crate::jobs::remote_login(session).is_none() {
                Check::Gone
            } else if remote_helper::cwd_unknown(&candidates, &session.remote_link_directory()) {
                Check::CwdUnknown
            } else {
                Check::Remote(
                    candidates,
                    self.pane().and_then(|pane| pane.open_choice(true)),
                )
            }
        } else {
            local_paths(hit).map_or(Check::None, |paths| {
                Check::Local(paths, self.pane().and_then(|pane| pane.open_choice(false)))
            })
        }
    }

    /// Sends a [`Check::Local`] or [`Check::Remote`] on its way; the others
    /// need no answer.
    fn verify(&self, check: Check, hit: LinkHit, then: Then) {
        match check {
            Check::Local(paths, choice) => self.verify_paths(paths, hit, then, choice),
            Check::Remote(candidates, choice) => {
                self.verify_remote(candidates, hit, then, choice);
            }
            Check::None | Check::CwdUnknown | Check::Gone => {}
        }
    }

    /// Asks the pane's helper session which remote candidate exists; the answer returns to the main queue by pane id with the
    /// generation it was asked under — a reply from an ended ssh session is
    /// dropped ([`BateriView::link_remote_verified`]).
    fn verify_remote(
        &self,
        candidates: Vec<String>,
        hit: LinkHit,
        then: Then,
        choice: Option<Choice>,
    ) {
        let (Some(pane), Some(session)) = (self.pane(), self.session()) else {
            return;
        };
        let Some((command, target, _)) = pane.server_target() else {
            return;
        };
        let cwd = session.remote_link_directory();
        let (id, lookup) = (pane.id(), pane.lookup());
        let request = Request {
            command,
            host: target.host.clone(),
            // A background job: asks nobody.
            dial: pane.dial(target, None),
            query: Query::Verify { candidates, cwd },
            reply: Box::new(move |answer| {
                let found = match answer {
                    Ok(Answer::Verified(found)) => Ok(found),
                    Ok(Answer::Counted(_) | Answer::Load(_) | Answer::Ports(_)) => Ok(None),
                    Err(text) => Err(text),
                };
                DispatchQueue::main().exec_async(move || {
                    // audit: a block running on the main queue is on the main thread by definition.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(pane) = lookup(mtm, id) {
                        pane.view().link_remote_verified(
                            &hit,
                            command,
                            found,
                            then,
                            choice.as_ref(),
                        );
                    }
                });
            }),
        };
        pane.remote_helper().borrow_mut().ask(request);
    }

    /// The helper's answer: the hover's or the menu's, as [`Then`] says — only if
    /// the remote session it was asked under still runs. An error is no link and
    /// its reason goes to the label while ⌘ is down.
    fn link_remote_verified(
        &self,
        hit: &LinkHit,
        command: u64,
        found: Result<Option<(usize, String, RemoteEntry)>, String>,
        then: Then,
        choice: Option<&Choice>,
    ) {
        let current = self
            .pane()
            .and_then(|pane| pane.server_target())
            .is_some_and(|(now, ..)| now == command);
        let (found, note) = match found {
            Ok(found) if current => (found, None),
            Ok(_) => (None, None),
            Err(text) => (None, current.then_some(text)),
        };
        // The second step of the rule: whether the program takes what the path is. The hover has
        // a link only if it does; the menu is for any path that is there, and has "Open in" when
        // it does.
        let found = found.map(|(index, path, entry)| {
            let program = choice
                .filter(|choice| choice.takes(remote_thing(entry)))
                .map(|choice| choice.name.clone());
            (index, path, entry, program)
        });
        match then {
            Then::Hover => self.settle_hover(
                hit,
                found.filter(|(.., program)| program.is_some()).map(
                    |(index, path, entry, program)| {
                        move |query| Verified::found_remote(query, index, path, entry, program)
                    },
                ),
                note,
            ),
            Then::Menu(at) => self.settle_menu(
                hit,
                found.map(|(index, path, entry, program)| {
                    move |query| Verified::found_remote(query, index, path, entry, program)
                }),
                at,
            ),
        }
    }

    /// Throws the `stat`s ([`stat`]: Finder aliases and symlinks followed) to
    /// the view's serial queue — every candidate of a path query in one job,
    /// the first that exists wins ([`links::resolve_first`]); the answer
    /// returns to the main queue by pane id — to the hover
    /// ([`BateriView::settle_hover`]) or to the context menu
    /// ([`BateriView::settle_menu`]).
    fn verify_paths(
        &self,
        paths: Vec<std::path::PathBuf>,
        hit: LinkHit,
        then: Then,
        choice: Option<Choice>,
    ) {
        let (Some(pane), Some(session)) = (self.pane(), self.session()) else {
            return;
        };
        let (id, lookup) = (pane.id(), pane.lookup());
        let cwd = session.working_directory();
        let mut state = self.link_state().borrow_mut();
        state.queue().exec_async(move || {
            // `home` may read the passwd entry: here, off the main thread.
            let home = child::home();
            let found = links::resolve_first(
                paths.iter().map(std::path::PathBuf::as_path),
                cwd.as_deref(),
                home.as_deref(),
                stat,
            );
            // This Mac has the program when the link to it is there: looked for here, where the
            // paths are, and not in what this Mac's kablo said it has — which it does not say to a
            // level of `off`. The link is under the home folder where the installer puts it
            // (`open_with::bin_here`), not in the folder of what this copy follows.
            let here = choice.as_ref().is_some_and(Choice::is_here);
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    // The second step of the rule: whether the program takes what the path is
                    // (and a path it can be handed as text). The hover has a link only if it does;
                    // the menu is for any path that is there, and has "Open in" when it does.
                    let found = found.map(|(index, resolved)| {
                        let program = choice
                            .as_ref()
                            .filter(|choice| {
                                here && choice.takes(thing_of(&resolved.entry))
                                    && resolved.target.to_str().is_some()
                            })
                            .map(|choice| choice.name.clone());
                        (index, resolved, program)
                    });
                    match then {
                        Then::Hover => pane.view().settle_hover(
                            &hit,
                            found.filter(|(.., program)| program.is_some()).map(
                                |(index, resolved, program)| {
                                    move |query| Verified::found(query, index, resolved, program)
                                },
                            ),
                            None,
                        ),
                        Then::Menu(at) => pane.view().settle_menu(
                            &hit,
                            found.map(|(index, resolved, program)| {
                                move |query| Verified::found(query, index, resolved, program)
                            }),
                            at,
                        ),
                    }
                }
            });
        });
    }

    /// A verification's answer (`found` builds the link from the pending
    /// query): taken only if the pointer is still on the same query (the view's
    /// pending one) and the window is key; drawn with ⌘'s state **now**
    /// ([`hover_style`]). Nothing found removes a name kept shown while the
    /// query was in flight; `note` (a remote helper's failure) then goes to the
    /// label while ⌘ is down.
    fn settle_hover(
        &self,
        hit: &LinkHit,
        found: Option<impl FnOnce(LinkHit) -> Verified>,
        note: Option<String>,
    ) {
        let key = self.pane().is_some_and(|pane| pane.is_active());
        let command = command_down();
        let pending = {
            let mut state = self.link_state().borrow_mut();
            if !state.pending.as_ref().is_some_and(|p| same_link(p, hit)) {
                return;
            }
            let pending = state.pending.take();
            if found.is_none() {
                state.missing = pending;
                let shown = state.hover.take().is_some() || state.note;
                drop(state);
                if shown {
                    self.hide_hover();
                }
                if let Some(note) = note.filter(|_| key && command) {
                    self.show_note(&note);
                }
                return;
            }
            pending
        };
        match (pending, found) {
            (Some(query), Some(make)) if key && hover_style(&query, command).is_some() => {
                self.show_link(make(query), command);
            }
            _ => self.clear_link(),
        }
    }

    /// Writes a note in the pane's label in place of a link; a
    /// shown hover goes.
    fn show_note(&self, text: &str) {
        let shown = {
            let mut state = self.link_state().borrow_mut();
            state.note = true;
            state.hover.take().is_some()
        };
        if shown && let Some(session) = self.session() {
            session.set_link_hover(None);
        }
        if let Some(pane) = self.pane() {
            pane.set_link_target(Some(text));
        }
        if shown {
            self.sync_cursor_rects();
        }
    }

    /// Draws `link` underlined in `command`'s style ([`hover_style`]); with ⌘
    /// its cells are the hand cursor's and an OSC 8 target shows in the pane's
    /// label.
    fn show_link(&self, link: Verified, command: bool) {
        let (Some(session), Some(style)) = (self.session(), hover_style(&link.hit, command)) else {
            return;
        };
        session.set_link_hover(Some(link.hit.hover(style)));
        let label = (command && link.hit.kind == LinkKind::Osc8).then(|| link.hit.target.clone());
        {
            let mut state = self.link_state().borrow_mut();
            state.pending = None;
            state.hover = Some(link);
            state.command_hover = command;
            state.note = false;
        }
        if let Some(pane) = self.pane() {
            pane.set_link_target(label.as_deref());
        }
        self.sync_cursor_rects();
    }

    fn hide_hover(&self) {
        self.link_state().borrow_mut().note = false;
        if let Some(session) = self.session() {
            session.set_link_hover(None);
        }
        if let Some(pane) = self.pane() {
            pane.set_link_target(None);
        }
        self.sync_cursor_rects();
    }

    /// The hand cursor's rectangles over the shown link, in view points — only
    /// with ⌘ (the dashed ⌘-less hover is a hint, a click there selects).
    pub(crate) fn link_rects(&self) -> Vec<NSRect> {
        let state = self.link_state().borrow();
        let Some(shown) = state.hover.as_ref().filter(|_| state.command_hover) else {
            return Vec::new();
        };
        let (Some((metrics, _)), Some(window)) = (self.metrics(), self.window()) else {
            return Vec::new();
        };
        let scale = window.backingScaleFactor();
        // A dock link's rows are the input block's, from its drawn top
        // (`Origin::dock`, the geometry `window_point_dock` reads).
        let origin = if shown.hit.in_dock() {
            match self.origin().and_then(Origin::dock) {
                Some((top, _)) => top,
                None => return Vec::new(),
            }
        } else {
            self.origin().map_or(0.0, Origin::px)
        };
        span_rects_px(&shown.hit.spans, metrics, f64::from(origin))
            .into_iter()
            .map(|[x, y, width, height]| {
                NSRect::new(
                    NSPoint::new(x / scale, y / scale),
                    NSSize::new(width / scale, height / scale),
                )
            })
            .collect()
    }

    /// A left press: `Some` if it is a ⌘-press on the shown link's cells — the
    /// hover is locked for the release and the caller routes the gesture to the
    /// link (`Gesture::pressed_link`), calling neither the report nor the
    /// selection. The answer says whether the link can be dragged out to Finder:
    /// only a remote one (a local file is already in Finder).
    pub(crate) fn link_press(&self, event: &NSEvent) -> Option<bool> {
        if !pointer::link_command(event.modifierFlags()) {
            return None;
        }
        let at = self.link_cell(event.locationInWindow())?;
        let mut state = self.link_state().borrow_mut();
        let shown = state.hover.clone()?;
        if !on_link(&shown.hit, at) {
            return None;
        }
        let draggable = shown.remote.is_some();
        state.pressed = Some(shown);
        Some(draggable)
    }

    /// `Drag::Link`: the locked remote link becomes a file promise drag to Finder
    /// ([`crate::promise::begin_drag`]); the lock is taken — AppKit swallows the
    /// release once the drag session starts.
    pub(crate) fn link_drag(&self, event: &NSEvent) {
        let Some(pressed) = self.link_state().borrow_mut().pressed.take() else {
            return;
        };
        if let Some((path, entry)) = pressed.remote {
            crate::promise::begin_drag(self, event, path, &entry);
        }
    }

    /// `Release::Link`: opens the locked link if the pointer is still over its
    /// range (the macOS button rule — slide off to cancel) and this is the first
    /// click (a double click opens once). The hit test does not run again.
    pub(crate) fn link_release(&self, event: &NSEvent) {
        let Some(pressed) = self.link_state().borrow_mut().pressed.take() else {
            return;
        };
        if event.clickCount() != 1 {
            return;
        }
        let over = self
            .link_cell(event.locationInWindow())
            .is_some_and(|at| on_link(&pressed.hit, at));
        if over {
            self.open_link(&pressed);
        }
    }

    /// The click's action. A path, on this Mac or on a server, opens in the program the person
    /// chose ([`BateriView::open_in_program`]); any other link is the policy's
    /// ([`links::action`], the policy).
    fn open_link(&self, link: &Verified) {
        // A path, here or on a server, opens in the program the person chose, and nowhere else.
        if link.resolved.is_some() || link.remote.is_some() {
            self.open_in_program(link);
            return;
        }
        match links::action(&link.hit.target, &link.hit.kind) {
            Some(LinkAction::OpenUrl(url)) => self.open_web_address(&url),
            Some(LinkAction::Confirm(target)) => self.confirm_open(target),
            Some(LinkAction::Swallow) | None => {}
        }
    }

    /// A web address clicked: the owner of the pane decides where it opens (`[apps] open_links_with`:
    /// beside the terminal, in the program the person chose, or the system's browser —
    /// [`bt_shell_common::web_links::route`]); a pane with no owner, and every other address (`ftp`,
    /// `mailto`), goes to the application the system has for it.
    pub(crate) fn open_web_address(&self, url: &str) {
        if links::is_web_address(url)
            && let Some(pane) = self.pane()
            && pane.open_web_address(url)
        {
            return;
        }
        open_url(url);
    }

    /// Opens the path of `link` in the program the check found for it, in a floating pane
    /// ([`crate::pane::TerminalPane::open_program`]). A path that program does not take, or that
    /// no program was found for (the menu has no "Open in" for it), opens nothing.
    fn open_in_program(&self, link: &Verified) {
        let (Some(name), Some(pane)) = (link.program.clone(), self.pane()) else {
            return;
        };
        let line = match link.hit.kind {
            LinkKind::Path { line, .. } => line,
            LinkKind::Url | LinkKind::Osc8 => None,
        };
        let (path, thing, server) = if let Some((path, entry)) = &link.remote {
            (path.clone(), remote_thing(*entry), true)
        } else if let Some(resolved) = &link.resolved {
            // What was judged is what is opened: the object the path names, not the symlink.
            let Some(path) = resolved.target.to_str() else {
                return;
            };
            (path.to_owned(), thing_of(&resolved.entry), false)
        } else {
            return;
        };
        // A hover or a menu can be older than the setting: what opens is what it names now, and
        // takes what the path is.
        if !pane
            .open_choice(server)
            .is_some_and(|choice| choice.name == name && choice.takes(thing))
        {
            return;
        }
        pane.open_program(OpenProgram {
            name,
            target: OpenTarget::Path { thing, path, line },
            server,
        });
    }

    /// Opens the path a page of the pane was asked for by the person, in the program a click on it
    /// in the terminal opens ([`BateriView::open_in_program`]), on the machine the page's program
    /// runs on: this Mac, where what the path names is looked at first and opened as what it is
    /// (off the main queue, a disk can hang), or the server whose terminal the pane shows, where
    /// the page's word is taken for it. What is not there, or no program takes, beeps.
    pub(crate) fn open_path(&self, path: String, thing: Thing, line: Option<u32>) {
        let Some(pane) = self.pane() else {
            return;
        };
        let server = match pane.machine() {
            PaneMachine::Here => false,
            PaneMachine::Server(_) => true,
            PaneMachine::Elsewhere => return sheets::beep(),
        };
        let Some(choice) = pane.open_choice(server) else {
            return sheets::beep();
        };
        if server {
            open_chosen(&pane, &choice, thing, path, line, true);
            return;
        }
        let (id, lookup) = (pane.id(), pane.lookup());
        let mut state = self.link_state().borrow_mut();
        state.queue().exec_async(move || {
            let found = stat(Path::new(&path))
                .and_then(|(entry, target)| Some((thing_of(&entry), target.to_str()?.to_owned())))
                .filter(|_| choice.is_here());
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                let Some(pane) = lookup(mtm, id) else {
                    return;
                };
                match found {
                    Some((thing, path)) => open_chosen(&pane, &choice, thing, path, line, false),
                    None => sheets::beep(),
                }
            });
        });
    }

    /// The link's part of the terminal's context menu ([`BateriView::context_menu`]): a
    /// link under `in_window` puts its items at the head of the menu popped at `point`
    /// (view points). No ⌘ needed. A link the hover already verified pops at once; a path
    /// candidate is `stat`ed on the background queue first and pops on its return
    /// ([`BateriView::settle_menu`]), or without the link's items once [`MENU_WAIT`] has
    /// passed ([`BateriView::wait_for_menu`]). `false` when there is no link there — the
    /// caller pops the menu without link items.
    pub(crate) fn link_menu(&self, in_window: NSPoint, point: NSPoint) -> bool {
        let (Some(at), Some(session)) = (self.link_cell(in_window), self.session()) else {
            return false;
        };
        let Some(hit) = session.link_at(at.point()) else {
            return false;
        };
        let reuse = {
            let state = self.link_state().borrow();
            state
                .hover
                .as_ref()
                .filter(|shown| same_link(&shown.query, &hit))
                // The setting may have changed under a shown path: it is verified again then.
                .filter(|shown| self.program_stands(shown))
                .map(|shown| shown.refresh(hit.clone()))
        };
        if let Some(link) = reuse {
            self.pop_link_menu(link, point);
            return true;
        }
        match self.check(&hit) {
            Check::None => self.pop_link_menu(Verified::plain(hit), point),
            check @ (Check::Local(..) | Check::Remote(..)) => {
                self.link_state().borrow_mut().menu_pending = Some(hit.clone());
                self.wait_for_menu(hit.clone(), point);
                self.verify(check, hit, Then::Menu(point));
            }
            // A relative name without the folder it is in, or a path gone from the link: the
            // menu has no link items.
            Check::CwdUnknown | Check::Gone => return false,
        }
        true
    }

    /// A press forgets the menu still waiting for its `stat` — it would pop
    /// after the user moved on.
    pub(crate) fn forget_link_menu(&self) {
        self.link_state().borrow_mut().menu_pending = None;
    }

    /// The menu waits for a path's verification no longer than [`MENU_WAIT`]: past it the menu
    /// pops without the link's items ([`BateriView::settle_menu`] with nothing found) if the
    /// answer is still out. A `stat` hanging on a network disk, or a server whose helper takes
    /// seconds to connect, must not keep Copy and Paste away. The answer arriving later finds
    /// nothing pending and pops nothing; one arriving first takes the pending candidate, and
    /// this finds nothing.
    fn wait_for_menu(&self, hit: LinkHit, at: NSPoint) {
        let Some(pane) = self.pane() else {
            return;
        };
        let (id, lookup) = (pane.id(), pane.lookup());
        let Ok(when) = DispatchTime::try_from(MENU_WAIT) else {
            return;
        };
        // The error arm is not represented today (the uploader's linger has the same); if it
        // drops, the menu waits for the answer as it did before the wait was bounded.
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.view()
                    .settle_menu(&hit, None::<fn(LinkHit) -> Verified>, at);
            }
        });
    }

    /// The right click's verification came back, or [`MENU_WAIT`] passed first: the menu pops at
    /// the click's point if this is still the waited-for candidate — with the link's items if the
    /// path exists, without them if it does not or the answer is not back yet.
    ///
    /// Whether the window is key is not asked: a right click on a window in the background opens
    /// the menu there too, and the candidate is forgotten when the user moves on — a press, the
    /// window resigning key, the pane leaving the screen ([`BateriView::clear_link`]).
    fn settle_menu(
        &self,
        hit: &LinkHit,
        found: Option<impl FnOnce(LinkHit) -> Verified>,
        at: NSPoint,
    ) {
        let pending = {
            let mut state = self.link_state().borrow_mut();
            if !state
                .menu_pending
                .as_ref()
                .is_some_and(|p| same_link(p, hit))
            {
                return;
            }
            state.menu_pending.take()
        };
        match (pending, found) {
            (Some(query), Some(make)) => self.pop_link_menu(make(query), at),
            (Some(_), None) => self.pop_menu(None, &[], at),
            (None, _) => {}
        }
    }

    /// The context menu at `at` (view points), headed by the link's items: on a path that exists
    /// "Open", "Reveal in Finder", "Copy Path", on any other link "Open Link", "Copy Link". A
    /// link the policy has nothing for (`bateri://`) has no items of its own.
    fn pop_link_menu(&self, link: Verified, at: NSPoint) {
        let open_in = link
            .program
            .as_ref()
            .map(|name| NSString::from_str(&format!("Open in {name}")));
        if link.remote.is_some() {
            let mut items: Vec<(&NSString, objc2::runtime::Sel, bool)> = Vec::new();
            if let Some(title) = &open_in {
                items.push((title, sel!(openLinkFromMenu:), true));
            }
            items.extend([
                (
                    ns_string!("Download to Downloads"),
                    sel!(downloadLinkFromMenu:),
                    true,
                ),
                (
                    ns_string!("Download To…"),
                    sel!(downloadLinkToFromMenu:),
                    true,
                ),
                (ns_string!("Copy Path"), sel!(copyLinkFromMenu:), true),
                (
                    ns_string!("Copy as scp Path"),
                    sel!(copyScpPathFromMenu:),
                    true,
                ),
            ]);
            self.pop_menu(Some(link), &items, at);
            return;
        }
        // A path (found on this Mac) has its own items; any other link has the policy's.
        if link.resolved.is_none()
            && matches!(
                links::action(&link.hit.target, &link.hit.kind),
                None | Some(LinkAction::Swallow)
            )
        {
            self.pop_menu(None, &[], at);
            return;
        }
        let items: Vec<(&NSString, objc2::runtime::Sel, bool)> = if link.resolved.is_some() {
            let mut items = Vec::new();
            if let Some(title) = &open_in {
                items.push((&**title, sel!(openLinkFromMenu:), true));
            }
            items.extend([
                (
                    ns_string!("Reveal in Finder"),
                    sel!(revealLinkFromMenu:),
                    true,
                ),
                (ns_string!("Copy Path"), sel!(copyLinkFromMenu:), true),
            ]);
            items
        } else if links::is_web_address(&link.hit.target) {
            // Whatever `open_links_with` says, the person's own browser is one item away.
            vec![
                (ns_string!("Open Link"), sel!(openLinkFromMenu:), true),
                (
                    ns_string!("Open in Your Browser"),
                    sel!(openInYourBrowserFromMenu:),
                    true,
                ),
                (ns_string!("Copy Link"), sel!(copyLinkFromMenu:), true),
            ]
        } else {
            vec![
                (ns_string!("Open Link"), sel!(openLinkFromMenu:), true),
                (ns_string!("Copy Link"), sel!(copyLinkFromMenu:), true),
            ]
        };
        self.pop_menu(Some(link), &items, at);
    }

    /// Pops the terminal's context menu at `at` (view points): the `(title, action, enabled)`
    /// items acting on `link`, a separator, then the edit items
    /// ([`BateriView::add_edit_items`]). With no link and no items it is the edit items alone.
    /// Items are enabled by hand (`autoenablesItems` off): a targeted item would otherwise
    /// always be enabled.
    pub(crate) fn pop_menu(
        &self,
        link: Option<Verified>,
        items: &[(&NSString, objc2::runtime::Sel, bool)],
        at: NSPoint,
    ) {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        for &(title, action, enabled) in items {
            menu.addItem(&self.menu_item(title, action, enabled));
        }
        if !items.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        self.add_edit_items(&menu);
        // Without a link the slot is emptied: an item of an earlier menu finds nothing.
        self.link_state().borrow_mut().menu = link;
        menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(self));
    }

    /// "Open" / "Open Link": the click's own path ([`BateriView::open_link`]) —
    /// the menu does not skip the policy, an uncommon scheme asks here too.
    pub(crate) fn menu_open_link(&self) {
        let link = self.link_state().borrow_mut().menu.take();
        if let Some(link) = link {
            self.open_link(&link);
        }
    }

    /// "Open in Your Browser": the system's browser, whatever `open_links_with` says and wherever
    /// the terminal is. The address is the one the policy opens ([`links::action`]); a
    /// link the policy has nothing for opens nothing here either.
    pub(crate) fn menu_open_in_your_browser(&self) {
        let link = self.link_state().borrow_mut().menu.take();
        if let Some(link) = link
            && let Some(LinkAction::OpenUrl(url)) = links::action(&link.hit.target, &link.hit.kind)
        {
            open_url(&url);
        }
    }

    /// "Reveal in Finder": always safe, whatever the file is.
    pub(crate) fn menu_reveal_link(&self) {
        let link = self.link_state().borrow_mut().menu.take();
        if let Some(Resolved { path, .. }) = link.and_then(|link| link.resolved) {
            NSWorkspace::sharedWorkspace()
                .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[file_url(&path)]));
        }
    }

    /// "Copy Path" (the resolved absolute path, a remote one's on the remote
    /// disk) / "Copy Link" (the target).
    pub(crate) fn menu_copy_link(&self) {
        let link = self.link_state().borrow_mut().menu.take();
        let text = link.map(|link| match (link.resolved, link.remote) {
            (Some(Resolved { path, .. }), _) => path.to_string_lossy().into_owned(),
            (None, Some((path, _))) => path,
            (None, None) => link.hit.target,
        });
        clipboard::copy(&NSPasteboard::generalPasteboard(), text);
    }

    /// "Copy as scp Path": `-P 2222 deploy@prod:/var/log/x` from the
    /// remote session's argv ([`remote_files::scp_path`]).
    pub(crate) fn menu_copy_scp_path(&self) {
        let link = self.link_state().borrow_mut().menu.take();
        let target = self
            .pane()
            .and_then(|pane| pane.server_target())
            .map(|(_, target, _)| target);
        let text = match (link.and_then(|link| link.remote), target) {
            (Some((path, _)), Some(target)) => Some(remote_files::scp_path(&target, &path)),
            _ => None,
        };
        if text.is_some() {
            clipboard::copy(&NSPasteboard::generalPasteboard(), text);
        }
    }

    /// "Download to Downloads" (`choose` false: `[remote] download_dir`) and
    /// "Download To…" (`choose`: a folder picked in an open panel sheet) — the
    /// pane's download takes it from there ([`crate::pane::TerminalPane::download_remote`]).
    pub(crate) fn menu_download(&self, choose: bool) {
        let link = self.link_state().borrow_mut().menu.take();
        let (Some((path, _)), Some(pane)) = (link.and_then(|link| link.remote), self.pane()) else {
            return;
        };
        if !choose {
            pane.download_remote(path, None);
            return;
        }
        let Some(seat) = sheets::seat(Asker::Pane(&pane)).filter(|seat| !seat.is_taken()) else {
            return;
        };
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setAllowsMultipleSelection(false);
        panel.setCanCreateDirectories(true);
        panel.setPrompt(Some(ns_string!("Download")));
        // The pane by id: the panel's block must not pin the pane.
        let (id, lookup) = (pane.id(), pane.lookup());
        let chosen = panel.clone();
        let answered = RcBlock::new(move |response: NSModalResponse| {
            if response != NSModalResponseOK {
                return;
            }
            let folder = chosen
                .URLs()
                .firstObject()
                .and_then(|url| url.path())
                .map(|path| std::path::PathBuf::from(path.to_string()));
            // audit: the panel's completion block runs on AppKit's main thread.
            let mtm = MainThreadMarker::new().expect("the panel block is on the main thread");
            if let (Some(folder), Some(pane)) = (folder, lookup(mtm, id)) {
                pane.download_remote(path.clone(), Some(folder));
            }
        });
        seat.begin_panel(&panel, &answered);
    }

    /// The sheet for an OSC 8 link with an uncommon scheme: the whole target,
    /// "Cancel" (the default — Return — and Esc) and "Open". Dropped if the window
    /// already has a sheet (two sheets cannot open on top of each other).
    ///
    /// Esc by hand, for the reason `uploader`'s stop question gives: the first
    /// button carries Return and a button has one key equivalent.
    fn confirm_open(&self, target: String) {
        let Some(pane) = self.pane() else {
            return;
        };
        let Some(seat) = sheets::seat(Asker::Pane(&pane)) else {
            return;
        };
        if seat.is_taken() {
            return;
        }
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(ns_string!("Open this link?"));
        alert.setInformativeText(&NSString::from_str(&target));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        alert.addButtonWithTitle(ns_string!("Open"));
        let monitor: Rc<Cell<Option<Retained<AnyObject>>>> = Rc::default();
        let sheet_window = alert.window();
        // The pane by id, not the window: a monitor that outlived its sheet must
        // not pin the window (`uploader`'s precedent).
        let (id, lookup) = (pane.id(), pane.lookup());
        let installed = add_key_monitor(move |event| {
            if event.keyCode() != ESCAPE {
                return false;
            }
            // audit: the local event monitor runs on the main thread.
            let mtm = MainThreadMarker::new().expect("the event monitor is on the main thread");
            let on_sheet = event
                .window(mtm)
                .is_some_and(|window| Retained::as_ptr(&window) == Retained::as_ptr(&sheet_window));
            if on_sheet
                && let Some(seat) =
                    lookup(mtm, id).and_then(|pane| sheets::seat(Asker::Pane(&pane)))
            {
                seat.end(&sheet_window, objc2_app_kit::NSAlertFirstButtonReturn);
            }
            on_sheet
        });
        monitor.set(installed);
        let slot = Rc::clone(&monitor);
        let answered = RcBlock::new(move |response: NSModalResponse| {
            remove_monitor(slot.take());
            if response == NSAlertSecondButtonReturn {
                open_url(&target);
            }
        });
        seat.begin(&alert, &answered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_gpu::CellMetrics;

    /// A 10×20 px cell with an 8 px left padding.
    fn metrics() -> CellMetrics {
        CellMetrics::new(10, 20, 15, 8, 1, 1.0).expect("non-zero cell")
    }

    /// What the click's rule asks of a path is a file or a folder, on this Mac and on a server;
    /// a package, an alias and a script are no more than that.
    #[test]
    fn a_path_is_a_file_or_a_folder_to_the_rule_of_the_click() {
        assert_eq!(thing_of(&Entry::Dir), Thing::Folder);
        assert_eq!(thing_of(&Entry::File { executable: false }), Thing::File);
        assert_eq!(thing_of(&Entry::File { executable: true }), Thing::File);
        let file = RemoteEntry::File {
            size: None,
            mtime: None,
            executable: true,
        };
        assert_eq!(remote_thing(file), Thing::File);
    }

    /// The click is the person's own act, not an agent's command: what it opens and where is
    /// decided from the setting, the followed programs and the machine, and no word of
    /// `[commands] level` is in the code that does it (the level is the agents' and the
    /// programs' own commands). A server at `off` says nothing of what it has, which leaves no
    /// link there; that is the machine's silence, not a check of the level.
    /// The text of the method that starts at `marker` (an indented `fn`), to the closing brace
    /// that is indented as the `fn` is.
    fn method<'a>(source: &'a str, marker: &str) -> &'a str {
        let from = source
            .find(marker)
            .unwrap_or_else(|| panic!("`{marker}` is in the source"));
        let rest = &source[from..];
        let end = rest.find("\n    }\n").map_or(rest.len(), |at| at + 6);
        &rest[..end]
    }

    /// Where a machine has the links to its programs is one place (`open_with::bin_here`, under
    /// the home folder, where the installer puts them): the folder this copy keeps what it
    /// follows in has no `bin`, and a link looked for there is never found — which a test that
    /// builds the path itself cannot tell.
    #[test]
    fn the_link_to_a_program_is_looked_for_where_the_installer_puts_it() {
        let hyperlink = include_str!("hyperlink.rs");
        let app = include_str!("app.rs");
        let start = method(app, "    pub(crate) fn open_program(");
        for (name, code, asks) in [
            (
                "verify_paths",
                method(hyperlink, "    fn verify_paths("),
                "Choice::is_here",
            ),
            (
                "open_path",
                method(hyperlink, "    pub(crate) fn open_path("),
                "choice.is_here()",
            ),
            ("open_program", start, "bin_here("),
        ] {
            assert!(code.contains(asks), "{name} does not use `{asks}`");
            assert!(
                !code.contains("apps_root()") && !code.contains("join(\"bin\")"),
                "{name} looks for the link in the store of what is followed"
            );
        }
    }

    #[test]
    fn the_click_asks_no_command_level() {
        // The code of the gate: the whole of the two files that are only the click, and the
        // methods of the application and the pane that find the program and start it.
        let mut parts: Vec<(String, &str)> = Vec::new();
        for (name, source) in [
            ("hyperlink.rs", include_str!("hyperlink.rs")),
            (
                "open_with.rs",
                include_str!("../../bt-shell-common/src/open_with.rs"),
            ),
        ] {
            // Everything before this test module is the code.
            parts.push((
                name.to_owned(),
                source.split("#[cfg(test)]").next().unwrap_or(source),
            ));
        }
        for (name, source, markers) in [
            (
                "app.rs",
                include_str!("app.rs"),
                [
                    "    fn openers(",
                    "    pub(crate) fn open_choice(",
                    "    pub(crate) fn open_program(",
                ]
                .as_slice(),
            ),
            (
                "pane.rs",
                include_str!("pane.rs"),
                [
                    "    pub(crate) fn open_choice(",
                    "    pub(crate) fn open_program(",
                ]
                .as_slice(),
            ),
        ] {
            for marker in markers {
                parts.push((format!("{name} {}", marker.trim()), method(source, marker)));
            }
        }
        for (name, code) in parts {
            for word in ["CommandLevel", "commands_level", "command_level"] {
                assert!(!code.contains(word), "{name} reads `{word}`");
            }
        }
    }

    #[test]
    fn the_link_cell_is_signed_above_the_origin_and_rejects_the_dock_and_the_padding() {
        let m = metrics();
        // Origin 100 px, scale 1: row 0 starts at y = 100.
        let at = |x: f64, y: f64| link_cell_at((x, y), m, 100.0, 1.0, 80, 24);
        assert_eq!(at(8.0, 100.0), Some((0, 0)));
        assert_eq!(at(27.9, 139.9), Some((1, 1)));
        // Above the origin: the fill band's rows, `-1` the bottom one (floor, not ceiling).
        assert_eq!(at(18.0, 99.0), Some((-1, 1)));
        assert_eq!(at(18.0, 80.0), Some((-1, 1)));
        assert_eq!(at(18.0, 79.0), Some((-2, 1)));
        // The left padding, past the last column and below the grid (the dock).
        assert_eq!(at(7.0, 110.0), None);
        assert_eq!(at(8.0 + 800.0, 110.0), None);
        assert_eq!(at(8.0, 100.0 + 24.0 * 20.0), None);
        // Retina: points go up to pixels first.
        assert_eq!(
            link_cell_at((9.0, 60.0), m, 100.0, 2.0, 80, 24),
            Some((1, 1))
        );
    }

    #[test]
    fn the_hand_rects_are_the_inverse_of_the_link_cell() {
        let m = metrics();
        let spans = [
            LinkSpan {
                row: -1,
                first: 3,
                last: 79,
            },
            LinkSpan {
                row: 0,
                first: 0,
                last: 4,
            },
        ];
        let rects = span_rects_px(&spans, m, 100.0);
        assert_eq!(rects[0], [38.0, 80.0, 770.0, 20.0]);
        assert_eq!(rects[1], [8.0, 100.0, 50.0, 20.0]);
        for (span, [x, y, w, h]) in spans.iter().zip(&rects) {
            // The rectangle's corners fall in the span's first and last cells.
            let first = link_cell_at((*x, *y), m, 100.0, 1.0, 80, 24);
            let last = link_cell_at((x + w - 0.5, y + h - 0.5), m, 100.0, 1.0, 80, 24);
            assert_eq!(first, Some((span.row, span.first)));
            assert_eq!(last, Some((span.row, span.last)));
        }
        assert!(spans_contain(&spans, false, LinkCell::Screen(0, 4)));
        assert!(!spans_contain(&spans, false, LinkCell::Screen(0, 5)));
        assert!(!spans_contain(&spans, false, LinkCell::Screen(-1, 2)));
        // A dock row 0 is not the screen's row 0, and the reverse.
        assert!(!spans_contain(&spans, false, LinkCell::Dock(0, 4)));
        assert!(spans_contain(&spans, true, LinkCell::Dock(0, 4)));
        assert!(!spans_contain(&spans, true, LinkCell::Screen(0, 4)));
    }

    #[test]
    fn a_round_corner_moves_the_link_cells_with_the_drawing() {
        // The margin beside a 20.5 pt corner is 13 px, not the 8 px gutter:
        // the cell drawn at column 0 starts there, and the hand covers it.
        let m = metrics().with_corners(20.5, 0.0);
        assert_eq!(m.side_left_px(), 13);
        let at = |x: f64, y: f64| link_cell_at((x, y), m, 100.0, 1.0, 80, 24);
        assert_eq!(at(12.9, 110.0), None, "the margin is outside the grid");
        assert_eq!(at(13.0, 110.0), Some((0, 0)));
        let span = LinkSpan {
            row: 0,
            first: 2,
            last: 4,
        };
        let [rect] = span_rects_px(&[span], m, 100.0)[..] else {
            panic!("one span, one rectangle");
        };
        assert_eq!(rect, [33.0, 100.0, 30.0, 20.0]);
        assert_eq!(at(rect[0], rect[1]), Some((0, 2)));
        assert_eq!(at(rect[0] + rect[2] - 0.5, rect[1]), Some((0, 4)));
    }

    /// The click's check and Show Folder in Finder on a real disk — the background `stat`, then
    /// what the path is — for links whose own names lie: the object a link names is the one that
    /// is judged and opened, and a package is never opened from a folder that was named by a
    /// link to it.
    #[test]
    fn a_symlink_is_judged_by_what_it_points_to_not_by_its_own_name() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("bt-hyperlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let calculator = Path::new("/System/Applications/Calculator.app");
        symlink(calculator, dir.join("docs")).expect("link to an app");
        std::fs::write(dir.join("payload.terminal"), "x").expect("write payload");
        std::fs::set_permissions(
            dir.join("payload.terminal"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        symlink("payload.terminal", dir.join("README.txt")).expect("txt-named link");
        std::fs::write(dir.join("real.md"), "# x").expect("write doc");
        symlink("real.md", dir.join("latest.txt")).expect("link to a doc");
        std::fs::create_dir_all(dir.join("v2")).expect("folder");
        symlink("v2", dir.join("current")).expect("link to a folder");
        let real = |name: &str| std::fs::canonicalize(dir.join(name)).expect("canonical");
        let resolve = |name: &str| links::resolve(Path::new(name), Some(&dir), None, stat);
        // The path stays the link the text names; what it is and what is opened are the
        // object it points to.
        let docs = resolve("docs").expect("a link to an app");
        assert_eq!(
            (docs.path.clone(), docs.entry),
            (dir.join("docs"), Entry::Dir)
        );
        assert_eq!(docs.target, std::fs::canonicalize(calculator).expect("app"));
        let readme = resolve("README.txt").expect("a link to a file");
        assert_eq!(readme.entry, Entry::File { executable: false });
        assert_eq!(readme.target, real("payload.terminal"));
        assert_eq!(
            resolve("latest.txt").map(|resolved| resolved.target),
            Some(real("real.md"))
        );
        let current = resolve("current").expect("a link to a folder");
        assert_eq!((current.entry, current.target), (Entry::Dir, real("v2")));
        assert!(resolve("nope").is_none());
        // Shell ▸ Show Folder in Finder and the palette's ⌘⏎ take care with a folder that is an
        // application (OSC 7 can name one): it is revealed, never opened.
        assert_eq!(
            folder_action(&dir.join("docs")),
            Some(Show::Reveal(dir.join("docs")))
        );
        assert_eq!(
            folder_action(calculator),
            Some(Show::Reveal(calculator.to_path_buf()))
        );
        assert_eq!(
            folder_action(&dir.join("current")),
            Some(Show::Open(real("v2")))
        );
        assert_eq!(folder_action(&dir.join("real.md")), None);
        assert_eq!(folder_action(&dir.join("nope")), None);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The same for **Finder aliases** — regular files `canonicalize` does not follow, which a
    /// plain `tar` or a DMG delivers unquarantined: `notes.md` that is an alias to an app is a
    /// folder to the click, and Show Folder reveals it instead of opening it.
    #[test]
    fn a_finder_alias_is_judged_by_what_it_names_not_by_its_own_name() {
        use objc2_foundation::NSURLBookmarkCreationOptions;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bt-hyperlink-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        // What Finder's Make Alias writes: a bookmark file with the alias flag.
        let alias = |target: &Path, name: &str| {
            let target = NSURL::from_file_path(target).expect("target URL");
            let data = target
                .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                    NSURLBookmarkCreationOptions::SuitableForBookmarkFile,
                    None,
                    None,
                )
                .expect("bookmark");
            let file = NSURL::from_file_path(dir.join(name)).expect("alias URL");
            NSURL::writeBookmarkData_toURL_options_error(&data, &file, 0).expect("write alias");
        };
        let calculator = Path::new("/System/Applications/Calculator.app");
        alias(calculator, "notes.md");
        alias(&dir.join("notes.md"), "chain.md");
        std::fs::write(dir.join("payload.terminal"), "x").expect("write payload");
        std::fs::set_permissions(
            dir.join("payload.terminal"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        alias(&dir.join("payload.terminal"), "README.txt");
        std::fs::write(dir.join("real.md"), "# x").expect("write doc");
        alias(&dir.join("real.md"), "latest.txt");
        std::fs::create_dir_all(dir.join("v2")).expect("folder");
        alias(&dir.join("v2"), "current");
        std::fs::write(dir.join("gone.md"), "x").expect("write doc");
        alias(&dir.join("gone.md"), "dangling.md");
        std::fs::remove_file(dir.join("gone.md")).expect("remove target");
        // The hole: to the portable `stat` an alias to an app is a plain `.md` file.
        assert_eq!(
            links::stat(&dir.join("notes.md")).map(|(entry, _)| entry),
            Some(links::Entry::File { executable: false })
        );
        let real = |name: &str| std::fs::canonicalize(dir.join(name)).expect("canonical");
        let resolve = |name: &str| links::resolve(Path::new(name), Some(&dir), None, stat);
        // An alias to an application, directly or through another alias, is the application.
        for name in ["notes.md", "chain.md"] {
            let resolved = resolve(name).expect(name);
            assert_eq!(
                (resolved.path, resolved.entry),
                (dir.join(name), Entry::Dir)
            );
            assert_eq!(
                resolved.target,
                std::fs::canonicalize(calculator).expect("app"),
                "{name}"
            );
        }
        // A text name over a `.terminal` is that file.
        assert_eq!(
            resolve("README.txt").map(|resolved| resolved.target),
            Some(real("payload.terminal"))
        );
        // An alias to a real document or folder is what it names.
        assert_eq!(
            resolve("latest.txt").map(|resolved| resolved.target),
            Some(real("real.md"))
        );
        let current = resolve("current").expect("an alias to a folder");
        assert_eq!((current.entry, current.target), (Entry::Dir, real("v2")));
        // An alias that does not resolve is no link at all.
        assert!(resolve("dangling.md").is_none());
        // Show Folder in Finder: an alias to an app is revealed, one to a folder opens it.
        assert_eq!(
            folder_action(&dir.join("notes.md")),
            Some(Show::Reveal(dir.join("notes.md")))
        );
        assert_eq!(
            folder_action(&dir.join("current")),
            Some(Show::Open(real("v2")))
        );
        assert_eq!(folder_action(&dir.join("dangling.md")), None);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
