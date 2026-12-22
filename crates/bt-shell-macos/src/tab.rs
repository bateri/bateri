//! Terminal tab: one splits container (`split_view::SplitView`) with its
//! panes (`pane::TerminalPane`) and what a window carries **once per tab** —
//! the focused pane and the pane side of the focus watch, the dim veil, split
//! navigation, resizing, equalizing and zoom, adding and closing panes, the
//! title's read and the remote mark, the saved form, the panes' share of
//! the theme, the top edge and the host marks, and where its questions sit
//! while they are up (its sheet owner, `sheets`).
//!
//! **The boundary with the window.** The window (`window::TerminalWindow`)
//! is the `NSWindow` and its delegate: chrome, the tab bar, the title it
//! writes, the order and selection of its tabs, the close question and its
//! scope, and the menu actions — the responder chain reaches the window's
//! delegate, never a tab, so the selectors stay there and call the tab. A
//! window carries one or more tabs; only the selected one's container is
//! shown, the others stay in the hierarchy hidden — so a background tab's
//! panes draw nothing and ask nothing on screen ([`TerminalTab::leave_screen`],
//! [`TerminalTab::shown`]).
//!
//! **A tab has no outward identity.** `bt_core::PaneUuid` (`TERM_SESSION_ID`,
//! `bateri://tab/<id>` — the path says `tab`, the identity is a pane's) names
//! one pane, and a tab holds several: a lookup by `PaneUuid` finds a pane and
//! the tab around it, never "the tab". The tab's own id is the in-process
//! number, which never leaves the process.
//!
//! **Upward by id, never by reference.** The panes' events reach the tab by
//! its id ([`TabHost`]) and the tab reaches its window by the window's id:
//! the window holds the tab strongly and the tab holds the panes, so a back
//! reference either way would be a cycle. The AppKit facts the tab needs —
//! the first responder, the occlusion state — come from its container's own
//! `window()`. A pane that moves to another tab is given the new tab's id
//! ([`PaneHost::rehomed`]); without it its events would go on reaching the tab
//! it left.
//!
//! **The focused pane** is the pane of the window's first responder
//! ([`TerminalTab::focused_pane`]): the title, the server, upload percentage and
//! the inheritance of a new tab or split come from it. ⌘W closes it,
//! and in the last pane the tab. Its card's frame is the stronger one — the
//! other panes sit under the dim veil only with `dim_unfocused_splits`
//! ([`TerminalTab::refresh_look`]). Split, navigation, resizing, equalizing
//! and pane closing drop the zoom (⌥⌘.) — resizing and equalizing because the
//! user asked for a layout change, and silently changing a hidden layout
//! would be an invisible effect.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use bt_core::{ContentEdge, HostMark, MarkSubject, ProgramState, Settings, Theme};
use bt_shell_common::floating::{Focus, Gone, Layers};
use bt_shell_common::kablo::service::KeptFrom;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSResponder, NSView, NSWindow, NSWindowOcclusionState};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};

use crate::agent;
use crate::app;
use crate::embed;
use crate::ids::Kind as IdKind;
use crate::launch::Closing;
use crate::moves::Move;
use crate::notices::Source;
use crate::pane::{PaneHost, TerminalPane};
use crate::pencere_view::face::FaceId;
use crate::program::identity::Kind;
use crate::program::reply;
use crate::restore::SavedTab;
use crate::sheets;
use crate::split::{Axis, Direction, Placement, Tree};
use crate::split_view::SplitView;
use crate::tab_bar::{AgentLine, AgentTone, Emblem, HeadLook, Upload};
use crate::tabs::{
    self, Card, CardCommand, CardPane, Filled, Finish, Indicator, PaneWork, Signals, Tally, Unseen,
    Work,
};
use crate::upload;
use crate::uploader;
use crate::window::{TerminalWindow, initial_rect};
use crate::zoom_motion::Way;

/// The owner handle the tab gives its panes ([`PaneHost`]).
///
/// **It finds the tab by id**, does not hold it by reference: the tab holds
/// the pane strongly (its container), a back reference would be a cycle. The
/// id is known before the tab is born (`AppDelegate::open_window`'s counter
/// draws first), so the handle can go into the birth package — there is no
/// slot set up afterwards. If the tab's window left the list the event is
/// dropped.
pub(crate) struct TabHost {
    /// The tab the pane is in; it changes when the pane is moved to another
    /// ([`PaneHost::rehomed`]).
    tab: Cell<u64>,
}

impl TabHost {
    pub(crate) fn new(tab: u64) -> Self {
        Self {
            tab: Cell::new(tab),
        }
    }

    /// We are on the main thread: all of `PaneHost`'s calls come from the
    /// pane, on the main thread.
    fn mtm() -> MainThreadMarker {
        // audit: `PaneHost` is called only on the main thread (the trait's doc).
        MainThreadMarker::new().expect("PaneHost is called on the main thread")
    }

    fn tab(&self) -> Option<Retained<TerminalTab>> {
        app::delegate(Self::mtm())?.tab(self.tab.get())
    }

    /// What a server card's choice comes to in the window the pane's tab is in: the palette's
    /// own executors (`AppDelegate::palette_go`), so the card and ⌘P open a terminal in one way.
    fn go(&self, go: bt_shell_common::palette::Go) {
        let Some(app) = app::delegate(Self::mtm()) else {
            return;
        };
        if let Some(window) = self.tab().and_then(|tab| tab.window()) {
            app.palette_go(window.id(), go);
        }
    }
}

impl PaneHost for TabHost {
    fn feel(&self) -> Option<Rc<crate::feel::Feel>> {
        Some(app::delegate(Self::mtm())?.feel())
    }

    fn title_changed(&self, pane: u64) {
        // The title is from the focused pane; a background pane's news does
        // the same read and rewrites the unchanged title — cheap and branchless.
        if let Some(tab) = self.tab() {
            tab.refresh_title();
            // The news also says a directory moved: a layout edge, and a place for the
            // palette's folders and servers to remember.
            tab.layout_changed();
            if let Some(app) = app::delegate(Self::mtm())
                && let Some(pane) = tab.panes().into_iter().find(|p| p.id() == pane)
            {
                app.note_places_of(&pane);
            }
        }
    }

    fn card_put(&self, _pane: u64) {
        // The card is a view of the container, on top of it until the container puts it in order:
        // under the grips and the capsules, over the floating panes. At once when the container's
        // lists are free, so that not a frame is drawn with the card over a grip; when a layout or
        // a close holds some (it raised the card from inside), on the next turn of the loop.
        let Some(tab) = self.tab() else {
            return;
        };
        if tab.container().restack_if_free() {
            return;
        }
        let id = self.tab.get();
        dispatch2::DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = objc2::MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = app::delegate(mtm)
                && let Some(tab) = app.tab(id)
            {
                tab.container().restack();
            }
        });
    }

    fn view_notice_wanted(&self, pane: u64, card: bt_shell_common::apps::card::Card) {
        crate::apps_card::notice::want(pane, crate::apps_card::notice::Kind::View, card);
    }

    fn view_notice_dropped(&self, pane: u64) {
        crate::apps_card::notice::drop_notice(Self::mtm(), pane);
    }

    fn view_notice_forgotten(&self, pane: u64) {
        crate::apps_card::notice::forget(pane);
    }

    fn view_notice_waits_for_its_card(&self, pane: u64) -> bool {
        crate::apps_card::notice::waits_for_its_card(pane)
    }

    fn resized(&self, pane: u64) {
        // On the next turn of the loop: the card is made again outside of the layout this is
        // told in.
        dispatch2::DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = objc2::MainThreadMarker::new().expect("the main queue is the main thread");
            crate::apps_card::pane_resized(mtm, pane);
        });
    }

    fn shell_exited(&self, pane: u64) {
        // Only that pane; the last pane closes the tab.
        if let Some(tab) = self.tab() {
            tab.close_pane(pane);
        }
    }

    fn kept_terminal(
        &self,
        pane: &bt_core::PaneUuid,
    ) -> Option<bt_shell_common::kablo::service::Shown> {
        crate::hold_service::shown(pane)
    }

    fn keeps_profiles(&self, host: &str) -> bool {
        app::delegate(Self::mtm()).is_none_or(|app| app.settings().profiles_for(host))
    }

    fn open_choice(&self, account: Option<&str>) -> Option<bt_shell_common::open_with::Choice> {
        app::delegate(Self::mtm())?.open_choice(account)
    }

    fn open_program(&self, from: &TerminalPane, open: crate::launch::OpenProgram) {
        if let (Some(app), Some(tab)) = (app::delegate(Self::mtm()), self.tab()) {
            let _ = app.open_program(&tab, from, open);
        }
    }

    fn open_inspector(&self, from: &TerminalPane) {
        if let (Some(app), Some(tab)) = (app::delegate(Self::mtm()), self.tab()) {
            let _ = app.open_inspector(&tab, from);
        }
    }

    fn open_web_address(&self, from: &TerminalPane, url: &str) -> bool {
        match (app::delegate(Self::mtm()), self.tab()) {
            (Some(app), Some(tab)) => {
                app.open_web_address(&tab, from, url);
                true
            }
            _ => false,
        }
    }

    fn connections(&self) -> Option<std::sync::Arc<dyn bt_shell_common::kablo::service::Backend>> {
        crate::hold_service::backend()
    }

    /// The shortcuts the application keeps from a program's view are the table's, as the
    /// file has moved them (`Resolved::kept_from_view`).
    fn keeps_key(&self, chord: &bt_core::Chord) -> bool {
        app::delegate(Self::mtm()).is_some_and(|app| app.keys().kept_from_view(chord))
    }

    fn open_local_terminal(
        &self,
        pane: &bt_core::PaneUuid,
        launch: &bt_core::ChildLaunch,
        history: u32,
        program: bool,
        goes_with_it: bool,
        kept: KeptFrom<'_>,
    ) -> Option<bt_core::Stream> {
        crate::hold_service::open_local(pane, launch, history, program, goes_with_it, kept)
    }

    fn end_kept_terminal(&self, pane: &bt_core::PaneUuid) {
        crate::hold_service::end(pane);
    }

    fn leave_kept_terminal(&self, pane: &bt_core::PaneUuid) {
        crate::hold_service::leave(pane);
    }

    fn forget_past(&self, pane: &bt_core::PaneUuid) {
        crate::hold_service::forget_past(pane);
    }

    fn shown_dropper(&self, pane: &bt_core::PaneUuid) -> Option<bt_core::pencere::DropShown> {
        let pane = pane.clone();
        Some(bt_core::pencere::DropShown::new(move || {
            crate::hold_service::drop_shown(&pane);
        }))
    }

    fn stage_folder(&self, _pane: &bt_core::PaneUuid) -> Option<bt_shell_common::stage::Offered> {
        app::delegate(Self::mtm()).and_then(|app| app.stage_here())
    }

    fn stage_account(&self, account: &str) -> Option<bt_shell_common::stage::Folder> {
        crate::hold_service::stage_of(account)
    }

    fn view_changed(&self, pane: &bt_core::PaneUuid, open: bool, program: Option<&str>) {
        crate::hold_service::view_changed(pane, open, program);
        crate::agent::scene_moved();
    }

    fn view_mark(
        &self,
        pane: &bt_core::PaneUuid,
    ) -> Option<bt_shell_common::kablo::ledger::ViewMark> {
        crate::hold_service::view_mark(pane)
    }

    fn view_waits(
        &self,
        pane: &bt_core::PaneUuid,
        waits: Option<bt_shell_common::kablo::ledger::WaitCause>,
    ) {
        crate::hold_service::view_waits(pane, waits);
    }

    fn local_program(&self, pane: &bt_core::PaneUuid) -> Option<String> {
        crate::hold_service::local_program(pane)
    }

    fn launch_was_unexpected(&self) -> bool {
        crate::hold_service::unexpected_launch()
    }

    fn retry_kept_terminal(&self, pane: &bt_core::PaneUuid) {
        crate::hold_service::retry(pane);
    }

    fn answer_setup(
        &self,
        pane: &bt_core::PaneUuid,
        answer: bt_shell_common::kablo::service::Answer,
    ) {
        crate::hold_service::answer_setup(pane, answer);
    }

    fn bring_back_kept_terminal(&self, pane: &bt_core::PaneUuid) {
        crate::hold_service::bring_back(pane);
    }

    fn background(&self, account: &str) -> Vec<bt_shell_common::kablo::roster::Background> {
        crate::hold_service::background(account)
    }

    fn elsewhere(&self, account: &str) -> Vec<bt_shell_common::kablo::roster::Background> {
        crate::hold_service::elsewhere(account)
    }

    fn refresh_background(&self) {
        if let Some(app) = app::delegate(Self::mtm()) {
            app.refresh_background();
        }
    }

    fn open_background(&self, _pane: u64, account: &str, terminal: &str) {
        self.go(bt_shell_common::palette::Go::OpenBackground {
            account: account.to_owned(),
            terminal: terminal.to_owned(),
        });
    }

    fn move_here(&self, _pane: u64, account: &str, terminal: &str) {
        self.go(bt_shell_common::palette::Go::MoveHere {
            account: account.to_owned(),
            terminal: terminal.to_owned(),
        });
    }

    fn removals(&self) -> Option<std::sync::Arc<dyn crate::pane::Removals>> {
        Some(std::sync::Arc::new(crate::hold_service::Gate))
    }

    fn menu_changed(&self) {
        if let Some(app) = app::delegate(Self::mtm()) {
            app.refresh_menu_bar();
        }
    }

    fn set_up_host(&self, host: String, argv: Vec<String>) {
        if let Some(app) = app::delegate(Self::mtm()) {
            app.set_up_host(host, argv);
        }
    }

    fn open_all_background(&self, _pane: u64, host: &str) {
        self.go(bt_shell_common::palette::Go::OpenAllBackground(
            host.to_owned(),
        ));
    }

    fn see_all_background(&self, _pane: u64, host: &str) {
        self.go(bt_shell_common::palette::Go::SeeAll(host.to_owned()));
    }

    fn end_background(&self, account: &str, terminal: &str) {
        if let Ok(terminal) = bt_shell_common::kablo::SessionId::new(terminal) {
            crate::hold_service::end_terminal(account, &terminal);
        }
    }

    fn kept_login(&self) -> std::sync::Arc<dyn crate::pane::KeptLogin> {
        std::sync::Arc::new(crate::hold_service::Gate)
    }

    fn focused(&self, pane: u64) {
        if let Some(tab) = self.tab() {
            tab.pane_focused(pane);
        }
    }

    fn uploads_changed(&self, _pane: u64) {
        if let Some(app) = app::delegate(Self::mtm()) {
            app.refresh_dock_tile();
        }
    }

    fn activity_changed(&self, pane: u64) {
        if let Some(tab) = self.tab() {
            tab.activity_changed();
        }
        // The shell spoke, so it is past its opening moment: a server's card may come over it.
        crate::apps_card::prompted(Self::mtm(), pane);
    }

    fn upload_ended(&self, pane: u64, finish: Finish) {
        if let Some(tab) = self.tab() {
            tab.upload_ended(pane, finish);
        }
    }

    fn program_changed(&self, _pane: u64) {
        // The window's title too: a program's view that comes or goes brings its name or takes it.
        if let Some(window) = self.tab().and_then(|tab| tab.window()) {
            window.refresh_title();
        }
    }

    fn scene_moved(&self) {
        crate::agent::scene_moved();
    }

    fn notify(&self, _pane: u64, title: &str, body: &str) {
        uploader::notify(Self::mtm(), title, body);
    }

    fn post_notices(&self, _pane: u64, source: Source, messages: Vec<String>) {
        if let Some(app) = app::delegate(Self::mtm()) {
            app.post_notices(source, messages);
        }
    }

    fn rehomed(&self, _pane: u64, tab: u64) {
        self.tab.set(tab);
    }

    fn program_notification(&self, pane: u64, title: Option<&str>, body: &str) {
        // Told as a server's `bateri notify` is (`agent::notice`). One notification per pane,
        // each replacing the last, so a program that prints them in a loop leaves one, not a
        // pile. Without a title of its own (`OSC 9`) it is named as the tab is.
        let Some(tab) = self.tab() else {
            return;
        };
        let Some(shown) = tab.panes().into_iter().find(|p| p.id() == pane) else {
            return;
        };
        let title = title
            .map(str::to_owned)
            .or_else(|| tab.name())
            .or_else(|| shown.session().map(|session| session.title()))
            .unwrap_or_default();
        let name = format!("bateri.program.{}", shown.uuid().as_str());
        agent::notice(Self::mtm(), Some((&tab, pane)), &title, body, Some(&name));
    }

    fn questions_changed(&self, _pane: u64) {
        // The tab's "waiting for an answer" mark: its window's bar draws its
        // chips again.
        if let Some(window) = self.tab().and_then(|tab| tab.window()) {
            window.refresh_bar();
        }
    }

    fn cover(&self, pane: &TerminalPane) -> Option<Rc<dyn sheets::Cover>> {
        // The container the pane stands in — read from the pane, not by id: a
        // closing pane has left the lists an id lookup walks.
        container_of(pane).map(|container| Rc::new(container) as Rc<dyn sheets::Cover>)
    }
}

/// The splits container `pane` sits in — its tab's ([`TerminalPane::tab_shown`]
/// reads the same superview). `None` before the pane is placed.
pub(crate) fn container_of(pane: &TerminalPane) -> Option<Retained<SplitView>> {
    // SAFETY: reading the superview; we are on the main thread (`MainThreadOnly`).
    unsafe { pane.superview() }?.downcast::<SplitView>().ok()
}

/// The pane of `view` or one of its ancestors — from the first responder to
/// the focused pane (`BateriView`, the search field's field editor).
fn pane_containing(view: Retained<NSView>) -> Option<Retained<TerminalPane>> {
    let mut current = Some(view);
    while let Some(view) = current {
        match view.downcast::<TerminalPane>() {
            Ok(pane) => return Some(pane),
            // SAFETY: reading the parent view; we are on the main thread (`MainThreadOnly`).
            Err(view) => current = unsafe { view.superview() },
        }
    }
    None
}

/// Session restore's first tab half, before the window exists: the saved
/// flat tree and floating cards matched against the panes' ids and every pane born, in the
/// launches' order. The error returns before anything is shown: layers that
/// do not match their panes, a pane whose renderer cannot be built.
pub(crate) fn restored_panes(
    mtm: MainThreadMarker,
    saved: &SavedTab,
    launches: Vec<embed::Config>,
) -> Result<(Layers, Vec<Retained<TerminalPane>>), String> {
    let ids: Vec<u64> = launches.iter().map(|launch| launch.id).collect();
    let layers = saved
        .layers(&ids)
        .ok_or_else(|| "the saved split tree does not match its panes".to_owned())?;
    born_panes(mtm, layers, launches)
}

/// Every pane of `launches` born, in their order, for the layers that lay them out: the
/// second half of [`restored_panes`], and what a tab opened with several panes at once starts
/// from ([`TerminalWindow::open_arranged_tab`]). The layers' panes must be the launches' ids.
pub(crate) fn born_panes(
    mtm: MainThreadMarker,
    layers: Layers,
    launches: Vec<embed::Config>,
) -> Result<(Layers, Vec<Retained<TerminalPane>>), String> {
    let ids: Vec<u64> = launches.iter().map(|launch| launch.id).collect();
    let mut leaves = layers.panes();
    leaves.sort_unstable();
    let mut wanted = ids;
    wanted.sort_unstable();
    if leaves != wanted {
        return Err("the saved split tree does not match its panes".to_owned());
    }
    let rect = initial_rect();
    let panes = launches
        .into_iter()
        .map(|launch| embed::open(mtm, rect, launch).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((layers, panes))
}

/// The tab's state: the splits container and the focused pane. The
/// session's core (session, link, renderer, surface, view, dock reserve,
/// point size, identity, search, upload) is in the panes
/// ([`TerminalPane`]), the split tree in the container ([`SplitView`]).
pub(crate) struct TabIvars {
    /// From the application's one counter (windows, tabs and panes share
    /// it): the key by which the panes' events find the tab ([`TabHost`]).
    id: u64,
    /// The number the tab is known by from outside (`t3`, `bt_shell_common::ids`): the app's, not
    /// a window's, and the tab's own for good — it goes with the tab to another window, and a
    /// restart brings it back.
    number: u64,
    /// The id of the window this tab is in — the way up to the tab bar,
    /// the title and the tab's closing ([`TerminalTab::window`]). It changes
    /// when the tab moves to another window ([`TerminalTab::moved_to`]).
    window: Cell<u64>,
    /// The name the user gave the tab; `None` shows the title its focused
    /// pane's session reports ([`TerminalTab::title`]).
    name: RefCell<Option<String>>,
    /// The splits container; the window's root view holds it strongly
    /// (under the tab bar, hidden while the tab is not selected), this copy
    /// is for typed access ([`TerminalTab::panes`]).
    container: Retained<SplitView>,
    /// The id of the last focused pane — the answer of focus when the first
    /// responder is not inside a pane (the window itself)
    /// ([`TerminalTab::focused_pane`]). Written by the pane's
    /// `PaneHost::focused` event when `BateriView` becomes first responder.
    focused: Cell<u64>,
    /// The pane that had the focus before [`TabIvars::focused`] did: where the keyboard goes
    /// back to when a floating card empties and takes the focused pane with it
    /// ([`TerminalTab::close_pane`]).
    back: Cell<u64>,
    /// The ids of the panes the focus has been in, the last one first ([`TerminalTab::recent_panes`]):
    /// the pane a link or a file is handed to when more than one could take it.
    visited: RefCell<Vec<u64>>,
    /// Commands and transfers that ended while the tab was not selected — the
    /// chip's tick and dot until the tab is selected
    /// ([`TerminalTab::activity_changed`], [`TerminalTab::upload_ended`],
    /// [`TerminalTab::look`]).
    unseen: Cell<Unseen>,
    /// Whose work fills the tab's ground ([`TerminalTab::work`]).
    filled: Cell<Filled>,
    /// Each pane's ended-command counts as last looked at (pane id, counts):
    /// the difference to `Session::activity`'s is what ended since.
    tallies: RefCell<Vec<(u64, Tally)>>,
    /// What each pane's own ends have left on it (pane id, marks): the same events as `unseen`,
    /// told apart by pane for the summary card's map. `unseen` is the tab's memory and outlives
    /// a pane that closes with its tick on it; these go with their pane.
    ends: RefCell<Vec<(u64, Unseen)>>,
    /// Whether a closing is going on of a pane's inspector, inside the closing of the pane: the
    /// pane's closing plays the motion, an inspector's does not.
    inside_close: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirement; TerminalTab implements no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriTerminalTab"]
    #[ivars = TabIvars]
    pub(crate) struct TerminalTab;

    unsafe impl NSObjectProtocol for TerminalTab {}
);

/// What the bar says of a tab ([`TerminalTab::heading`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct TabHeading {
    pub(crate) title: Option<String>,
    pub(crate) place_len: usize,
    /// The place is what a program's view shows, and no server's name (`PaneTitle::view`).
    pub(crate) view: bool,
    pub(crate) server: Option<String>,
}

impl TerminalTab {
    /// A tab around its first pane, in window `window`: the container is born
    /// with the pane filling it; splits come afterwards
    /// ([`TerminalTab::add_pane`]), a restored tree through
    /// [`TerminalTab::adopt`].
    pub(crate) fn new(
        mtm: MainThreadMarker,
        id: u64,
        window: u64,
        pane: &TerminalPane,
        number: Option<u64>,
    ) -> Retained<Self> {
        let container = SplitView::new(mtm, initial_rect(), pane);
        // A tab read from a saved session has its number; any other is given the next.
        let number = app::delegate(mtm).map_or(id, |app| app.number(IdKind::Tab, number));
        // A pane that came from another tab (split off, moved here) reaches
        // this one from now on.
        pane.host().rehomed(pane.id(), id);
        let this = Self::alloc(mtm).set_ivars(TabIvars {
            id,
            number,
            window: Cell::new(window),
            name: RefCell::new(None),
            container,
            focused: Cell::new(pane.id()),
            back: Cell::new(pane.id()),
            visited: RefCell::new(vec![pane.id()]),
            unseen: Cell::new(Unseen::default()),
            filled: Cell::new(Filled::default()),
            tallies: RefCell::new(Vec::new()),
            ends: RefCell::new(Vec::new()),
            inside_close: Cell::new(false),
        });
        // SAFETY: NSObject's init takes no arguments and the ivars are set.
        unsafe { msg_send![super(this), init] }
    }

    /// A tab around `first`, a pane that came from another tab, dressed as the tabs of the
    /// window it goes to: the pane's theme, and the application's top edge when it is known
    /// (`edge`). [`Self::new`] and nothing else a window's list needs.
    pub(crate) fn around(
        mtm: MainThreadMarker,
        id: u64,
        window: u64,
        first: &TerminalPane,
        edge: Option<ContentEdge>,
    ) -> Retained<Self> {
        let tab = Self::new(mtm, id, window, first, None);
        if let Some(session) = first.session() {
            tab.set_theme(session.theme());
        }
        if let Some(edge) = edge {
            tab.set_content_edge(edge);
        }
        tab
    }

    pub(crate) fn id(&self) -> u64 {
        self.ivars().id
    }

    /// The number the tab is known by from outside (`t3`).
    pub(crate) fn number(&self) -> u64 {
        self.ivars().number
    }

    /// The splits container — the window puts it under its tab bar.
    pub(crate) fn container(&self) -> &SplitView {
        &self.ivars().container
    }

    /// The tab's window from the list; `None` once it has left it.
    pub(crate) fn window(&self) -> Option<Retained<TerminalWindow>> {
        app::delegate(self.mtm())?.window(self.ivars().window.get())
    }

    /// The tab now belongs to window `window`: its panes' news and its
    /// questions' marks find that window's bar from here on. Called by the
    /// window that takes the tab in ([`TerminalWindow::adopt_tab`]).
    pub(crate) fn moved_to(&self, window: u64) {
        self.ivars().window.set(window);
    }

    /// The name the user gave the tab, if any.
    pub(crate) fn name(&self) -> Option<String> {
        self.ivars().name.borrow().clone()
    }

    /// Names the tab, or takes the name away (`None`: its own title shows
    /// again). The window writes the titles after ([`TerminalWindow::rename_tab`]).
    pub(crate) fn set_name(&self, name: Option<String>) {
        self.ivars().name.replace(name);
    }

    /// The `NSWindow` the container is in — the first responder and the
    /// occlusion state are its facts.
    fn ns_window(&self) -> Option<Retained<NSWindow>> {
        self.ivars().container.window()
    }

    /// Whether the window is visible (`occlusionState`): a hidden pane's
    /// link sleeps like an occluded window's (`SplitView::apply_visibility`).
    fn window_visible(&self) -> bool {
        self.ns_window().is_some_and(|window| {
            window
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible)
        })
    }

    /// The tab's panes, the one the focus was in last first and then the others in the order
    /// the focus has left them (a pane it was never in last, in tree order): what a
    /// link or a file goes to the first fit of.
    pub(crate) fn recent_panes(&self) -> Vec<Retained<TerminalPane>> {
        let mut panes = self.panes();
        let order = self.ivars().visited.borrow();
        let rank = |pane: &Retained<TerminalPane>| {
            order
                .iter()
                .position(|id| *id == pane.id())
                .unwrap_or(usize::MAX)
        };
        panes.sort_by_key(rank);
        panes
    }

    /// The tab's panes, in tree order (left to right, top to bottom). Never
    /// empty: when the last pane closes the tab closes. A single pane in a
    /// timed run.
    pub(crate) fn panes(&self) -> Vec<Retained<TerminalPane>> {
        self.ivars().container.panes()
    }

    /// The focused pane: the pane of the window's first responder —
    /// `BateriView` or the search field's field editor, both descendants of
    /// the pane. If the first responder is not inside a pane (the window
    /// itself) the last focused pane ([`TabIvars::focused`]), and if there is
    /// none the first pane.
    pub(crate) fn focused_pane(&self) -> Retained<TerminalPane> {
        let panes = self.panes();
        let focused = self.ivars().focused.get();
        self.responder_pane()
            .or_else(|| panes.iter().find(|pane| pane.id() == focused).cloned())
            .or_else(|| panes.first().cloned())
            // audit: the container never empties (`SplitIvars::panes`): closing
            // the last pane closes the tab and the tab is born with a pane.
            .expect("the tab has at least one pane")
    }

    /// The first responder's pane — if it is one of this tab's panes
    /// (`BateriView` or the search field's field editor); otherwise `None`.
    /// The window's focus watch asks this on every first-responder change.
    pub(crate) fn responder_pane(&self) -> Option<Retained<TerminalPane>> {
        let pane = self
            .ns_window()?
            .firstResponder()
            .and_then(|responder| responder.downcast::<NSView>().ok())
            .and_then(pane_containing)?;
        self.panes()
            .into_iter()
            .find(|candidate| candidate.id() == pane.id())
    }

    /// Who holds the window's keyboard, from this tab's side: one of its
    /// panes, nobody (the window itself, or no window yet), or a view that is
    /// not this tab's ([`handover`]).
    fn keyboard_holder(&self) -> Holder {
        let Some(window) = self.ns_window() else {
            return Holder::Window;
        };
        let Some(responder) = window.firstResponder() else {
            return Holder::Window;
        };
        let itself: &NSResponder = &window;
        if std::ptr::eq(&*responder, itself) {
            return Holder::Window;
        }
        self.responder_pane()
            .map_or(Holder::Elsewhere, |pane| Holder::Pane(pane.id()))
    }

    /// What becomes of the focus if pane `id` leaves now ([`handover`]) —
    /// asked **before** it leaves, while the first responder may still be in it.
    fn handover(&self, id: u64) -> Handover {
        let shown = !self.ivars().container.isHiddenOrHasHiddenAncestor();
        handover(
            id,
            self.ivars().focused.get(),
            self.keyboard_holder(),
            shown,
        )
    }

    /// Where the keyboard goes when pane `leaving` was its floating card's last and so has no
    /// neighbour: back to the pane that had it before, if that is still here and shown, else to
    /// where the layers rest ([`Layers::resting`]).
    fn fallback_pane(&self, leaving: u64) -> Option<Retained<TerminalPane>> {
        let container = &self.ivars().container;
        let layers = container.layers();
        let back = self.ivars().back.get();
        let shown = layers
            .card_of(back)
            .is_none_or(|index| !layers.cards[index].minimized);
        if back != leaving
            && shown
            && let Some(pane) = container.pane(back)
        {
            return Some(pane);
        }
        container.pane(layers.resting())
    }

    /// The focus goes to the neighbour `next` as `handover` says: the
    /// keyboard and the memory, the memory alone, or nothing.
    fn hand_over(&self, handover: Handover, next: Option<Retained<TerminalPane>>) {
        let Some(next) = next else {
            return;
        };
        match handover {
            Handover::Keyboard => self.focus_pane(&next),
            Handover::Memory => self.pane_focused(next.id()),
            Handover::Nothing => {}
        }
    }

    /// The pane's `BateriView` became first responder (`PaneHost::focused`,
    /// and the window's focus watch): the focus moved to it, the title is
    /// its.
    ///
    /// The title is read **one main-queue turn later**: the event comes from
    /// inside `becomeFirstResponder`, the window's `firstResponder` may still
    /// be the old view at that moment and [`Self::focused_pane`] asks it
    /// before the ivar — the title would be written from the old pane. The
    /// job captures the id (the pattern of the window's `windowWillClose:`).
    ///
    /// A click can put the focus in a card that is behind another or a capsule (a pane the
    /// keyboard reaches by [`Self::focus_pane`] has raised its card already): that card comes
    /// to the front in the same turn as the title, and the keyboard is given again, because the
    /// views were taken out and put back ([`SplitView::reveal`]).
    pub(crate) fn pane_focused(&self, id: u64) {
        let before = self.ivars().focused.replace(id);
        {
            let mut visited = self.ivars().visited.borrow_mut();
            visited.retain(|seen| *seen != id);
            visited.insert(0, id);
            visited.truncate(32);
        }
        if before == id {
            return;
        }
        self.ivars().back.set(before);
        self.layout_changed();
        let tab = self.id();
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(tab) = app::delegate(mtm).and_then(|app| app.tab(tab)) {
                // A press can reach a pane the card that fills the tab does not cover (under
                // lines the flat panes show round it): the card gives the room back.
                tab.leave_card_zoom(id);
                tab.raise_card_of(id);
                tab.refresh_title();
                tab.refresh_look();
            }
        });
    }

    /// The card holding pane `id` comes to the front and opens, when it is not there and
    /// shown already, and the keyboard goes back to the pane if it was there. What the
    /// keyboard arriving in a card does.
    fn raise_card_of(&self, id: u64) {
        let container = &self.ivars().container;
        let held = self.responder_pane().is_some_and(|pane| pane.id() == id);
        if !container.reveal(id) {
            return;
        }
        if held && let Some(pane) = container.pane(id) {
            let _ = pane.focus();
        }
        self.layout_changed();
    }

    /// Gives the keyboard to `pane` (first responder) and moves the focus to
    /// it. If another pane is zoomed the zoom is dropped first: the keyboard
    /// is never given to a hidden pane (navigation, the closing's neighbour,
    /// `bateri://tab/`).
    ///
    /// A floating pane stands over a zoom (the zoom is the flat area's) and its card comes to
    /// the front first, opening if it was a capsule. A card that fills the tab gives the room
    /// back when the keyboard goes anywhere but into it ([`Self::leave_card_zoom`]).
    pub(crate) fn focus_pane(&self, pane: &TerminalPane) {
        let container = &self.ivars().container;
        let floating = container.floating(pane.id());
        // The zoom the keyboard's going ends gives its room back with its motion, which plays
        // once the panes look as they will: the pictures are of the new focus. A card that
        // fills the tab covers the flat area, so of two zooms that end its motion is the one.
        let flat = container
            .zoomed()
            .filter(|_| focus_ends_zoom(container.zoomed(), pane.id(), floating));
        let card = container
            .card_zoomed()
            .filter(|_| container.leaves_card_zoom(pane.id()));
        let start = card
            .or(flat)
            .and_then(|zoomed| container.zoom_begins(zoomed, Way::Out));
        if flat.is_some() {
            self.set_zoom(None);
        }
        if card.is_some() {
            self.set_card_zoom(None);
            self.layout_changed();
        }
        if floating && container.reveal(pane.id()) {
            self.layout_changed();
        }
        // Through the pane's own gate: a pane that shows a program's view has its keyboard in
        // the view, not in the terminal that the view covers.
        let _ = pane.focus();
        self.pane_focused(pane.id());
        self.refresh_look();
        if let Some(start) = start {
            container.zoom_plays(start);
        }
    }

    /// What tells the focused pane from the others: its card's frame is
    /// a step stronger, and — only with `[appearance] dim_unfocused_splits` — the
    /// others sit under the dim veil, and — only with `[appearance] focus_frame`
    /// — a line in the accent runs round it. No veil with a single pane, no line
    /// with a single pane in view (a zoomed one too). AppKit's work, it asks for
    /// no frame.
    pub(crate) fn refresh_look(&self) {
        let panes = self.panes();
        let focused = self.focused_pane().id();
        let (veil, line) = app::delegate(self.mtm()).map_or((false, false), |app| {
            let settings = app.settings();
            (settings.dim_unfocused_splits, settings.focus_frame)
        });
        let dim = panes.len() > 1 && veil;
        for pane in &panes {
            let own = pane.id() == focused;
            pane.set_focus_look(own, dim && !own);
        }
        if let Some(theme) = self.focused_pane().session().map(|session| session.theme()) {
            self.ivars()
                .container
                .set_focus_frame(line.then_some(focused), &theme);
        }
        self.refresh_heads();
        self.ivars().container.ground_follows();
    }

    /// Gives the panes' headers what they show — a tab's only pane's too: each pane's program
    /// mark, its title, its own signals' dot, whether it holds the focus, whether it is the
    /// tab's only pane, and what a program's view over it says of itself (`view_head`). AppKit's work, it asks for no frame.
    pub(crate) fn refresh_heads(&self) {
        let container = &self.ivars().container;
        let Some(theme) = self.focused_pane().session().map(|session| session.theme()) else {
            return;
        };
        let focused = self.focused_pane().id();
        let carded = container.carded();
        let alone = self.panes().len() == 1;
        let flat_alone = container.flat_panes().len() == 1;
        let (hidden, away) = (self.hidden(), self.away());
        let looks = self
            .panes()
            .iter()
            .map(|pane| {
                let own = pane.id() == focused;
                (
                    pane.id(),
                    HeadLook {
                        kind: pane.program_kind(),
                        title: pane
                            .session()
                            .map(|session| session.pane_title().head())
                            .unwrap_or_default(),
                        indicator: tabs::indicator(self.signals_of(pane, hidden, away)),
                        focused: own,
                        carded: carded || container.floating(pane.id()),
                        floating: container.floating(pane.id()),
                        alone,
                        flat_alone,
                        zoomed: container.fills(pane.id()),
                        view: pane.view_head(),
                    },
                )
            })
            .collect();
        container.set_head_looks(looks, &theme);
    }

    /// The zoomed pane; `None` → the splits are visible.
    pub(crate) fn zoomed(&self) -> Option<u64> {
        self.ivars().container.zoomed()
    }

    /// The pane that fills the tab, as a listing tells it: a pane of the floating card that
    /// does, which covers the rest, else the flat area's zoomed pane.
    pub(crate) fn filling(&self) -> Option<u64> {
        let container = &self.ivars().container;
        container.card_zoomed().or_else(|| container.zoomed())
    }

    /// The pane that fills the tab's whole area, if one does: the lone pane,
    /// or the zoomed one. A split tab's panes share the area, so none of them
    /// alone decides the window's size.
    pub(crate) fn filling_pane(&self) -> Option<Retained<TerminalPane>> {
        // The flat area's: a floating card covers a part of what the pane under it fills.
        let panes = self.ivars().container.flat_panes();
        match self.zoomed() {
            Some(id) => panes.into_iter().find(|pane| pane.id() == id),
            None if panes.len() == 1 => panes.into_iter().next(),
            None => None,
        }
    }

    /// Sets or drops the zoom; the links of hidden panes sleep, those of
    /// returning ones ask for a frame (if the window is visible).
    fn set_zoom(&self, zoomed: Option<u64>) {
        let container = &self.ivars().container;
        if container.zoomed() == zoomed {
            return;
        }
        container.set_zoomed(zoomed);
        container.apply_visibility(self.window_visible());
        self.refresh_look();
    }

    /// The card holding `pane` fills the tab, or (`None`) the one that does gives the room back;
    /// the links of the cards it hides sleep, those of returning ones ask for a frame.
    fn set_card_zoom(&self, pane: Option<u64>) {
        let container = &self.ivars().container;
        if container.card_zoomed().is_none() && pane.is_none() {
            return;
        }
        container.set_card_zoomed(pane);
        container.apply_visibility(self.window_visible());
        self.refresh_look();
    }

    /// The keyboard went to pane `to` by a press: a card that fills the tab gives the room back
    /// unless `to` is one of its own panes — every other pane is behind it or under it.
    fn leave_card_zoom(&self, to: u64) {
        let container = &self.ivars().container;
        if !container.leaves_card_zoom(to) {
            return;
        }
        let Some(zoomed) = container.card_zoomed() else {
            return;
        };
        self.zoom_moved(zoomed, Way::Out, || self.set_card_zoom(None));
        self.layout_changed();
    }

    /// Changes a zoom of `pane` (`change`) with its motion ([`SplitView::zoom_begins`],
    /// [`SplitView::zoom_plays`]): what was asked for by the tool, the key or a command. A zoom
    /// that ends because the layout changes goes through [`Self::set_zoom`] alone: that change
    /// has a slide of its own.
    fn zoom_moved(&self, pane: u64, way: Way, change: impl FnOnce()) {
        let container = &self.ivars().container;
        let start = container.zoom_begins(pane, way);
        change();
        if let Some(start) = start {
            container.zoom_plays(start);
        }
    }

    /// The window's visibility reached the tab (occlusion, miniaturizing):
    /// every pane's link sleeps or wakes; a hidden pane behind the zoom is
    /// counted as occluded (`SplitView::apply_visibility`).
    pub(crate) fn apply_visibility(&self, visible: bool) {
        self.ivars().container.apply_visibility(visible);
    }

    /// The scale changed (a move between screens): first the re-layout —
    /// the split boundaries sit on the device pixel — then **every** pane's
    /// geometry, because the notification of a pane whose frame did not
    /// change does not arrive.
    pub(crate) fn refresh_geometry(&self) {
        self.ivars().container.layout_panes();
        for pane in self.panes() {
            pane.refresh_geometry();
        }
    }

    /// ⌘] / ⌘[: the next or previous pane in tree order.
    pub(crate) fn select_split(&self, forward: bool) {
        let from = self.focused_pane();
        if let Some(next) = self
            .ivars()
            .container
            .cycle(from.id(), forward)
            .and_then(|id| self.ivars().container.pane(id))
        {
            self.focus_pane(&next);
        }
    }

    /// ⌥⌘ + arrow: the pane in that direction; a no-op at the edge.
    /// The neighbour is from the layout without zoom — the panes' real places
    /// even while zoomed.
    pub(crate) fn select_split_toward(&self, direction: Direction) {
        let from = self.focused_pane();
        if let Some(next) = self
            .ivars()
            .container
            .neighbour(from.id(), direction)
            .and_then(|id| self.ivars().container.pane(id))
        {
            self.focus_pane(&next);
        }
    }

    /// ⌃⌘ + arrow: moves the focused pane's divider on that axis by one cell.
    /// The step is the focused pane's **one cell** — every press
    /// changes the grid by one column or row; a design decision, the number
    /// from the font. Stops at the smallest pane limit. On a floating pane
    /// it moves its card's right and bottom edges instead, by a step of the tab.
    pub(crate) fn resize_split(&self, direction: Direction) {
        let pane = self.focused_pane();
        // A floating pane's card has edges of its own: the right and bottom ones move, over the
        // zoom, by a step of the tab ([`SplitView::resize_card`]). A card that fills the tab
        // comes back to its own size first: the step is from there.
        if self.ivars().container.floating(pane.id()) {
            self.set_card_zoom(None);
            if self.ivars().container.resize_card(pane.id(), direction) {
                self.layout_changed();
            }
            return;
        }
        self.set_zoom(None);
        let Some(cell) = pane.cell_size() else {
            return;
        };
        let step = match direction {
            Direction::Left | Direction::Right => cell.width,
            Direction::Up | Direction::Down => cell.height,
        };
        self.ivars().container.resize(pane.id(), direction, step);
        self.layout_changed();
    }

    /// ⌃⌥⌘ + arrow: the focused floating pane's card moves by a step of the tab, staying inside
    /// it ([`SplitView::move_card`]); nothing for a flat pane.
    pub(crate) fn move_floating(&self, direction: Direction) {
        let pane = self.focused_pane();
        if self.ivars().container.floating(pane.id()) {
            self.set_card_zoom(None);
        }
        if self.ivars().container.move_card(pane.id(), direction) {
            self.layout_changed();
        }
    }

    /// `bateri resize p9 --left --by 3`: the divider of `pane` on `direction` moves by `steps`
    /// of the pane's cells, as ⌃⌘ + arrow does for the focused pane (the zoom ends; the keyboard
    /// stays where it is). For a floating pane the edge of its card moves by `steps` of the
    /// tab ([`SplitView::resize_card`]). `false` when the divider is at its limit or the pane
    /// has no cell yet.
    pub(crate) fn resize_pane(&self, pane: &TerminalPane, direction: Direction, steps: u8) -> bool {
        // A floating pane's card has edges of its own (⌃⌘ + arrow: the right and bottom ones move
        // by a step of the tab each), and the zoom, which is the flat area's, stays.
        if self.ivars().container.floating(pane.id()) {
            self.set_card_zoom(None);
            // Each step is one more nudge of the edge; the first that moves nothing is the tab's
            // edge or the card's least, and the ones after it would not move either.
            let mut moved = false;
            for _ in 0..steps {
                if !self.ivars().container.resize_card(pane.id(), direction) {
                    break;
                }
                moved = true;
            }
            if moved {
                self.layout_changed();
            }
            return moved;
        }
        self.set_zoom(None);
        let Some(cell) = pane.cell_size() else {
            return false;
        };
        let step = match direction {
            Direction::Left | Direction::Right => cell.width,
            Direction::Up | Direction::Down => cell.height,
        } * f64::from(steps);
        let moved = self.ivars().container.resize(pane.id(), direction, step);
        self.layout_changed();
        moved
    }

    /// `bateri zoom p9`: `pane` fills the tab and, when `take_keyboard`, takes the keyboard (a tab
    /// that is not on screen has none to take), or gives the tab back if it filled it already. A
    /// floating pane's card fills it over the splits. A no-op on the flat area's only pane.
    pub(crate) fn zoom_pane(&self, pane: &TerminalPane, take_keyboard: bool) {
        if self.ivars().container.floating(pane.id()) {
            let fills = self.ivars().container.fills(pane.id());
            // The keyboard first: going into the card it ends the zoom of another one.
            if !fills && take_keyboard {
                self.focus_pane(pane);
            }
            let way = if fills { Way::Out } else { Way::In };
            self.zoom_moved(pane.id(), way, || {
                self.set_card_zoom((!fills).then_some(pane.id()));
            });
            self.layout_changed();
            return;
        }
        // The flat area's only pane fills it already.
        if self.ivars().container.flat_panes().len() < 2 {
            return;
        }
        if self.ivars().container.zoomed() == Some(pane.id()) {
            self.zoom_moved(pane.id(), Way::Out, || self.set_zoom(None));
        } else {
            // The keyboard first, as for a card: it ends the zoom of another pane, and the
            // pictures are of the focus the pane will have.
            self.set_zoom(None);
            if take_keyboard {
                self.focus_pane(pane);
            }
            self.zoom_moved(pane.id(), Way::In, || self.set_zoom(Some(pane.id())));
        }
        self.layout_changed();
    }

    /// Where `pane` of this tab would land beside `leaf` on `side` within the tab
    /// ([`SplitView::plan_move_within`]).
    pub(crate) fn plan_move_within(
        &self,
        pane: u64,
        leaf: u64,
        side: Direction,
    ) -> Option<Placement> {
        self.ivars().container.plan_move_within(pane, leaf, side)
    }

    /// ⌃⌘=: the panes on the same axis are equal.
    pub(crate) fn equalize_splits(&self) {
        self.set_zoom(None);
        self.ivars().container.equalize();
        self.layout_changed();
    }

    /// Zoom Pane (⌥⌘.): the focused pane fills the room its kind has, or gives it back. A
    /// flat pane fills the splits' area and the other flat panes wait hidden; a floating pane's
    /// card fills the tab over them and the other cards wait behind it. A no-op on the flat
    /// area's only pane.
    pub(crate) fn toggle_split_zoom(&self) {
        let container = &self.ivars().container;
        let pane = self.focused_pane().id();
        if container.floating(pane) {
            let fills = container.fills(pane);
            let way = if fills { Way::Out } else { Way::In };
            self.zoom_moved(pane, way, || {
                self.set_card_zoom((!fills).then_some(pane));
            });
            self.layout_changed();
            return;
        }
        if !self.can_zoom() {
            return;
        }
        match container.zoomed() {
            Some(zoomed) => self.zoom_moved(zoomed, Way::Out, || self.set_zoom(None)),
            None => self.zoom_moved(pane, Way::In, || self.set_zoom(Some(pane))),
        }
        self.layout_changed();
    }

    /// Whether the focused pane fills the tab: what the menu item's and the tool's name says.
    pub(crate) fn focused_zoomed(&self) -> bool {
        self.ivars().container.fills(self.focused_pane().id())
    }

    /// Whether Float Pane / Dock Pane has something to do for the focused pane: a floating pane
    /// docks, a flat one floats unless it is the flat area's only pane (the flat area
    /// always holds a pane).
    pub(crate) fn can_float_or_dock(&self) -> bool {
        let container = &self.ivars().container;
        float_available(
            container.flat_panes().len(),
            container.floating(self.focused_pane().id()),
        )
    }

    /// Whether Zoom Pane has something to do for the focused pane: a floating pane's card can
    /// always fill the tab, a flat pane only with others beside it.
    pub(crate) fn can_zoom(&self) -> bool {
        let container = &self.ivars().container;
        zoom_available(
            container.flat_panes().len(),
            container.floating(self.focused_pane().id()),
        )
    }

    /// Whether the focused pane floats: what the menu item's and the tool's name says.
    pub(crate) fn focused_floats(&self) -> bool {
        self.ivars().container.floating(self.focused_pane().id())
    }

    /// Whether ⌥⌘M has something to do: the focused pane floats (its card goes), or — from the
    /// flat area — a capsule is there to open.
    pub(crate) fn can_minimize_floating(&self) -> bool {
        let layers = self.ivars().container.layers();
        layers.floating(self.focused_pane().id()) || layers.cards.iter().any(|card| card.minimized)
    }

    /// Whether the tab has a floating card, shown or minimized.
    pub(crate) fn has_floating(&self) -> bool {
        !self.ivars().container.layers().cards.is_empty()
    }

    /// Whether every floating card is minimized: ⌥⇧⌘↩ shows them then, and hides them otherwise.
    pub(crate) fn floating_hidden(&self) -> bool {
        let layers = self.ivars().container.layers();
        !layers.cards.is_empty() && layers.cards.iter().all(|card| card.minimized)
    }

    /// ⌥⌘M: the focused floating pane's card becomes a capsule and the keyboard goes back to the
    /// pane that had it before; from a flat pane the capsule minimized last opens and takes the
    /// keyboard. A beep when there is nothing to do.
    pub(crate) fn minimize_floating(&self) {
        let focus = self.focused_pane().id();
        let mut layers = self.ivars().container.layers();
        match layers.minimize_key(focus) {
            Some(next) => self.apply_cards(layers, next, focus),
            None => crate::sheets::beep(),
        }
    }

    /// ⌥⇧⌘↩: with a card shown every card becomes a capsule, otherwise every capsule opens, each
    /// where it was. A beep when the tab has no floating card.
    pub(crate) fn toggle_floating_panes(&self) {
        let focus = self.focused_pane().id();
        let mut layers = self.ivars().container.layers();
        match layers.hide_key(focus) {
            Some(next) => self.apply_cards(layers, next, focus),
            None => crate::sheets::beep(),
        }
    }

    /// `bateri minimize p9`: the card holding floating pane `pane` becomes a capsule, or opens
    /// again where it was when it is one — a toggle, like `zoom`. Opening gives the card no
    /// keyboard (`focus pane` does that); minimizing the card the keyboard is in sends it back,
    /// as ⌥⌘M does. `false` when `pane` does not float.
    pub(crate) fn minimize_pane(&self, pane: u64) -> bool {
        let mut layers = self.ivars().container.layers();
        let focus = self.focused_pane().id();
        let Some(next) = layers.toggle_minimized(pane, focus) else {
            return false;
        };
        self.apply_cards(layers, next, focus);
        true
    }

    /// A press on a capsule: its card opens where it was and takes the keyboard.
    pub(crate) fn show_capsule(&self, id: u64) {
        if let Some(pane) = self.ivars().container.pane(id) {
            self.focus_pane(&pane);
        }
    }

    /// The cards `layers` holds after a minimize rule, and where the keyboard goes from `from`
    /// ([`Focus`]): to a pane, back to where it was before, or nowhere.
    fn apply_cards(&self, layers: Layers, next: Focus, from: u64) {
        let container = &self.ivars().container;
        // Asked before the views move: where the keyboard is, and whether it is `from`'s to give
        // ([`handover`]) — a tab in the background keeps the window's keyboard where it is.
        let handover = self.handover(from);
        let held = self.responder_pane().map(|pane| pane.id());
        container.set_cards(layers.cards);
        let target = match next {
            Focus::Keep => None,
            Focus::Pane(id) => container.pane(id),
            Focus::Back => self.fallback_pane(from),
        };
        match target {
            Some(pane) => {
                self.hand_over(handover, Some(pane));
                self.refresh_look();
            }
            None => {
                // The restack may have taken the pane holding the keyboard out of its view and
                // put it back, which puts the keyboard down.
                if let Some(pane) = held
                    .and_then(|id| container.pane(id))
                    .filter(|pane| !pane.isHidden())
                {
                    let _ = pane.focus();
                }
                self.refresh_look();
            }
        }
        self.layout_changed();
    }

    /// ⌥⌘↩: the focused pane floats, or docks if it floats. A beep when the layers refuse (the
    /// flat area's only pane, no room to dock); the move's own refusals beep for themselves.
    pub(crate) fn float_or_dock(&self) {
        let pane = self.focused_pane().id();
        let wanted = if self.ivars().container.floating(pane) {
            self.dock_move(pane)
        } else {
            self.float_move(pane, None, None)
        };
        match wanted {
            Some(wanted) => {
                self.relayer(wanted);
            }
            None => crate::sheets::beep(),
        }
    }

    /// The move that floats flat pane `pane` ([`Move::Float`]): a card of its own in front, where
    /// its place is and as the wish (`at`, `size`; fractions of the tab) says — if the layers
    /// let it ([`SplitView::floated`]): not the flat area's only pane.
    fn float_move(
        &self,
        pane: u64,
        at: Option<(f64, f64)>,
        size: Option<(f64, f64)>,
    ) -> Option<Move> {
        let layers = self.ivars().container.floated(pane, at, size)?;
        Some(Move::Float { pane, layers })
    }

    /// The move that docks floating pane `pane` ([`Move::Dock`], the place [`Layers::dock`]
    /// decides), if the layers let it ([`SplitView::docked`]): beside the flat pane the
    /// keyboard is in, or was in before it went to a card.
    fn dock_move(&self, pane: u64) -> Option<Move> {
        let container = &self.ivars().container;
        // A card that fills the tab docks from the place it has, not from the tab's whole.
        self.set_card_zoom(None);
        let focused = self.focused_pane().id();
        let beside = if container.floating(focused) {
            self.ivars().back.get()
        } else {
            focused
        };
        let layers = container.docked(pane, beside)?;
        Some(Move::Dock { pane, layers })
    }

    /// A float or a dock as the move the application plans and carries out
    /// ([`AppDelegate::make_move`]). Taking a pane's view out of its layer puts the keyboard
    /// down, so the pane that held it takes it again once the move is made.
    fn relayer(&self, wanted: Move) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        let held = self.responder_pane().map(|pane| pane.id());
        if !window.make_move(wanted) {
            return false;
        }
        if let Some(pane) = held.and_then(|id| self.ivars().container.pane(id)) {
            let _ = pane.focus();
        }
        self.refresh_look();
        true
    }

    /// `bateri move p9 --float [--at X,Y] [--size W,H]`: flat pane `pane` floats, where and as big
    /// as the wish says (fractions of the tab; none: [`Layers::float_out`]'s own). The keyboard
    /// stays in the pane that held it. `false` when the layers refuse (the flat area's only pane,
    /// a pane that does not stand in it) or the move is not made.
    pub(crate) fn float_pane(
        &self,
        pane: u64,
        at: Option<(f64, f64)>,
        size: Option<(f64, f64)>,
    ) -> bool {
        self.float_move(pane, at, size)
            .is_some_and(|wanted| self.relayer(wanted))
    }

    /// `bateri move p9 --dock`: floating pane `pane` docks where [`Layers::dock`] puts it, as ⌥⌘↩
    /// does. `false` when there is no room or it does not float.
    pub(crate) fn dock_pane(&self, pane: u64) -> bool {
        self.dock_move(pane)
            .is_some_and(|wanted| self.relayer(wanted))
    }

    /// `bateri move p9 --beside p3 --right` with `p9` floating and `p3` in the flat area of its
    /// tab: `pane` docks beside `leaf`, on `side` ([`Layers::dock_beside`]). `false` when there
    /// is no room there.
    pub(crate) fn dock_pane_beside(&self, pane: u64, leaf: u64, side: Direction) -> bool {
        self.set_card_zoom(None);
        let Some(layers) = self.ivars().container.docked_beside(pane, leaf, side) else {
            return false;
        };
        self.relayer(Move::Dock { pane, layers })
    }

    /// `bateri move p9 --at X,Y`, `--size W,H`: floating pane `pane`'s card moves or changes its
    /// size ([`SplitView::reframe_card`]). `false` when nothing changed.
    pub(crate) fn reframe_pane(
        &self,
        pane: u64,
        at: Option<(f64, f64)>,
        size: Option<(f64, f64)>,
    ) -> bool {
        self.set_card_zoom(None);
        let changed = self.ivars().container.reframe_card(pane, at, size);
        if changed {
            self.layout_changed();
        }
        changed
    }

    /// Window ▸ New Floating Pane: a new pane floating in front, from the focused pane
    /// (`AppDelegate::open_floating`: directory, point-size delta, theme and remote line from
    /// it). The zoom stays: it is the flat area's.
    pub(crate) fn new_floating(&self) {
        let Some(app) = app::delegate(self.mtm()) else {
            return;
        };
        let from = self.focused_pane();
        if let Some(this) = app.tab(self.id()) {
            app.open_floating(&this, &from);
        }
    }

    /// A new floating pane in front — `at`, `size` as [`Layers::open`] reads them — with its
    /// session opened and the keyboard. The order is [`Self::add_pane`]'s; the pane is laid
    /// out in its card before it starts, so its shell's first size is the final one. If the
    /// session cannot be born the pane is taken apart again and the error goes to the caller.
    pub(crate) fn add_floating(
        &self,
        mtm: MainThreadMarker,
        launch: embed::Config,
        at: Option<(f64, f64)>,
        size: Option<(f64, f64)>,
    ) -> Result<(), String> {
        self.add_floating_with(mtm, launch, at, size, true, false)
            .map(drop)
    }

    /// [`Self::add_floating`] for a pane that is asked for (`bateri split --float`): the keyboard
    /// goes to it only if `focus`, and stays where it was otherwise. With `minimized` it is born a
    /// capsule (`--minimized`): its card is never seen, its shell still starts at the size the card
    /// has, and it takes no keyboard (`focus` is false then). The new pane is returned.
    pub(crate) fn add_floating_with(
        &self,
        mtm: MainThreadMarker,
        launch: embed::Config,
        at: Option<(f64, f64)>,
        size: Option<(f64, f64)>,
        focus: bool,
        minimized: bool,
    ) -> Result<Retained<TerminalPane>, String> {
        debug_assert!(!(focus && minimized), "a capsule takes no keyboard");
        let container = &self.ivars().container;
        let held = self.responder_pane().map(|pane| pane.id());
        let pane = embed::open(mtm, initial_rect(), launch).map_err(|e| e.to_string())?;
        if !container.open_card(&pane, at, size, minimized) {
            drop(pane.begin_close());
            return Err("no room for the pane".to_owned());
        }
        pane.observe_frame();
        if let Err(e) = pane.start(mtm) {
            drop(pane.begin_close());
            let _ = container.remove_pane(pane.id());
            drop(container.detach(pane.id()));
            return Err(format!("could not start the shell: {e}"));
        }
        if minimized {
            // Hidden since its card opened as a capsule: its frames stop now that its link is there
            // ([`SplitView::set_cards`] does the same for a card that goes into its capsule).
            pane.refresh_visibility();
        }
        if focus {
            self.focus_pane(&pane);
        } else if let Some(keeper) = held.and_then(|id| container.pane(id)) {
            // Putting the card's views in front takes the first responder down: it goes back.
            let _ = keeper.focus();
        }
        self.layout_changed();
        Ok(pane)
    }

    /// A layout edge, for the layout on disk (`AppDelegate::layout_changed`).
    pub(crate) fn layout_changed(&self) {
        if let Some(app) = app::delegate(self.mtm()) {
            app.layout_changed();
        }
    }

    /// Whether the focused pane can be split on `axis`: both
    /// halves' grids must pass the smallest pane limit
    /// ([`TerminalPane::grid_fits`]). Since the new pane inherits the focused
    /// one's point-size delta the measure is from the focused one's cell.
    pub(crate) fn can_split(&self, axis: Axis) -> bool {
        let pane = self.focused_pane();
        self.ivars()
            .container
            .halves(pane.id(), axis)
            .is_some_and(|(first, second)| pane.grid_fits(first) && pane.grid_fits(second))
    }

    /// ⌘D / ⇧⌘D: a new split from the focused pane — the application builds
    /// the birth package (`AppDelegate::open_split`: directory, point-size
    /// delta, theme and remote line from the focused one). A
    /// no-op if it would drop below the limit.
    pub(crate) fn split(&self, axis: Axis) {
        // The zoom is dropped first: the split's limit is asked from
        // the layout without zoom (`can_split`) and the new pane must be visible. A floating
        // pane splits inside its card, over the zoom.
        if !self.ivars().container.floating(self.focused_pane().id()) {
            self.set_zoom(None);
        }
        if !self.can_split(axis) {
            return;
        }
        let Some(app) = app::delegate(self.mtm()) else {
            return;
        };
        let from = self.focused_pane();
        if let Some(this) = app.tab(self.id()) {
            app.open_split(&this, &from, axis, None);
        }
    }

    /// The palette's ⌥⏎ on a command or a server: Split Right with `start`'s line on the new
    /// pane's prompt, left waiting or (a server's `ssh`) run — beside the focused pane, below it when beside does not fit
    /// ([`bt_shell_common::palette::beside`]). `false` when neither fits: the caller opens a tab
    /// instead.
    pub(crate) fn split_with_line(&self, start: &app::Start) -> bool {
        use bt_shell_common::palette::{Beside, beside};
        if !self.ivars().container.floating(self.focused_pane().id()) {
            self.set_zoom(None);
        }
        let axis = match beside(
            self.can_split(Axis::Horizontal),
            self.can_split(Axis::Vertical),
        ) {
            Beside::Right => Axis::Horizontal,
            Beside::Down => Axis::Vertical,
            Beside::NewTab => return false,
        };
        let Some(app) = app::delegate(self.mtm()) else {
            return false;
        };
        let from = self.focused_pane();
        let Some(this) = app.tab(self.id()) else {
            return false;
        };
        app.open_split(&this, &from, axis, Some(start));
        true
    }

    /// A pane a program on a server asked for, put in the places `tree` lays out (the plan of
    /// [`SplitView::plan_agent_pane`]) at the size `landing` says, so that its terminal's first
    /// size is the final one. **The keyboard stays where it is and so does the zoom**: the user
    /// did not ask for this pane, and a zoomed tab keeps showing what it showed — the pane is
    /// born behind it. The order is [`Self::add_pane`]'s; the pane then learns what the tab's
    /// panes know about being on screen or not, the way a pane that moves in does
    /// ([`Self::receive`]). `focus` (`--focus`) gives it the keyboard afterwards.
    pub(crate) fn add_planned_pane(
        &self,
        mtm: MainThreadMarker,
        launch: embed::Config,
        tree: Tree,
        landing: crate::split::Rect,
        focus: bool,
    ) -> Result<Retained<TerminalPane>, String> {
        let container = &self.ivars().container;
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(landing.width, landing.height),
        );
        let pane = embed::open(mtm, frame, launch).map_err(|e| e.to_string())?;
        // What the motion starts from is taken while the panes stand as they did.
        let start = container.planned_begins();
        if !container.receive_planned(tree, std::slice::from_ref(&pane)) {
            drop(pane.begin_close());
            return Err("no room for the pane".to_owned());
        }
        pane.observe_frame();
        if let Err(e) = pane.start(mtm) {
            drop(pane.begin_close());
            let _ = container.remove_pane(pane.id());
            drop(container.detach(pane.id()));
            return Err(format!("could not start the shell: {e}"));
        }
        // Behind a zoom, or in a tab that is not on screen, its link sleeps with the others.
        self.apply_visibility(self.window_visible());
        // On screen it is told the window's key state, as the tab's other panes were: the
        // keyboard is a separate question, and a pane told "not key" in a key window draws a
        // hollow caret after the user clicks into it, until the window next becomes key.
        if container.isHiddenOrHasHiddenAncestor() {
            pane.leave_screen();
        } else {
            pane.apply_focus(self.ns_window().is_some_and(|window| window.isKeyWindow()));
        }
        pane.refresh_geometry();
        if focus {
            self.focus_pane(&pane);
        } else {
            self.refresh_look();
        }
        self.layout_changed();
        if let Some(app) = app::delegate(mtm) {
            app.refresh_dock_tile();
        }
        // Last: the panes stand as they will. The keyboard and the zoom stayed where they were
        // (a zoom keeps the motion from starting: the pane is born behind it).
        if let Some(start) = start {
            container.split_plays(start, pane.id());
        }
        Ok(pane)
    }

    /// Puts the new pane in `target`'s second half on `axis`, opens its
    /// session and gives it the keyboard. The order is required: the pane's
    /// `start` reads the scale from the window, so it is first attached to
    /// the container; the frame observer after layout. If the session cannot
    /// be born the pane is taken apart again — no sessionless leaf remains —
    /// and the error goes to the caller.
    pub(crate) fn add_pane(
        &self,
        mtm: MainThreadMarker,
        launch: embed::Config,
        target: u64,
        axis: Axis,
    ) -> Result<(), String> {
        let container = &self.ivars().container;
        let (_, half) = container
            .halves(target, axis)
            .ok_or_else(|| "no pane to split".to_owned())?;
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), half);
        let pane = embed::open(mtm, frame, launch).map_err(|e| e.to_string())?;
        // What the motion starts from is taken while the panes stand as they did.
        let start = container.split_begins(target);
        if !container.insert(target, axis, &pane) {
            return Err("no pane to split".to_owned());
        }
        pane.observe_frame();
        if let Err(e) = pane.start(mtm) {
            drop(pane.begin_close());
            let _ = container.remove_pane(pane.id());
            drop(container.detach(pane.id()));
            return Err(format!("could not start the shell: {e}"));
        }
        self.focus_pane(&pane);
        // Last: the panes stand as they will and the focus frame is round the new pane.
        if let Some(start) = start {
            container.split_plays(start, pane.id());
        }
        Ok(())
    }

    /// Closes only the pane `id`, **without asking** (the shell's exit, a
    /// confirmed question). If it is the last pane, the tab's closing
    /// ([`TerminalWindow::close_tab_now`]; the window's own in its last tab).
    ///
    /// If the focused pane is closing the focus goes to the neighbour in the
    /// tree ([`Removal::Removed`]) and **before the teardown**: taking apart
    /// the view that carries the first responder would leave the window
    /// without a responder. The keyboard goes with it only if it was the
    /// closing pane's ([`handover`]): a pane closing in a background tab
    /// moves that tab's memory, never the window's first responder. The
    /// closing is the pane's own sequence ([`TerminalPane::begin_close`], not
    /// waited on); the Dock icon's total again, because the closed pane's
    /// queue is gone.
    pub(crate) fn close_pane(&self, id: u64) {
        let container = &self.ivars().container;
        let Some(pane) = container.pane(id) else {
            return;
        };
        // The inspectors of the pane go first, before it leaves its place: a card of theirs that
        // stood beside the last pane of the flat area would take the area when it went. Theirs
        // is a closing inside this one: only the outermost plays the motion.
        let inside = self.ivars().inside_close.replace(true);
        for inspector in crate::inspector::inspectors_of(id) {
            if container.pane(inspector).is_some() {
                self.close_pane(inspector);
            }
        }
        self.ivars().inside_close.set(inside);
        // What the motion starts from is taken while the panes stand as they did.
        let start = if inside {
            None
        } else {
            container.close_begins(id)
        };
        let handover = self.handover(id);
        let floating = container.floating(id);
        match container.remove_pane(id) {
            Gone::Missing => {}
            Gone::Last => {
                if let Some(window) = self.window() {
                    window.close_tab_now(self.id());
                }
            }
            gone @ (Gone::Closed { .. } | Gone::Landed { .. }) => {
                // The zoom is the flat area's: a floating pane's closing leaves it as it is.
                if !floating {
                    self.set_zoom(None);
                }
                let next = match gone {
                    Gone::Closed { focus: Some(focus) } | Gone::Landed { focus } => {
                        container.pane(focus)
                    }
                    _ => self.fallback_pane(id),
                };
                self.hand_over(handover, next);
                // Closed by the user (or by its program's end, which leaves
                // nothing to end): a terminal a server keeps for it goes with it.
                pane.end_kept_terminal();
                drop(pane.begin_close());
                drop(container.detach(id));
                // A card that came down whole shows panes that were hidden under a minimized
                // card, or the other way round: their frames follow.
                container.apply_visibility(self.window_visible());
                self.refresh_title();
                self.refresh_look();
                if let Some(app) = app::delegate(self.mtm()) {
                    app.refresh_dock_tile();
                    app.layout_changed();
                }
                // Last: the panes stand as they will, the keyboard is with the one that has it
                // and the pane is gone.
                if matches!(gone, Gone::Closed { .. })
                    && let Some(start) = start
                {
                    container.close_plays(start);
                }
            }
        }
    }

    /// The focused pane and its neighbour toward `direction`, the two a
    /// swap trades; `None` at the edge.
    pub(crate) fn swap_toward(&self, direction: Direction) -> Option<(u64, u64)> {
        let from = self.focused_pane().id();
        let to = self.ivars().container.neighbour(from, direction)?;
        Some((from, to))
    }

    /// Panes `a` and `b` trade places ([`SplitView::swap`]); the zoom is
    /// dropped first, a swap is a layout change the user should see. `false`
    /// if a pane would have to be smaller than its smallest in the other's
    /// place.
    pub(crate) fn swap(&self, a: u64, b: u64) -> bool {
        // The zoom is the flat area's: two panes of a card trading places leave it as it is.
        if !self.ivars().container.floating(a) {
            self.set_zoom(None);
        }
        // Two panes of a card trading places are put back in the stack, which puts the keyboard
        // down if one of them held it.
        let held = self.responder_pane().map(|pane| pane.id());
        let done = self.ivars().container.swap(a, b);
        if done && let Some(pane) = held.and_then(|id| self.ivars().container.pane(id)) {
            let _ = pane.focus();
        }
        done
    }

    /// The panes take the places of `tree`, which holds exactly this tab's
    /// panes — one let go beside another or at the window's edge
    /// ([`SplitView::rearrange`]). The zoom is dropped first: a move is a
    /// layout change the user should see. `false` and nothing changes if the
    /// tree is not these panes or a pane would be left below its smallest.
    pub(crate) fn rearrange(&self, tree: Tree) -> bool {
        self.set_zoom(None);
        self.ivars().container.rearrange(tree)
    }

    /// Where `incoming` (the tree of `moving`) would land if it joined this
    /// tab beside its focused pane, on `side` ([`SplitView::plan_beside`]).
    /// `None` when not even the whole area has room. The panes are asked
    /// about **before** they leave their tab.
    pub(crate) fn plan_beside(
        &self,
        side: Direction,
        incoming: &Tree,
        moving: &[Retained<TerminalPane>],
    ) -> Option<Placement> {
        let leaf = self.focused_pane().id();
        self.ivars()
            .container
            .plan_beside(leaf, side, incoming, moving)
    }

    /// Pane `id` leaves the tab for another (not its last: a tab's only pane
    /// is the tab, [`Self::drain`]) — **moved, not closed**: its shell, its
    /// questions and its programs go on. Its questions are lowered while it
    /// still stands here ([`sheets::lift`]), the focus goes to its neighbour
    /// first when it had it (the window must not be left without a
    /// responder, as in [`Self::close_pane`], and the keyboard only if it was
    /// the pane's, [`handover`]) and the zoom drops. `None` if it is not here
    /// or is the last.
    pub(crate) fn release_pane(&self, id: u64) -> Option<Retained<TerminalPane>> {
        let container = &self.ivars().container;
        let pane = container.pane(id)?;
        if container.panes().len() < 2 {
            return None;
        }
        let handover = self.handover(id);
        if !container.floating(id) {
            self.set_zoom(None);
        }
        let next = match container.remove_pane(id) {
            Gone::Closed { focus: Some(focus) } | Gone::Landed { focus } => container.pane(focus),
            Gone::Closed { focus: None } => self.fallback_pane(id),
            Gone::Last | Gone::Missing => return None,
        };
        sheets::lift(&pane);
        self.hand_over(handover, next);
        let released = container.detach(id)?;
        container.apply_visibility(self.window_visible());
        self.refresh_title();
        self.refresh_look();
        Some(released)
    }

    /// Every pane leaves — the tab has left the window's order and is
    /// thrown away, its panes carried on elsewhere ([`Self::release_pane`]'s
    /// way for all of them): questions lowered, then the panes out in tree
    /// order, then the tab's question owner taken apart. The tab must not be
    /// asked for its focused pane afterwards.
    pub(crate) fn drain(&self) -> Vec<Retained<TerminalPane>> {
        let container = &self.ivars().container;
        for pane in container.panes() {
            sheets::lift(&pane);
        }
        let panes = container.drain();
        sheets::dismantle(container);
        panes
    }

    /// Panes arrive in this tab as `tree` lays them out ([`Placement::tree`]
    /// of a plan, [`Self::plan_beside`]): they join the container at their
    /// final size, are told they are this tab's ([`PaneHost::rehomed`]) and
    /// their ended-command counts are taken as seen, so what ended before
    /// the move is not news here. A tab not on screen puts them off screen
    /// like its own; one on screen shows them. The keyboard stays where it
    /// is: giving it to a pane here is the caller's ([`Self::focus_pane`] on
    /// screen, [`Self::pane_focused`] off it).
    pub(crate) fn receive(&self, panes: &[Retained<TerminalPane>], tree: Tree) -> bool {
        self.set_zoom(None);
        if !self.ivars().container.receive(tree, panes) {
            return false;
        }
        self.received(panes);
        true
    }

    /// [`Self::receive`] for a tab whose floating cards change too: `layers` hold exactly this
    /// tab's panes and `panes` — an Undo Move that gives a tab its floating panes back, a pane
    /// that floats or docks.
    pub(crate) fn receive_layers(&self, panes: &[Retained<TerminalPane>], layers: Layers) -> bool {
        self.set_zoom(None);
        if !self.ivars().container.receive_layers(layers, panes) {
            return false;
        }
        self.received(panes);
        true
    }

    /// What panes that arrived (or were laid out again) learn: whose they are, that what ended
    /// before is not news, whether they are on screen and where they stand.
    fn received(&self, panes: &[Retained<TerminalPane>]) {
        for pane in panes {
            pane.host().rehomed(pane.id(), self.id());
            self.take_as_seen(pane);
        }
        self.apply_visibility(self.window_visible());
        let key = self.ns_window().is_some_and(|window| window.isKeyWindow());
        let shown = !self.ivars().container.isHiddenOrHasHiddenAncestor();
        for pane in panes {
            if shown {
                pane.apply_focus(key);
            } else {
                pane.leave_screen();
            }
            pane.refresh_geometry();
        }
        self.refresh_look();
    }

    /// `pane`'s ended-command counts so far are seen: the baseline the next
    /// read ([`Self::observe_ends`]) compares with.
    fn take_as_seen(&self, pane: &TerminalPane) {
        let Some(activity) = pane.session().map(|session| session.activity()) else {
            return;
        };
        self.ivars().tallies.borrow_mut().push((
            pane.id(),
            Tally {
                finished: activity.finished,
                failed: activity.failed,
            },
        ));
    }

    /// The window writes the titles again — this tab's in the bar and, if it
    /// is the selected one, the window's ([`TerminalWindow::refresh_title`])
    /// — the pane's title news and the focus change.
    pub(crate) fn refresh_title(&self) {
        if let Some(window) = self.window() {
            window.refresh_title();
        }
    }

    /// The title the window shows for this tab: the **focused** pane's
    /// session title; while an upload flows `↑ N% · ` in front
    /// (`upload::titled_as`; `↓` while only downloads flow; the arrow and
    /// percentage from the pane's queue). `None` while there is no session
    /// yet — the window keeps what it shows. The window's own title and a
    /// single tab's bar read this.
    pub(crate) fn title(&self) -> Option<String> {
        let pane = self.focused_pane();
        let session = pane.session()?;
        let prefix = pane.upload_title_prefix();
        let title = self.name().unwrap_or_else(|| session.title());
        Some(upload::titled_as(prefix, &title))
    }

    /// The title a tab shows among several — its name, else the focused
    /// pane's session title — where an upload is not a prefix (the bar shows
    /// the tab's own title; the window's title keeps the prefix). The card,
    /// the Show All Tabs list and VoiceOver read this too. `None` while there
    /// is no session yet.
    pub(crate) fn session_title(&self) -> Option<String> {
        let title = self.automatic_title()?;
        Some(self.name().unwrap_or(title))
    }

    /// What the bar says of this tab, from one reading of its pane's title: the title ([`Self::title`]
    /// for a single tab, [`Self::session_title`] among several), how many bytes at its end are the
    /// place a row says more quietly (none for a tab with its own name) and the server the focused
    /// pane stands on. Nothing while there is no session yet.
    pub(crate) fn heading(&self, single: bool) -> TabHeading {
        let pane = self.focused_pane();
        let Some(said) = pane.session().map(|session| session.pane_title()) else {
            return TabHeading::default();
        };
        let name = self.name();
        let place_len = if name.is_some() { 0 } else { said.place_len() };
        let own = name.unwrap_or_else(|| said.whole());
        TabHeading {
            title: Some(if single {
                upload::titled_as(pane.upload_title_prefix(), &own)
            } else {
                own
            }),
            place_len,
            view: said.view,
            server: said.server,
        }
    }

    /// What a group made for this tab starts as, whatever the tab is called: where it stands.
    pub(crate) fn group_seed(&self) -> Option<String> {
        let title = self.focused_pane().session()?.pane_title();
        Some(title.group_seed().to_owned())
    }

    /// The title the focused pane's session reports, whatever the tab is
    /// called: what a name is measured against ([`tabs::custom_name`]) and
    /// what comes back when the name goes. `None` while there is no session.
    pub(crate) fn automatic_title(&self) -> Option<String> {
        Some(self.focused_pane().session()?.title())
    }

    /// The tab leaves the screen (another one is selected): its panes are
    /// no longer the user's — focus off, and what floats over a pane or
    /// follows the pointer goes, since nothing would close it while hidden:
    /// the popovers, the ⌘-hovered link, the scroll bar's hover and the
    /// upload buttons' hover. A question up in the tab leaves with it, still
    /// open ([`sheets::hide_owner`]). Called after the container is hidden.
    pub(crate) fn leave_screen(&self) {
        for pane in self.panes() {
            pane.leave_screen();
        }
        sheets::hide_owner(self.container());
    }

    /// The tab came on screen (selected): a question left up when it went
    /// comes back ([`sheets::show_owner`]), and one its panes asked while it
    /// was in the background opens now ([`Self::open_parked`]). Called once
    /// the container is shown.
    pub(crate) fn shown(&self) {
        sheets::show_owner(self.container());
        self.open_parked();
    }

    /// A question one of the panes parked opens, if nothing is in its way
    /// ([`sheets::open_parked`]) — the tab coming on screen, and the
    /// window's own question ending.
    pub(crate) fn open_parked(&self) {
        for pane in self.panes() {
            sheets::open_parked(&pane);
        }
    }

    /// What the tab's chip shows left of its title — the most urgent of its
    /// signals (`tabs::indicator`), which are its panes' together
    /// ([`Signals::union`]; [`Self::signals_of`] says what a pane's are). The
    /// tab adds its own memory of what ended unseen ([`TabIvars::unseen`]): a
    /// pane that closed with its tick on it leaves the tick on the tab.
    pub(crate) fn indicator(&self) -> Option<Indicator> {
        tabs::indicator(self.signals())
    }

    /// What the tab reports, all of it: the panes' signals together plus the tab's own memory of
    /// what ended unseen. The chip reads one indicator off it ([`Self::indicator`]); a group's
    /// header reads another off all its tabs' together (`tabs::group_indicator`), which a tab's
    /// one indicator could not give — a failure under a running command would be lost.
    pub(crate) fn signals(&self) -> Signals {
        let Unseen {
            finished, failed, ..
        } = self.ivars().unseen.get();
        let (hidden, away) = (self.hidden(), self.away());
        let mut all = Signals::union(
            self.panes()
                .iter()
                .map(|pane| self.signals_of(pane, hidden, away)),
        );
        all.finished |= finished;
        all.failed |= failed;
        all
    }

    /// Whether the tab is off the screen (its container hidden, or an ancestor's).
    fn hidden(&self) -> bool {
        self.container().isHiddenOrHasHiddenAncestor()
    }

    /// Whether the tab is not the one on screen in its window.
    fn away(&self) -> bool {
        self.window()
            .is_some_and(|window| !window.is_selected(self.id()))
    }

    /// What one pane of the tab reports (`hidden`: [`Self::hidden`], `away`: [`Self::away`], read
    /// once for all the panes): a question of its own that waits for an answer the user cannot see
    /// ([`sheets::pane_waiting`], or a program that reported itself blocked while the tab is
    /// away, [`Self::program_blocked`]), a command running in it ([`pane_running`]), a command or
    /// transfer of it that ended while the tab was away ([`TabIvars::ends`]) and a transfer
    /// flowing in it.
    fn signals_of(&self, pane: &TerminalPane, hidden: bool, away: bool) -> Signals {
        let unseen = self.unseen_of(pane.id());
        Signals {
            question: sheets::pane_waiting(pane, hidden) || (away && program_blocked(pane)),
            running: pane_running(pane).is_some(),
            failed: unseen.failed,
            finished: unseen.finished,
            uploading: pane.upload_title_prefix().is_some(),
        }
    }

    /// What pane `id`'s own ends have left on it.
    fn unseen_of(&self, id: u64) -> Unseen {
        self.ivars()
            .ends
            .borrow()
            .iter()
            .find(|(pane, _)| *pane == id)
            .map_or_else(Unseen::default, |(_, unseen)| *unseen)
    }

    /// What the tab's chip draws before its title: the program the focused pane runs and, when
    /// the tab holds more panes, the deck behind it (`tabs::deck_edges`). While the chip shows a
    /// command that ended unseen (`indicator` is its tick or its dot) the program is the one that
    /// ended — the pane has fallen back to its prompt by now, and "what finished" is what the
    /// tick is of ([`Unseen::kind`]).
    pub(crate) fn emblem(&self, indicator: Option<Indicator>) -> Emblem {
        let ended = matches!(indicator, Some(Indicator::Finished | Indicator::Failed))
            .then(|| self.ivars().unseen.get().kind())
            .flatten();
        // The keyboard in a tool of bateri's (the page inspector) is the tab's still: the chip says
        // what the pane the tool looks at runs, and the tool is no card of the deck.
        let focused = self.focused_pane();
        let shown = focused
            .inspected()
            .and_then(|id| self.ivars().container.pane(id))
            .unwrap_or(focused);
        let panes = self.panes().iter().filter(|pane| !pane.is_tool()).count();
        Emblem {
            kind: ended.unwrap_or_else(|| shown.program_kind()),
            edges: tabs::deck_edges(panes),
            // The program's own icon while its view is up: the program, not the process that
            // runs it. An ended command's mark is the command's.
            face: ended.is_none().then(|| shown.view_face()).flatten(),
        }
    }

    /// How long the tab's running command has run — the focused pane's if
    /// one runs there, else the first running pane's in tree order; `None`
    /// when no pane runs one (`Session::activity`). A pane on the alternate
    /// screen counts as running none (`tabs::ring_running`): a full-screen
    /// program gets no ring. The ring's turn and the bar's clock come
    /// from it; the summary card reads the pane itself. A leaf lock and an
    /// atomic per pane, no `Term` — the screen is the one the terminal is on
    /// now ([`pane_running`]).
    pub(crate) fn running_for(&self) -> Option<Duration> {
        pane_running(&self.focused_pane())
            .or_else(|| self.panes().iter().find_map(|pane| pane_running(pane)))
    }

    /// A transfer flowing in any of the tab's panes: its direction (the
    /// focused pane's, else the first flowing one's — the title prefix's
    /// arrow), the percentage the title shows and the fraction of all of
    /// them together for the chip's underline; `None` when nothing flows.
    pub(crate) fn upload(&self) -> Option<Upload> {
        let panes = self.panes();
        let focused = self.focused_pane();
        let (arrow, percent) = focused
            .upload_title_prefix()
            .or_else(|| panes.iter().find_map(|pane| pane.upload_title_prefix()))?;
        let (sent, total) = panes
            .iter()
            .filter(|pane| pane.upload_title_prefix().is_some())
            .filter_map(|pane| pane.upload_totals())
            .fold((0u64, 0u64), |(sent, total), (s, t)| {
                (sent.saturating_add(s), total.saturating_add(t))
            });
        let fraction = if total == 0 {
            f64::from(percent) / 100.0
        } else {
            sent as f64 / total as f64
        };
        Some(Upload {
            down: arrow == "↓",
            percent,
            fraction: fraction.clamp(0.0, 1.0),
        })
    }

    /// The work of a program in the tab that says how far it is, and how it ended once it is over
    /// ([`tabs::Filled`]): the chip fills its ground by it as it does for a transfer. A leaf lock
    /// for each pane (`Session::activity`).
    pub(crate) fn work(&self) -> Work {
        let panes: Vec<PaneWork> = self
            .panes()
            .iter()
            .filter_map(|pane| {
                let activity = pane.session()?.activity();
                Some(PaneWork {
                    pane: pane.id(),
                    percent: activity.program.and_then(|program| program.progress),
                    worked: activity.worked,
                })
            })
            .collect();
        let filled = &self.ivars().filled;
        let mut now = filled.get();
        let sending = self.upload().is_some();
        let work = now.read(&panes, self.focused_pane().id(), sending);
        filled.set(now);
        work
    }

    /// The focused pane's marked host, for the server's colour on the chip and the
    /// card; `HostMark::None` locally and for an unmarked host
    /// (`Session::remote_mark`, the dock's mapping).
    pub(crate) fn host_mark(&self) -> HostMark {
        self.remote_mark().map_or(HostMark::None, |(_, mark)| mark)
    }

    /// A command started or ended in one of the panes
    /// ([`PaneHost::activity_changed`]): what ended while the tab was not
    /// selected marks it ([`Unseen::observe`]), and the bar draws the tab's
    /// indicator again. The selection is the window's
    /// (`TerminalWindow::is_selected`) — a selected tab in a window behind
    /// another gets no mark.
    pub(crate) fn activity_changed(&self) {
        let Some(window) = self.window() else {
            return;
        };
        self.observe_ends(window.is_selected(self.id()));
        window.refresh_bar();
    }

    /// A transfer queue of pane `pane` ended ([`PaneHost::upload_ended`]): what ended while the
    /// tab was not selected marks it like a command's end ([`Unseen::observe_transfer`] — the
    /// tick or dot is of the program the pane runs now), and the bar plays the end of the tab's
    /// fill once ([`TerminalWindow::transfer_ended`]), selected or not.
    pub(crate) fn upload_ended(&self, pane: u64, finish: Finish) {
        let Some(window) = self.window() else {
            return;
        };
        let ran = self
            .panes()
            .iter()
            .find(|candidate| candidate.id() == pane)
            .map_or_else(|| self.focused_pane().program_kind(), |p| p.program_kind());
        let selected = window.is_selected(self.id());
        let mut unseen = self.ivars().unseen.get();
        unseen.observe_transfer(finish, selected, ran);
        self.ivars().unseen.set(unseen);
        let mut ends = self.ivars().ends.borrow_mut();
        match ends.iter_mut().find(|(id, _)| *id == pane) {
            Some((_, mine)) => mine.observe_transfer(finish, selected, ran),
            None => {
                let mut mine = Unseen::default();
                mine.observe_transfer(finish, selected, ran);
                ends.push((pane, mine));
            }
        }
        drop(ends);
        window.transfer_ended(self.id(), finish);
    }

    /// A program in pane `pane` asked the user for a look (`bateri notify`): a tab that is not the
    /// one on screen is marked with the tick until it is selected ([`Unseen::noted`]), the pane's
    /// own entry too, and the bar draws it.
    pub(crate) fn news_from(&self, pane: u64) {
        let Some(window) = self.window() else {
            return;
        };
        let ran = self
            .panes()
            .iter()
            .find(|candidate| candidate.id() == pane)
            .map_or_else(|| self.focused_pane().program_kind(), |p| p.program_kind());
        let selected = window.is_selected(self.id());
        let mut unseen = self.ivars().unseen.get();
        unseen.noted(selected, ran);
        self.ivars().unseen.set(unseen);
        let mut ends = self.ivars().ends.borrow_mut();
        match ends.iter_mut().find(|(id, _)| *id == pane) {
            Some((_, mine)) => mine.noted(selected, ran),
            None => {
                let mut mine = Unseen::default();
                mine.noted(selected, ran);
                ends.push((pane, mine));
            }
        }
        drop(ends);
        window.refresh_bar();
    }

    /// The user saw the tab: its ends so far are seen and its tick or dot
    /// goes. The window's switch calls it for the tab coming on screen —
    /// before the bar is drawn — and for the one leaving it: an end whose
    /// news is still in the main queue behind the switch happened on screen.
    pub(crate) fn look(&self) {
        self.observe_ends(true);
        let mut unseen = self.ivars().unseen.get();
        unseen.looked();
        self.ivars().unseen.set(unseen);
        for (_, mine) in self.ivars().ends.borrow_mut().iter_mut() {
            mine.looked();
        }
    }

    /// Reads every pane's ended-command counts against the ones last seen,
    /// marks what ended unseen and keeps the new counts — a closed pane's
    /// entry goes with it.
    fn observe_ends(&self, selected: bool) {
        let mut unseen = self.ivars().unseen.get();
        let mut tallies = self.ivars().tallies.borrow_mut();
        let mut ends = self.ivars().ends.borrow_mut();
        let mut next = Vec::new();
        let mut next_ends = Vec::new();
        for pane in self.panes() {
            let Some(activity) = pane.session().map(|session| session.activity()) else {
                continue;
            };
            let now = Tally {
                finished: activity.finished,
                failed: activity.failed,
            };
            let seen = tallies
                .iter()
                .find(|(id, _)| *id == pane.id())
                .map_or(Tally::default(), |(_, tally)| *tally);
            // What it ran is read when the end is noticed: the pane is at its prompt by now.
            let ended = if now == seen {
                Kind::Shell
            } else {
                pane.ended_kind()
            };
            unseen.observe(seen, now, selected, ended);
            let mut mine = ends
                .iter()
                .find(|(id, _)| *id == pane.id())
                .map_or_else(Unseen::default, |(_, mine)| *mine);
            mine.observe(seen, now, selected, ended);
            next.push((pane.id(), now));
            next_ends.push((pane.id(), mine));
        }
        *tallies = next;
        *ends = next_ends;
        self.ivars().unseen.set(unseen);
    }

    /// What the tab's summary card tells, from the focused pane: its title,
    /// directory (`host:path` remotely), newest command, transfer and marked
    /// host (`tabs::card_lines` lays them out) — and the map under them, a
    /// tile per pane, one for a tab of one pane ([`Self::card_panes`]). The
    /// newest command's row is read from the grid — a `Term` round, never
    /// on the frame path: when the card opens and, while it is open, when
    /// what the tab's chip shows changes (`tab_bar::TabBar::show`;
    /// `Session::last_block_info`).
    pub(crate) fn card(&self) -> Card {
        let pane = self.focused_pane();
        let session = pane.session();
        let remote = session.and_then(|session| {
            session
                .remote_mark()
                .map(|(host, _)| (host, session.remote_link_directory()))
        });
        let running = session.and_then(|session| session.activity().running);
        let block = session.and_then(|session| session.last_block_info());
        let command = match (running, block) {
            (Some(elapsed), block) => Some(CardCommand::Running {
                command: block
                    .filter(|block| block.running)
                    .map(|block| block.command)
                    .unwrap_or_default(),
                elapsed,
            }),
            (None, Some(block)) if block.running => None,
            (None, Some(block)) => match block.exit {
                Some(0) => Some(CardCommand::Finished {
                    command: block.command,
                    duration: block.duration,
                }),
                Some(exit) => Some(CardCommand::Failed {
                    command: block.command,
                    exit,
                }),
                None => None,
            },
            (None, None) => None,
        };
        let upload = pane.upload_title_prefix().map(|(arrow, percent)| {
            (
                pane.upload_flowing_name().unwrap_or_default(),
                percent,
                arrow == "↓",
            )
        });
        Card {
            title: self.session_title().unwrap_or_else(|| "bateri".to_owned()),
            directory: session.and_then(|session| session.working_directory()),
            home: crate::child::home(),
            remote,
            command,
            upload,
            mark: self.host_mark(),
            // The focused pane's asker, else the first pane a program asked for.
            opened_by: std::iter::once(pane.clone())
                .chain(self.panes())
                .find_map(|pane| pane.opener()),
            // The map is the window's picture, and a capsule is not on it.
            panes: self
                .card_panes()
                .into_iter()
                .filter(|pane| !pane.minimized)
                .collect(),
            aspect: {
                let area = self.container().bounds().size;
                area.height / area.width
            },
        }
    }

    /// Where the focused pane's shell is, in words: its directory with the home as `~`, or
    /// `host:directory` in a remote session ([`tabs::place`], the summary card's line); `None`
    /// while no session says. The command palette's tab rows read it.
    pub(crate) fn place(&self) -> Option<String> {
        Self::place_of(&self.focused_pane())
    }

    /// The folder `pane`'s shell is in, in words and without its host (the home as `~`; a
    /// remote pane's as the server tells it): what the big view searches a pane by.
    fn directory_of(pane: &TerminalPane) -> Option<String> {
        let session = pane.session()?;
        if session.remote_mark().is_some() {
            return Some(session.remote_link_directory()).filter(|directory| !directory.is_empty());
        }
        let home = crate::child::home();
        tabs::place(
            None,
            session.working_directory().as_deref(),
            home.as_deref(),
        )
    }

    /// Where `pane`'s shell is, in words ([`Self::place`]'s rule for any one pane): the big
    /// view names each pane of a tab by it.
    fn place_of(pane: &TerminalPane) -> Option<String> {
        let session = pane.session()?;
        let remote = session
            .remote_mark()
            .map(|(host, _)| (host, session.remote_link_directory()));
        let directory = session.working_directory();
        let home = crate::child::home();
        tabs::place(
            remote
                .as_ref()
                .map(|(host, directory)| (host.as_str(), directory.as_str())),
            directory.as_deref(),
            home.as_deref(),
        )
    }

    /// A picture of each pane the card's map asks for, `(pane id, tile size in points)`, at
    /// `scale` pixels to the point: `TerminalPane::snapshot` for each — none for a pane that is
    /// gone or has not been laid out. The panes of a tab that is not shown answer as well as
    /// the shown ones.
    pub(crate) fn card_shots(
        &self,
        tiles: &[(u64, (f64, f64))],
        scale: f64,
    ) -> Vec<(u64, Option<CFRetained<CGImage>>)> {
        let panes = self.panes();
        tiles
            .iter()
            .map(|&(id, size)| {
                let still = panes
                    .iter()
                    .find(|pane| pane.id() == id)
                    .and_then(|pane| pane.snapshot(size, scale));
                (id, still)
            })
            .collect()
    }

    /// The card is done with its pictures: every pane lets go of what it kept for them.
    pub(crate) fn release_card_shots(&self) {
        for pane in self.panes() {
            pane.release_snapshot();
        }
    }

    /// The card's map: every pane of the tab where it stands in the tab (the split tree's own
    /// proportions, so a zoomed pane does not fold the map, and a floating pane over the panes it
    /// covers; a tab of one pane is a map of one
    /// tile over the whole area), with the program it shows, its name and what it reports — the
    /// tab's indicator rule over the pane's signals alone ([`Self::signals_of`]). While a pane
    /// shows a tick or a dot the program is the one that ended, as the chip's emblem has it
    /// ([`Self::emblem`]). A failed pane's exit code is read from its newest command's row — a
    /// `Term` round, which the card's own read allows.
    /// The tab's agents for the side column's Activity: its panes whose programs report
    /// themselves (`Session::program_report`), resting ones too, in tree order. What a line says
    /// is the pane's own signals' word where they speak for the user — a finish or a failure not
    /// yet seen — and the program's state otherwise: a result already seen reads as rest.
    pub(crate) fn agents(&self) -> Vec<AgentLine> {
        let panes = self.panes();
        let (hidden, away) = (self.hidden(), self.away());
        let focused = self.focused_pane().id();
        let mut lines: Vec<AgentLine> = self
            .container()
            .layers()
            .panes()
            .into_iter()
            .filter_map(|id| {
                let pane = panes.iter().find(|pane| pane.id() == id)?;
                let session = pane.session()?;
                let report = session.program_report()?;
                // Where it stands: the server's name remotely, else the folder's with the branch.
                let remote = session.remote_mark();
                let mark = remote.as_ref().map(|(_, mark)| *mark);
                let place = match remote {
                    Some((host, _)) => Some(host),
                    None => {
                        let folder = session.working_directory().and_then(|path| {
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                        });
                        let parts: Vec<String> =
                            folder.into_iter().chain(session.branch()).collect();
                        (!parts.is_empty()).then(|| parts.join(" · "))
                    }
                };

                let indicator = tabs::indicator(self.signals_of(pane, hidden, away));
                let (word, tone) = match report.state {
                    ProgramState::Blocked => ("Asking", AgentTone::Asking),
                    ProgramState::Working => ("Running", AgentTone::Quiet),
                    ProgramState::Done | ProgramState::Error | ProgramState::Idle => {
                        match indicator {
                            Some(Indicator::Finished) => ("Finished", AgentTone::Quiet),
                            Some(Indicator::Failed) => ("Failed", AgentTone::Failed),
                            _ => ("Idle", AgentTone::Quiet),
                        }
                    }
                };
                let held =
                    bt_core::running_counter(report.held).unwrap_or_else(|| "now".to_owned());
                let kind = pane.program_kind();
                // The last reply is the table's agents' and only when their setting asks for it.
                let reply = report.reply.filter(|_| {
                    app::delegate(self.mtm())
                        .is_some_and(|app| reply::shows_reply(&app.settings(), kind))
                });
                Some(AgentLine {
                    pane: id,
                    kind,
                    title: report.title.unwrap_or_else(|| session.title()),
                    status: format!("{word} · {held}"),
                    tone,
                    focused: id == focused,
                    place,
                    asks: report.message,
                    reply,
                    indicator,
                    mark,
                })
            })
            .collect();
        // The line above saying the same place says it for both.
        let places = tabs::said_places(lines.iter_mut().map(|line| line.place.take()).collect());
        for (line, place) in lines.iter_mut().zip(places) {
            line.place = place;
        }
        lines
    }

    /// What this tab has waiting for the user, for the counts at the side column's list end
    /// (`tabs::tally`): its panes that ask — on screen too, a question waits until it is
    /// answered — with how long the oldest has, and its failure and finish not yet looked at.
    pub(crate) fn waiting(&self) -> tabs::Waiting<u64> {
        let asking: Vec<std::time::Duration> = self
            .panes()
            .iter()
            .filter_map(|pane| pane.session()?.program_report())
            .filter(|report| report.state == ProgramState::Blocked)
            .map(|report| report.held)
            .collect();
        let signals = self.signals();
        tabs::Waiting {
            tab: self.id(),
            asking: asking.len(),
            failed: signals.failed,
            finished: signals.finished,
            waited: asking.into_iter().max().unwrap_or_default(),
        }
    }

    pub(crate) fn card_panes(&self) -> Vec<CardPane> {
        let panes = self.panes();
        let (hidden, away) = (self.hidden(), self.away());
        let focused = self.focused_pane().id();
        let layers = self.container().layers();
        layers
            .fractions()
            .into_iter()
            .filter_map(|(id, place)| {
                let pane = panes.iter().find(|pane| pane.id() == id)?;
                let indicator = tabs::indicator(self.signals_of(pane, hidden, away));
                let ended = matches!(indicator, Some(Indicator::Finished | Indicator::Failed))
                    .then(|| self.unseen_of(id).kind())
                    .flatten();
                let exit = (indicator == Some(Indicator::Failed))
                    .then(|| {
                        pane.session()?
                            .last_block_info()?
                            .exit
                            .filter(|exit| *exit != 0)
                    })
                    .flatten();
                Some(CardPane {
                    id,
                    minimized: layers.is_minimized(id),
                    floating: layers.floating(id),
                    place,
                    kind: ended.unwrap_or_else(|| pane.program_kind()),
                    face: ended
                        .is_none()
                        .then(|| pane.view_face().map(FaceId::raw))
                        .flatten(),
                    name: pane
                        .session()
                        .map(|session| session.title())
                        .unwrap_or_default(),
                    indicator,
                    exit,
                    percent: tabs::percent_of(
                        indicator,
                        pane.upload_title_prefix().map(|(_, percent)| percent),
                        pane_work(pane),
                    ),
                    focused: id == focused,
                    host: pane
                        .session()
                        .and_then(|session| session.remote_mark())
                        .map(|(host, _)| host),
                    directory: Self::directory_of(pane),
                    account: pane.server_target().and_then(|_| {
                        pane.host()
                            .kept_terminal(pane.uuid())
                            .map(|shown| shown.account)
                    }),
                })
            })
            .collect()
    }

    /// The window became key: a question up in this tab takes the keyboard
    /// instead ([`sheets::key_to_sheet`]); `true` if it did.
    pub(crate) fn key_to_sheet(&self) -> bool {
        sheets::key_to_sheet(self.container())
    }

    /// The focused pane's remote host and resolved mark; `None` locally
    /// (`Session::remote_mark`).
    pub(crate) fn remote_mark(&self) -> Option<(String, HostMark)> {
        self.focused_pane().session()?.remote_mark()
    }

    /// The host Shell ▸ Mark … as ▸ marks in the focused pane: the remote
    /// host, else the server or Kubernetes context a guide bar names
    /// (`Session::program_mark`); with its resolved mark and how the
    /// patterns meet it. Only the marks read this — "Forget Password" and
    /// "Set Up bateri on" are ssh's and stay on [`Self::remote_mark`].
    pub(crate) fn mark_target(&self) -> Option<(String, HostMark, MarkSubject)> {
        let pane = self.focused_pane();
        let session = pane.session()?;
        session
            .remote_mark()
            .map(|(host, mark)| (host, mark, MarkSubject::Host))
            .or_else(|| session.program_mark())
    }

    /// What session restore saves of this tab. `None` if a
    /// pane has nothing live to save ([`TerminalPane::saved`]): a tab whose
    /// tree would not match its panes is not saved at all.
    pub(crate) fn saved_tab(&self) -> Option<SavedTab> {
        // A tool of bateri's (the page inspector) is no pane of the person's: it is not saved and
        // does not come back, and the panes beside it are saved as they were.
        let (tools, panes): (Vec<_>, Vec<_>) =
            self.panes().into_iter().partition(|pane| pane.is_tool());
        let tools: Vec<u64> = tools.iter().map(|pane| pane.id()).collect();
        let mut saved = Vec::with_capacity(panes.len());
        for pane in &panes {
            saved.push(pane.saved()?);
        }
        let ids: Vec<u64> = panes.iter().map(|pane| pane.id()).collect();
        let (shape, cards) =
            SavedTab::shapes_without(&self.ivars().container.layers(), &ids, &tools)?;
        let position = |id: u64| ids.iter().position(|candidate| *candidate == id);
        // The keyboard was in the inspector: it comes back in the pane it looked at.
        let focused = self.focused_pane();
        let focused = focused.inspected().unwrap_or_else(|| focused.id());
        let tab = SavedTab {
            shape,
            panes: saved,
            cards,
            focused: position(focused).unwrap_or(0),
            zoomed: self.ivars().container.zoomed().and_then(position),
            name: self.name(),
            // The window knows the groups: it says which one the tab is in.
            group: None,
            id: Some(self.number()),
        };
        Some(tab)
    }

    /// The share of the tab's content area the place of the pane `pane` takes: its card's, or the
    /// whole of the tab where it is in the flat area.
    pub(crate) fn area_of(&self, pane: u64) -> bt_shell_common::floating::Area {
        self.ivars().container.layers().area_of(pane)
    }

    /// The tabs that hold `ids` opened together in this tab's room ([`SplitView::arranged`]).
    pub(crate) fn arranged(&self, ids: &[u64], min: crate::split::Size) -> Vec<Tree> {
        self.ivars().container.arranged(ids, min)
    }

    /// Session restore's second tab half, once the window exists: the saved
    /// `layers` replace the single-pane tree and `extra` (every pane but the
    /// one the tab was born with) join, laid out with the saved ratios at
    /// once ([`SplitView::adopt_layers`]); their frame observers after.
    pub(crate) fn adopt(&self, layers: Layers, extra: &[Retained<TerminalPane>]) {
        // Cannot fail: the leaves were matched against the panes
        // (`restored_panes`).
        let adopted = self.ivars().container.adopt_layers(layers, extra);
        debug_assert!(adopted, "the checked tree must be adopted");
        for pane in extra {
            pane.observe_frame();
        }
    }

    /// Session restore's last tab half, after the window is placed — so each
    /// shell sees its final size in its first `TIOCSWINSZ` and the replayed
    /// history wraps once. `ids` are the panes' ids in the saved order.
    ///
    /// A tree that does not fit the panes' smallest size on this screen is
    /// equalized; the zoom comes before the focus, so a focus on another
    /// pane drops the zoom (the keyboard is never given to a hidden pane,
    /// [`Self::focus_pane`]). A pane whose shell cannot start leaves the tree
    /// (the precedent of [`Self::add_pane`]); if none starts the error
    /// returns at once and the caller closes the window.
    pub(crate) fn start_restored(
        &self,
        mtm: MainThreadMarker,
        ids: &[u64],
        focused: usize,
        zoomed: Option<usize>,
    ) -> Result<(), String> {
        let container = &self.ivars().container;
        if !container.fits() {
            container.equalize();
        }
        // The zoom after the plain layout: the hidden panes keep real frames. It is the flat
        // area's: a saved zoom on a floating pane is not one.
        let zoomed = zoomed
            .and_then(|index| ids.get(index).copied())
            .filter(|id| !container.floating(*id));
        if container.flat_panes().len() > 1 {
            container.set_zoomed(zoomed);
        }
        for pane in self.panes() {
            if let Err(e) = pane.start(mtm) {
                eprintln!("bateri: could not start a restored pane's shell: {e}");
                if let Gone::Last = container.remove_pane(pane.id()) {
                    return Err(format!("could not start the shell: {e}"));
                }
                drop(pane.begin_close());
                drop(container.detach(pane.id()));
            }
        }
        if container
            .zoomed()
            .is_some_and(|zoomed| container.pane(zoomed).is_none())
        {
            container.set_zoomed(None);
        }
        let focus = ids
            .get(focused)
            .and_then(|id| container.pane(*id))
            .or_else(|| self.panes().into_iter().next());
        if let Some(focus) = focus {
            self.focus_pane(&focus);
        }
        // The links were born after the zoom hid its panes; they learn it now.
        container.apply_visibility(self.window_visible());
        Ok(())
    }

    /// Opens the first pane's session ([`TerminalPane::start`], from the
    /// birth package).
    pub(crate) fn start(&self, mtm: MainThreadMarker) -> std::io::Result<()> {
        self.focused_pane().start(mtm)
    }

    /// [`Self::start`] for a tab that is not on screen and is not going to be (one a program on a
    /// server asked for, [`TerminalWindow::add_tab_lodged`]): its panes' links are told they
    /// are hidden as soon as they exist, so nothing is drawn for a tab nobody sees.
    pub(crate) fn start_hidden(&self, mtm: MainThreadMarker) -> std::io::Result<()> {
        self.start(mtm)?;
        self.apply_visibility(self.window_visible());
        for pane in self.panes() {
            pane.leave_screen();
        }
        Ok(())
    }

    /// `[remote] hosts` changed — the pattern list goes to every pane's
    /// session ([`TerminalPane::set_host_marks`]).
    pub(crate) fn set_host_marks(&self, settings: &Settings) {
        for pane in self.panes() {
            pane.set_host_marks(settings);
        }
    }

    /// Gives the theme to the panes ([`TerminalPane::set_theme`]: session and
    /// search panel) and the separator ([`SplitView::set_theme`]); the chrome
    /// is the window's (`TerminalWindow::set_theme`, the single caller).
    pub(crate) fn set_theme(&self, theme: Theme) {
        for pane in self.panes() {
            pane.set_theme(theme);
        }
        self.ivars().container.set_theme(&theme);
    }

    /// Gives what the content does at the panes' top edge (`[appearance]
    /// content_edge`) to the panes ([`TerminalPane::set_content_edge`]: the
    /// rows and the fade) and to the container ([`SplitView::set_content_edge`]:
    /// `line`'s line) — one call for both: two callers (the window's birth,
    /// the settings' save) and a half applied mode would put a line over a
    /// fading pane.
    ///
    /// A pane born later in this tab (a split) takes the mode from its
    /// birth settings, the same source as this call's.
    pub(crate) fn set_content_edge(&self, edge: ContentEdge) {
        for pane in self.panes() {
            pane.set_content_edge(edge);
        }
        self.ivars().container.set_content_edge(edge);
    }

    /// The closing sequence's steps that fall to the tab — **starts, does
    /// not wait**: the pane's order ([`TerminalPane::begin_close`]: the
    /// upload queue, rhythm, `Waker`, `SIGHUP`) for **every** pane; one
    /// result per pane in tree order, beside the pane's id — whoever wants
    /// one pane's result finds it by id, not by a second walk's position.
    /// Then the tab's sheet owner goes, a question still up on it answered
    /// `Cancel` ([`sheets::dismantle`]): it would outlive its tab otherwise.
    /// Idempotent; the result of a pane whose session never came to be is
    /// `None`.
    pub(crate) fn begin_close(&self) -> Vec<(u64, Option<Closing>)> {
        let closing = self
            .panes()
            .iter()
            .map(|pane| (pane.id(), pane.begin_close()))
            .collect();
        sheets::dismantle(self.container());
        closing
    }
}

/// How long the command running in `pane` has run; `None` when it runs none. A pane on the
/// alternate screen counts as running none (`tabs::ring_running`): a full-screen program gets no
/// ring. A leaf lock and an atomic, no `Term` — the screen is the one the terminal is on now
/// (`Session::on_alternate_screen`), not the one the pane last drew: a tab not on screen and a
/// pane that shows a page draw none, and a terminal shown again after bateri started would turn
/// its ring until it was looked at — or for good under a page. A move is told
/// (`Wake::screen_changed`). The ring, the chip's indicator and the capsule's status all read it.
fn pane_running(pane: &TerminalPane) -> Option<Duration> {
    let session = pane.session()?;
    let activity = session.activity();
    tabs::ring_running(
        activity.running,
        activity.program,
        session.on_alternate_screen(),
    )
}

/// How far the work of the program in `pane` is, in percent, when it says so. A leaf lock
/// (`Session::activity`).
fn pane_work(pane: &TerminalPane) -> Option<u8> {
    pane.session()?.activity().program?.progress
}

/// A program in `pane` reported itself blocked on the user (`OSC 7501`: a permission, a
/// question, a login). Only a tab that is **not** the one on screen shows it as a question the
/// user cannot see: on screen the program's own prompt is in front of them and the chip stays
/// quiet. A leaf lock (`Session::activity`).
fn program_blocked(pane: &TerminalPane) -> bool {
    pane.session().is_some_and(|session| {
        session
            .activity()
            .program
            .is_some_and(|program| program.blocked)
    })
}

/// Who holds the window's keyboard (its first responder) at the moment a
/// pane leaves a tab, as the tab sees it ([`TerminalTab::keyboard_holder`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holder {
    /// One of this tab's panes — `BateriView` or its search field's field
    /// editor ([`TerminalTab::responder_pane`]): the pane's id.
    Pane(u64),
    /// Nobody: the window itself, or no first responder at all.
    Window,
    /// A view that is not this tab's: another tab's pane (the one on screen
    /// when this tab is in the background), the palette's field, a tab's name
    /// field.
    Elsewhere,
}

/// What becomes of the focus when a pane leaves a tab ([`handover`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handover {
    /// The keyboard goes to the neighbour ([`TerminalTab::focus_pane`]).
    Keyboard,
    /// Only the tab's memory moves to the neighbour
    /// ([`TerminalTab::pane_focused`]); the window's first responder stays.
    Memory,
    /// Neither: the leaving pane was not the tab's focus.
    Nothing,
}

/// Whether the keyboard going to pane `target` ends the zoom `zoomed`: it does for a flat pane
/// other than the zoomed one — the keyboard is never given to a hidden pane — and never for a
/// floating pane, which stands over the zoom.
fn focus_ends_zoom(zoomed: Option<u64>, target: u64, floating: bool) -> bool {
    !floating && zoomed.is_some_and(|zoomed| zoomed != target)
}

/// Whether Zoom Pane has something to do in a tab whose flat area holds `flat` panes, with the
/// focus on a floating pane or not: a floating pane's card can always fill the tab (and give
/// it back), a flat pane fills the splits only when it has others beside it.
fn zoom_available(flat: usize, focus_floating: bool) -> bool {
    focus_floating || flat > 1
}

/// Whether Float Pane / Dock Pane has something to do: a floating pane docks, a flat one floats
/// unless it is the flat area's only pane (which always holds one).
fn float_available(flat: usize, focus_floating: bool) -> bool {
    focus_floating || flat > 1
}

/// What becomes of the focus when pane `leaving` leaves a tab whose
/// remembered focus ([`TabIvars::focused`]) is `remembered`, with the
/// window's keyboard at `holder` and the tab on screen or not (`shown`)
/// ([`TerminalTab::close_pane`], [`TerminalTab::release_pane`]).
///
/// **The keyboard moves only when it is the leaving pane's to give**: the
/// pane holds it, or nobody does and the tab is the one on screen. Asking
/// [`TerminalTab::focused_pane`] instead, as these paths once did, answers
/// with the remembered pane whenever the first responder is not in this tab
/// — and a background tab's is never in it: the tabs of a window share its
/// one `NSWindow` and the others are only hidden containers, so a shell
/// exiting in the background took the keyboard from the pane the user was
/// typing in and gave it to a hidden one, Return and all. The palette's field
/// over the tab on screen is the same case: it keeps the keyboard. In both the
/// tab's memory still moves to the neighbour, the pane its selection (or the
/// palette's closing, [`TerminalWindow::focus_selected_tab`]) gives the
/// keyboard to.
fn handover(leaving: u64, remembered: u64, holder: Holder, shown: bool) -> Handover {
    match holder {
        Holder::Pane(pane) if pane == leaving => Handover::Keyboard,
        Holder::Window if shown && remembered == leaving => Handover::Keyboard,
        _ if remembered == leaving => Handover::Memory,
        _ => Handover::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_a_server_program_opens_is_told_the_windows_key_state() {
        // The pane is born without the keyboard, but in a key window: told "not key", its caret
        // stays hollow after the user clicks into it, until the window next becomes key.
        let source = include_str!("tab.rs");
        let at = source
            .find("pub(crate) fn add_planned_pane(")
            .expect("add_planned_pane");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        assert!(!body.contains("apply_focus(false)"), "{body}");
        assert!(body.contains("window.isKeyWindow()"), "{body}");
    }

    #[test]
    fn a_floating_pane_stands_over_a_zoom_and_a_flat_one_ends_it() {
        // The keyboard reaching a floating pane leaves the zoom as it is; one reaching another
        // flat pane ends it (it would sit in a hidden view); the zoomed pane itself, nothing.
        assert!(!focus_ends_zoom(Some(1), 9, true));
        assert!(focus_ends_zoom(Some(1), 2, false));
        assert!(!focus_ends_zoom(Some(1), 1, false));
        assert!(!focus_ends_zoom(None, 2, false));
    }

    #[test]
    fn a_floating_pane_always_zooms_and_a_flat_one_with_others_beside_it() {
        // Several flat panes, the focus on one of them: it zooms.
        assert!(zoom_available(2, false));
        // The focus on a floating pane: its card fills the tab, however many panes are flat.
        assert!(zoom_available(2, true));
        assert!(zoom_available(1, true));
        // The flat area's only pane fills it already.
        assert!(!zoom_available(1, false));
    }

    #[test]
    fn the_flat_areas_only_pane_cannot_float_and_a_floating_pane_can_always_dock() {
        assert!(!float_available(1, false));
        assert!(float_available(2, false));
        assert!(float_available(1, true));
        assert!(float_available(3, true));
    }

    #[test]
    fn a_pane_leaving_a_background_tab_leaves_the_keyboard_in_the_tab_on_screen() {
        // The user types in the tab on screen (`Elsewhere`, from the
        // background tab's side) while the background tab's remembered pane
        // closes — its shell timed out, a `kill` from elsewhere. The
        // neighbour becomes the tab's focus for when it is selected; the
        // keyboard does not go to a hidden view.
        assert_eq!(handover(1, 1, Holder::Elsewhere, false), Handover::Memory);
        // With nobody holding the keyboard a hidden view still must not take it.
        assert_eq!(handover(1, 1, Holder::Window, false), Handover::Memory);
    }

    #[test]
    fn the_pane_holding_the_keyboard_hands_it_to_its_neighbour() {
        assert_eq!(handover(1, 1, Holder::Pane(1), true), Handover::Keyboard);
    }

    #[test]
    fn a_field_over_the_tab_on_screen_keeps_the_keyboard() {
        // The palette's field is the first responder over the tab on screen
        // when its remembered pane closes: the field keeps the keyboard, the
        // neighbour is where it goes back to when the palette closes.
        assert_eq!(handover(1, 1, Holder::Elsewhere, true), Handover::Memory);
    }

    #[test]
    fn with_nobody_holding_the_keyboard_the_tab_on_screen_gives_it_to_the_neighbour() {
        assert_eq!(handover(1, 1, Holder::Window, true), Handover::Keyboard);
    }

    #[test]
    fn a_pane_that_was_not_the_tabs_focus_moves_nothing() {
        assert_eq!(handover(2, 1, Holder::Pane(1), true), Handover::Nothing);
        assert_eq!(handover(2, 1, Holder::Elsewhere, false), Handover::Nothing);
        assert_eq!(handover(2, 1, Holder::Window, true), Handover::Nothing);
    }

    #[test]
    fn the_two_minimize_keys_ask_the_model_and_the_keyboard_goes_where_it_says() {
        let source = include_str!("tab.rs");
        let body = |name: &str| {
            let at = source.find(name).expect(name);
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        // ⌥⌘M and ⌥⇧⌘↩ are the model's rules, nothing is decided here...
        assert!(body("pub(crate) fn minimize_floating(").contains("layers.minimize_key(focus)"));
        assert!(body("pub(crate) fn toggle_floating_panes(").contains("layers.hide_key(focus)"));
        // ...and a rule that does nothing is a beep.
        assert!(body("pub(crate) fn minimize_floating(").contains("sheets::beep()"));
        assert!(body("pub(crate) fn toggle_floating_panes(").contains("sheets::beep()"));
        // The keyboard: to a pane, back to where it was before (a pane that is not in a capsule),
        // or where it is.
        let apply = body("fn apply_cards(");
        for part in [
            "Focus::Keep",
            "Focus::Pane(id)",
            "Focus::Back",
            "self.fallback_pane(from)",
        ] {
            assert!(apply.contains(part), "{part}");
        }
        // `minimize p9` toggles: a capsule opens with no keyboard given, a card the keyboard is in
        // goes and sends it back.
        assert!(
            body("pub(crate) fn minimize_pane(").contains("layers.toggle_minimized(pane, focus)")
        );
        // A capsule's press and the keyboard arriving in one are the same road: the card opens
        // and the pane takes the keyboard.
        assert!(body("pub(crate) fn show_capsule(").contains("self.focus_pane(&pane)"));
    }

    #[test]
    fn a_floating_pane_born_a_capsule_starts_at_its_cards_size_and_stops_its_frames() {
        let source = include_str!("tab.rs");
        let at = source
            .find("pub(crate) fn add_floating_with(")
            .expect("add_floating_with");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        // The card opens as a capsule (laid out, so the shell's first size is the card's), the
        // session starts, and only then do the hidden pane's frames stop: its link is there.
        let card = body
            .find("open_card(&pane, at, size, minimized)")
            .expect(body);
        let start = body.find("pane.start(mtm)").expect(body);
        let stop = body.find("pane.refresh_visibility()").expect(body);
        assert!(card < start && start < stop, "{body}");
        // The keyboard goes only to a pane that was asked to have it.
        assert!(body.contains("if focus {"), "{body}");
    }

    #[test]
    fn a_layer_change_gives_the_keyboard_only_when_it_was_the_leaving_panes_to_give() {
        let source = include_str!("tab.rs");
        let body = |name: &str| {
            let at = source.find(name).expect(name);
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        // ⌥⌘M, ⌥⇧⌘↩ and `bateri minimize` ask the handover before the views move, and hand the
        // keyboard over through it: a tab in the background does not take the window's.
        let apply = body("fn apply_cards(");
        let asked = apply.find("self.handover(from)").expect(apply);
        let moved = apply.find("container.set_cards(").expect(apply);
        let given = apply.find("self.hand_over(handover").expect(apply);
        assert!(asked < moved && moved < given, "{apply}");
        // A restack that puts the pane holding the keyboard down gives it back.
        assert!(apply.contains("pane.focus()"), "{apply}");
        assert!(body("pub(crate) fn swap(").contains("pane.focus()"));
        // Panes that a closing or a release leaves in view ask for frames again.
        for name in ["pub(crate) fn close_pane(", "pub(crate) fn release_pane("] {
            let body = body(name);
            let detached = body.find("container.detach(id)").expect(body);
            let visible = body.find("container.apply_visibility(").expect(body);
            assert!(detached < visible, "{name}");
        }
    }

    /// The inspectors of a pane close before it leaves its place (a card that stood beside the last
    /// pane of the flat area would take the area when the pane went), and the tab is saved without
    /// the tools in it. A source scan, because a tab needs a window server.
    #[test]
    fn a_pane_takes_its_inspectors_with_it_and_a_tab_is_saved_without_its_tools() {
        let tab = include_str!("tab.rs");
        let tab = &tab[..tab.find("#[cfg(test)]").unwrap_or(tab.len())];
        let body_of = |name: &str| {
            let at = tab.find(name).unwrap_or_else(|| panic!("{name}"));
            &tab[at..at + tab[at..].find("\n    }\n").expect("its end")]
        };
        let close = body_of("    pub(crate) fn close_pane(");
        let place = |word: &str| close.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("crate::inspector::inspectors_of(id)") < place("container.remove_pane(id)"),
            "{close}"
        );
        let saved = body_of("    pub(crate) fn saved_tab(");
        assert!(saved.contains("SavedTab::shapes_without("), "{saved}");
        assert!(!saved.contains("SavedTab::shapes("), "{saved}");
    }

    /// A split's motion is taken before the new pane joins the tree and plays last: the
    /// keyboard has gone to the newcomer by then (its focus frame is round it), and a shell that
    /// did not start plays nothing. A source scan, because a tab needs a window server.
    #[test]
    fn a_split_takes_its_start_before_the_newcomer_joins_and_plays_after_everything() {
        let tab = include_str!("tab.rs");
        let tab = &tab[..tab.find("#[cfg(test)]").unwrap_or(tab.len())];
        let at = tab.find("    pub(crate) fn add_pane(").expect("add_pane");
        let body = &tab[at..at + tab[at..].find("\n    }\n").expect("its end")];
        let place = |word: &str| body.find(word).unwrap_or_else(|| panic!("{word}: {body}"));
        let begins = place("container.split_begins(target)");
        let inserted = place("container.insert(target, axis, &pane)");
        let focused = place("self.focus_pane(&pane)");
        let plays = place("container.split_plays(");
        assert!(begins < inserted, "{body}");
        assert!(focused < plays, "{body}");
        // The last thing it does before it answers.
        let rest = &body[plays + "container.split_plays(start, pane.id());".len()..];
        assert!(
            rest.replace('}', "").trim() == "Ok(())",
            "the motion is the last step: {rest:?}"
        );
        // The shell that did not start gives the pane back and plays nothing.
        let started = place("pane.start(mtm)");
        assert!(started < plays, "{body}");
        let rollback = &body[started..focused];
        assert!(!rollback.contains("split_plays"), "{rollback}");
        // A tab that leaves the screen ends the motion it was in.
        let window = include_str!("window.rs");
        let switch = &window[window
            .find("    fn switch(&self, old: Option<&TerminalTab>)")
            .expect("switch")..];
        let switch = &switch[..switch.find("\n    }\n").expect("its end")];
        assert!(switch.contains("zoom_ends()"), "{switch}");
    }

    /// A closing's motion is taken before the pane leaves the tree and plays after everything,
    /// once, by the outermost closing: the terminal a server keeps and the pane's own end do not
    /// wait for it and do not depend on it. A source scan, because a tab needs a window server.
    #[test]
    fn a_closing_takes_its_start_before_the_pane_leaves_and_plays_after_everything() {
        let tab = include_str!("tab.rs");
        let tab = &tab[..tab.find("#[cfg(test)]").unwrap_or(tab.len())];
        let at = tab
            .find("    pub(crate) fn close_pane(")
            .expect("close_pane");
        let body = &tab[at..at + tab[at..].find("\n    }\n").expect("its end")];
        let place = |word: &str| body.find(word).unwrap_or_else(|| panic!("{word}: {body}"));
        let inspectors = place("crate::inspector::inspectors_of(id)");
        let begins = place("container.close_begins(id)");
        let removed = place("container.remove_pane(id)");
        assert!(inspectors < begins && begins < removed, "{body}");
        // An inspector's closing, inside this one, plays nothing: the outermost plays.
        assert!(
            place("let inside = self.ivars().inside_close.replace(true)") < inspectors,
            "{body}"
        );
        assert!(body.contains("if inside {\n            None"), "{body}");
        // The pane ends, and the terminal a server keeps with it, before the motion plays and
        // whether it plays or not: neither is inside the motion's `if`.
        let plays = place("container.close_plays(start)");
        let motion = place("if matches!(gone, Gone::Closed { .. })");
        for step in [
            "pane.end_kept_terminal()",
            "pane.begin_close()",
            "container.detach(id)",
        ] {
            assert!(place(step) < motion && motion < plays, "{step}: {body}");
        }
        // The last step of the arm, and only for a pane that closed (a card that comes down
        // whole plays nothing).
        let rest = &body[plays + "container.close_plays(start);".len()..];
        assert!(
            rest.chars().all(|c| c.is_whitespace() || c == '}'),
            "{rest:?}"
        );
    }

    /// A pane a program on a server asked for plays the motion too, where the tab shows it: the
    /// start is taken before the plan is laid out and the motion plays last, after the pane is
    /// told what the tab's panes know. The keyboard stays where it was here (the caller gives it
    /// to the pane afterwards when `--focus` says), so the focus frame is not walked. The plan
    /// lays out without its own slide (`receive_planned`). A source scan, because a tab needs a
    /// window server.
    #[test]
    fn a_planned_pane_takes_its_start_before_the_plan_is_laid_out_and_plays_last() {
        let tab = include_str!("tab.rs");
        let tab = &tab[..tab.find("#[cfg(test)]").unwrap_or(tab.len())];
        let at = tab
            .find("    pub(crate) fn add_planned_pane(")
            .expect("add_planned_pane");
        let body = &tab[at..at + tab[at..].find("\n    }\n").expect("its end")];
        let place = |word: &str| body.find(word).unwrap_or_else(|| panic!("{word}: {body}"));
        let begins = place("container.planned_begins()");
        let laid = place("container.receive_planned(");
        let started = place("pane.start(mtm)");
        let focused = place("self.focus_pane(&pane)");
        let plays = place("container.split_plays(start, pane.id())");
        assert!(
            begins < laid && laid < started && started < focused && focused < plays,
            "{body}"
        );
        assert!(!body.contains("container.receive("), "{body}");
        let rest = &body[plays + "container.split_plays(start, pane.id());".len()..];
        assert!(rest.replace('}', "").trim() == "Ok(pane)", "{rest:?}");
    }
}
