//! Terminal pane: the **whole core** of a single terminal session — the
//! session, the display link that drives frames, its own `Renderer`, the
//! `CAMetalLayer` surface, `BateriView`, the shell's wake end (`ShellWake`),
//! the dock reserve, the temporary point-size delta, the pane's identity, the
//! scrollback search panel and the upload queue.
//!
//! `TerminalPane` is an `NSView` subclass and is the very same thing as
//! today's content container: `BateriView` is its child that
//! fills it via autoresizing, and the search panel floats inside it as a
//! sibling of the Metal layer. The tab (`tab::TerminalTab`) plugs the pane
//! into the splits container (`split_view::SplitView`) and keeps the focused
//! pane and the title's read; the window (`window::TerminalWindow`) keeps
//! chrome, the title bar and the close question; geometry, occlusion and
//! focus are distributed from the window to all panes. A tab can hold
//! several panes (splits): each with its own session, link and renderer.
//!
//! **The boundary has three parts**: the pane takes its inputs
//! at birth in a single package ([`PaneLaunch`]: settings snapshot, theme,
//! timed-run recipe, measurement ledger, integration environment + dock
//! reserve, identity, start directory and first input, motion flags), hands
//! its events to its owner through [`PaneHost`] (title, the shell's exit,
//! upload status, notification, subtitle notices, OSC 52 copy) and every job
//! the menu fulfils is a named method here — the selector is a line that
//! calls it. Pane-level selectors (point size, find, clear, scroll, upload
//! cancel) live on the pane, because the responder chain is
//! `BateriView` → **pane** → window → delegate: a targetless menu item
//! reaches them from the focused pane, even while the search field has focus
//! (the field is a descendant of the pane). There is no path in this module
//! that reaches `AppDelegate`: main-queue returns find the pane by id through
//! the lookup function the owner supplies ([`PaneLookup`]).
//!
//! **Renderer per pane**: the atlas key
//! includes scale and point size, and the point-size delta belongs to the pane.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bt_core::pencere::{Action, ShellGroup, State, Take, ViewOptions, font_stack};
use bt_core::{
    BlockHandle, BlockInfo, Chord, CommandId, CommandPhase, ContentEdge, FontOptions, Osc52,
    PaneUuid, ProgramBar, RemoteFiles, RemoteTarget, ScrollBounce, SearchCover, SearchDirection,
    SearchReport, SearchStatus, Session, SessionOptions, Settings, Theme, Transfer, TtyModes, Wake,
};
use bt_core::{load_shell, smoke_shell};
use bt_gpu::{
    CellMetrics, DisplayLink, GpuError, Layout, Pacer, Renderer, ScrollbarMode, Shot, Stats,
    Surface, Waker,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::{Retained, Weak as WeakId};
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSApplication, NSAutoresizingMaskOptions, NSBox, NSBoxType, NSButton, NSColor,
    NSControlTextEditingDelegate, NSCursor, NSEventModifierFlags, NSFont, NSFontAttributeName,
    NSFontWeightRegular, NSForegroundColorAttributeName, NSImage, NSLineBreakMode, NSMenuItem,
    NSPasteboard, NSPasteboardNameFind, NSPopoverDelegate, NSSearchFieldDelegate, NSTextField,
    NSTextFieldDelegate, NSTitlePosition, NSView, NSViewFrameDidChangeNotification,
    NSWindowOcclusionState, NSWindowOrderingMode,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSDate, NSDateFormatter,
    NSDateFormatterStyle, NSDictionary, NSMutableAttributedString, NSNotification,
    NSNotificationCenter, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSUUID,
    NSUserDefaults, ns_string,
};
use objc2_quartz_core::{
    CACurrentMediaTime, CAMetalLayer, CATransaction, kCAGravityBottomLeft, kCAGravityResize,
    kCAGravityTopLeft,
};

use crate::card::{self, FrameBox};
use crate::completion_card::CompletionSeat;
use crate::environment::Wants;

use crate::clipboard::{self, PendingCopy};
use crate::focus::Moment;
use crate::grid::{self, Grid, split_into_grid};
use bt_shell_common::agent::view::{Held, Shared as AgentSession, Shown as ViewShown};
use bt_shell_common::apps::card::{Card as NoticeCard, Why};
use bt_shell_common::kablo::StatusRecord;
use bt_shell_common::kablo::ledger::{ViewMark, WaitCause};
use bt_shell_common::kablo::roster::Background;
use bt_shell_common::kablo::service::{Answer, KeptFrom, PaneLink, Shown};
use bt_shell_common::native_view::{
    Bars, CarryOut, CopyFiles, Cursor as PageCursor, Fault as PageFault, Fill as PageFill,
    GesturePhase, Host as PageDriveHost, Id as PageId, Input, Key as PageKey, Keyboard, LookSlot,
    Menu as PageMenu, Mods as PageMods, Open as PageOpen, OpenTarget as PageTarget, Opening,
    PageEditors, PageHandle, Panel as PagePanel, Phase, Point as PagePoint, Press as PagePress,
    Rect as PageRect, Route, Scrolling, TerminalLook, caret_width_pt, copy_key, terminal_look,
};
use bt_shell_common::open_with::Thing as OpenThing;
use bt_shell_common::view_strip;
use objc2_app_kit::{NSEvent, NSEventType};

use crate::jobs::{self, Foreground, Probe, ShellParent, SystemTable};
use crate::launch::{Closing, Identity, Integration, Launch, Resume};
use crate::notices::{Source, font_messages};
use crate::pacer::MacPacer;
use crate::password_sheet::PasswordSheet;
use crate::pencere_view::{self, ViewHost, Waits};
use crate::ports::Listener;
use crate::program;
use crate::program::identity::{self, Kind, Seen};
use crate::program_wait::ProgramWait;
use crate::promise::FinderDrops;
use crate::quote;
use crate::remote_helper::RemoteHelper;
use crate::remote_ports::RemotePorts;
use crate::restore::{SavedKept, SavedPane};
use crate::search_bar::{SearchBar, selection_query};
use crate::server_card::ServerCard;
use crate::setup_row::SetupRow;
use crate::ssh_route::Masters;
use crate::stats::StatsSeat;
use crate::upload::Transfers;
use crate::upload_card::UploadCard;
use crate::uploader::{StopSheet, UploadPopover};
use crate::view::BateriView;
use crate::zoom::Zoom;
use crate::zoom_motion::Hold;
use crate::{Run, Workload};
use crate::{child, locale};
use bt_shell_common::child::PaneRuns;

/// The machine a pane's terminal is on, as far as what a click opens is concerned
/// ([`TerminalPane::machine`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaneMachine {
    /// This computer.
    Here,
    /// The server (by its account, [`bt_shell_common::kablo::service::Shown::account`]) whose
    /// terminal the pane shows.
    Server(String),
    /// A machine bateri has no part in: a plain `ssh`.
    Elsewhere,
}

/// What a page asks to open, as the session takes it.
fn open_target(target: PageTarget) -> Take {
    match target {
        PageTarget::Url(url) => Take::Url(url),
        PageTarget::File { path, line, column } => Take::File { path, line, column },
        PageTarget::Folder(path) => Take::Folder(path),
    }
}

/// Events the pane hands to its owner: `tab::TabHost`, or a test's fake owner.
///
/// All of them are called **on the main thread** and with the pane's id
/// ([`TerminalPane::id`]): the owner holds several panes (splits) and must
/// know which one the event came from. The methods carry no AppKit types, so
/// the owner can be tested with a fake application. Sheets go through the
/// sheet gate (`crate::sheets`), which resolves where they sit from the pane
/// itself; the popover uses the pane's own view. The owner is not asked for
/// either.
pub trait PaneHost {
    /// Title, working directory, remote state or upload percentage changed:
    /// the window's title and the tab's label must be re-read from the pane.
    fn title_changed(&self, pane: u64);
    /// The shell exited: the pane has nothing left to stand on and must close —
    /// only this pane, not the tab.
    fn shell_exited(&self, pane: u64);
    /// The keyboard arrived at this pane's terminal (`BateriView` became first
    /// responder): the focused pane is now this one — the title and the new
    /// split's inheritance come from it.
    fn focused(&self, pane: u64);
    /// The upload queue's progress or existence changed — the application's
    /// Dock icon is the total of all panes ([`TerminalPane::upload_totals`]).
    fn uploads_changed(&self, pane: u64);
    /// A command started or ended in this pane — the local shell's `C`, our
    /// `A` or a `D`, or our remote shell's `C`/`D` — or the pane went onto or
    /// off the alternate screen: the tab's running ring and its "finished
    /// while you were away" mark are read again (`Session::activity`). A
    /// command's edge comes for a background tab too, being the reader
    /// thread's news; the screen's is the frame path's, so a tab that draws
    /// nothing hears it when it is next drawn.
    fn activity_changed(&self, pane: u64);
    /// What the pane runs changed ([`TerminalPane::program_kind`]), or a program's view came or
    /// went ([`TerminalPane::view_face`]): the tab's icon is read again. Nothing for an owner
    /// that draws no such icon (the tests'); `activity_changed`'s is a command's or the
    /// screen's.
    fn program_changed(&self, _pane: u64) {}
    /// What `bateri ls` says of the panes may be another now (the keyboard came to this pane, a
    /// view came up or went down in it): the readers of `bateri events` are told what moved.
    /// Nothing for an owner that has no such readers (the tests').
    fn scene_moved(&self) {}
    /// The room of a card that hangs in the pane's corner ([`TerminalPane::set_corner_card`])
    /// changed: the pane's size, or the find panel taking the corner or leaving it
    /// ([`TerminalPane::corner_card_top`]). The card is as wide as the pane lets it be and its
    /// list as high as the room under its top leaves, so the owner that made it asks whether the
    /// card it would make now is another size, and makes it again only then. Told from inside the
    /// pane's layout; nothing for an owner with no such card (the tests').
    fn resized(&self, _pane: u64) {}
    /// The pane's program has a view that waits behind a card for the person
    /// ([`NoticeCard::for_waiting_view`]): the owner puts the card in the pane's corner once the
    /// pane has a size, and keeps it there until [`PaneHost::view_notice_dropped`]. Nothing for an
    /// owner with no such card (the tests').
    fn view_notice_wanted(&self, _pane: u64, _card: NoticeCard) {}
    /// The view that waited is over, or open again: the card goes if it is up.
    fn view_notice_dropped(&self, _pane: u64) {}
    /// The pane is closed: what it wanted of the owner's cards goes with it.
    fn view_notice_forgotten(&self, _pane: u64) {}
    /// Whether the pane wants a notice whose card is not made yet: it is made when the pane has a
    /// size, so a resize is news to it.
    fn view_notice_waits_for_its_card(&self, _pane: u64) -> bool {
        false
    }
    /// A card was put in the pane's corner ([`TerminalPane::set_corner_card`]): the owner that
    /// keeps the stacking of the views the pane stands among puts it in its place at once. Nothing
    /// for an owner with no such stacking (the tests').
    fn card_put(&self, _pane: u64) {}
    /// The pane's transfer queue ended, as `finish` says: what the tab's chip plays out and
    /// leaves on the tab while the user is elsewhere. Called **before** the pane tells its
    /// title the transfer is gone, so the tab reads the end together with that news. Nothing for
    /// an owner that draws no such chip (the tests').
    fn upload_ended(&self, _pane: u64, _finish: crate::tabs::Finish) {}
    /// Notification to the user (upload finished, failed, connection lost).
    fn notify(&self, pane: u64, title: &str, body: &str);
    /// Subtitle notices (today only the font's, `sync_geometry`).
    fn post_notices(&self, pane: u64, source: Source, messages: Vec<String>);
    /// Remote copy (OSC 52). The default arm writes to the general pasteboard
    /// — Cmd-C's pasteboard; separating the pasteboard stays open as an owner
    /// decision.
    fn copy_to_clipboard(&self, _pane: u64, text: String) {
        clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
    }
    /// The pane now belongs to tab `tab` (it was moved there): every event
    /// from here on reaches that tab. Without it a moved pane's shell exit
    /// would close nothing and its news would land on the tab it left.
    fn rehomed(&self, _pane: u64, _tab: u64) {}
    /// A question of this pane was put off (its pane is not on screen) or
    /// taken up: a mark the owner shows for a question waiting to be seen
    /// may have changed.
    fn questions_changed(&self, pane: u64);
    /// Whether `chord`, pressed while a program's view has the keyboard, is the owner's own
    /// shortcut — a tab, a window, a split, the palette — and not the view's: the view never
    /// sees it and the owner's main menu runs it (`pencere_view`). The owner answers from its
    /// shortcut table (`shortcuts::Resolved::kept_from_view`: the commands that work on the
    /// pane's content are the view's). The default is an owner with no shortcuts of its own,
    /// whose menu still gets the keys the view leaves unhandled.
    fn keeps_key(&self, _chord: &Chord) -> bool {
        false
    }
    /// A program asked for a notification (`OSC 9`'s text, `OSC 777`'s
    /// title and body) — not bateri's own ([`Self::notify`]): what the
    /// program wrote, cleaned of control characters and bounded.
    fn program_notification(&self, pane: u64, title: Option<&str>, body: &str);
    /// What this pane's questions cover ([`crate::sheets::Cover`]): bateri's
    /// tab container, so a question blocks that tab and not the window.
    /// `None` puts them on the pane's window, blocking all of it. Asked
    /// from where the pane stands, even while it closes.
    fn cover(&self, pane: &TerminalPane) -> Option<Rc<dyn crate::sheets::Cover>>;
    /// The terminal a server keeps that the pane shows, if it shows one: the pane's
    /// local shell is waiting behind a program that only carries that terminal's
    /// bytes, so what is running in front is the server's to say. The default
    /// is an owner that has no such terminals.
    fn kept_terminal(&self, _pane: &PaneUuid) -> Option<Shown> {
        None
    }
    /// Whether the person keeps the browser profiles of a program that runs on the server `host`
    /// (as typed) at that server too (`[remote] hosts`, `profiles`). The default is an owner that
    /// has no such switch: they are.
    fn keeps_profiles(&self, _host: &str) -> bool {
        true
    }
    /// The program a ⌘-click on a path opens in, for the machine the path is on: this Mac
    /// (`None`) or the server of `account` ([`bt_shell_common::open_with::choose`], and for a
    /// server what it said it has). The default is an owner that opens nothing: no path is a link.
    fn open_choice(&self, _account: Option<&str>) -> Option<bt_shell_common::open_with::Choice> {
        None
    }
    /// Opens the program for a ⌘-click on a path in a floating pane of the tab `from` is in, with
    /// its own terminal. The default is an owner that does not.
    fn open_program(&self, _from: &TerminalPane, _open: crate::launch::OpenProgram) {}
    /// Opens the page inspector of `from` in a floating pane beside it, or closes the one that is
    /// open. The default is an owner that has none.
    fn open_inspector(&self, _from: &TerminalPane) {}
    /// Opens a web address ⌘-clicked in the pane `from`: beside the terminal, in the program the
    /// person chose, or in the system's browser, and says it did. The default is an owner that
    /// does not decide (`false`): the address goes to the system.
    fn open_web_address(&self, _from: &TerminalPane, _url: &str) -> bool {
        false
    }
    /// What keeps the connections to the servers, and so runs a program or opens a connection
    /// on one for the pane's jobs ([`bt_shell_common::kablo::service::Backend::command`]).
    /// The default is an owner that keeps none.
    fn connections(&self) -> Option<std::sync::Arc<dyn bt_shell_common::kablo::service::Backend>> {
        None
    }
    /// A terminal of this Mac for the pane `pane` to show instead of a shell of its own: the
    /// stream its session reads and writes ([`bt_core::Session::streamed`]), the terminal
    /// started with what `launch` says and `history` rows of scrollback. `None` — the default,
    /// an owner that keeps no terminals for its panes, or one that expects none — leaves the
    /// pane an ordinary one: its shell is the session's own child, and nothing is said of it.
    /// Asked on the main thread while the pane starts, and **answers at once**: the stream
    /// is the pane's before its terminal is there, and the terminal comes to it when it does
    /// ([`bt_core::Stream::pid`] is known then). A terminal that is refused is an ordinary
    /// shell of this process behind the stream, which says so ([`bt_core::StreamExit::is_ordinary`]).
    /// `program` is a terminal whose child is a program
    /// started in a shell's place: its first questions are kept for this pane
    /// ([`bt_shell_common::open_with::CLIENT_WAIT_MS`]). `goes_with_it`: the pane goes when its
    /// terminal does ([`bt_shell_common::child::PaneRuns::ends_with_its_terminal`]), so a terminal
    /// it was to show that is not there any more ends it, and no other is made in its place
    /// ([`bt_shell_common::kablo::service::LocalAsk::goes_with_its_terminal`]). `kept`: whether
    /// and from when the terminal is kept to be started again ([`KeptFrom`]).
    fn open_local_terminal(
        &self,
        _pane: &PaneUuid,
        _launch: &bt_core::ChildLaunch,
        _history: u32,
        _program: bool,
        _goes_with_it: bool,
        _kept: KeptFrom<'_>,
    ) -> Option<bt_core::Stream> {
        None
    }
    /// The terminals the server of `account` keeps that no pane of this Mac shows and no other
    /// Mac has open, the last to write first: what the server's card lists. The default is an
    /// owner that has no such terminals.
    fn background(&self, _account: &str) -> Vec<Background> {
        Vec::new()
    }
    /// The terminals the server of `account` keeps that another Mac has open and no pane of this
    /// Mac shows, the last to write first: the card's *On other computers*. The default is an owner
    /// that has no such terminals.
    fn elsewhere(&self, _account: &str) -> Vec<Background> {
        Vec::new()
    }
    /// The server's card is about to list them: the servers are asked for their terminals
    /// again, and the answer reaches the card (`TerminalPane::refresh_server_card`).
    fn refresh_background(&self) {}
    /// The card's row: the terminal `terminal` of `account` opens in a new tab of the pane's
    /// window.
    fn open_background(&self, _pane: u64, _account: &str, _terminal: &str) {}
    /// The card's row of a terminal another Mac has open: the terminal `terminal` of `account`
    /// is taken from that Mac and opens in a new tab of the pane's window.
    fn move_here(&self, _pane: u64, _account: &str, _terminal: &str) {}
    /// What the removal of bateri from a server ([`Removals`]) tells the application once the server
    /// is clean. The default is an owner that keeps no accounts and writes no settings.
    fn removals(&self) -> Option<Arc<dyn Removals>> {
        None
    }
    /// What the menu says of the pane's server is not what it said: it is asked again.
    fn menu_changed(&self) {}
    /// The person said *Set Up* to Shell ▸ Set Up bateri on “{host}” in the pane whose `ssh` is
    /// `argv`: the yes is kept for that server, and the server's stamps that kept its `ssh` a
    /// plain one are forgotten. The default is an owner that keeps nothing.
    fn set_up_host(&self, _host: String, _argv: Vec<String>) {}
    /// The card's *Open All in New Tab*: every terminal the server `host` keeps that no pane
    /// shows, together in a new tab of the pane's window.
    fn open_all_background(&self, _pane: u64, _host: &str) {}
    /// The card's *See All on rasp*: the big view over the pane's window, with the server
    /// `host` selected.
    fn see_all_background(&self, _pane: u64, _host: &str) {}
    /// The card's *End Terminal*: the terminal `terminal` of `account`, which no pane shows,
    /// ends on the server (asked **after** the user said so).
    fn end_background(&self, _account: &str, _terminal: &str) {}
    /// The user is closing the pane (not the application quitting, not the
    /// pane moving): the terminal it shows ends with it, on the server. Asked
    /// **before** [`TerminalPane::begin_close`], whose signal lets the terminal go.
    fn end_kept_terminal(&self, _pane: &PaneUuid) {}
    /// What plays the vibration and the sounds of the pages of this application's panes: one for
    /// the application, since a view's sound and what the application plays itself are heard
    /// together. The default is an owner that has none, whose pages are not felt or heard.
    fn feel(&self) -> Option<Rc<crate::feel::Feel>> {
        None
    }
    /// The user is closing the pane and chose to leave the terminal it shows running: it
    /// is not ended, and nothing keeps a record that a quit or a crash would end it by.
    /// Asked **before** [`TerminalPane::begin_close`], as [`PaneHost::end_kept_terminal`].
    fn leave_kept_terminal(&self, _pane: &PaneUuid) {}
    /// The user cleared what the pane remembers (Clear Scrollback, Clear to Start): the
    /// terminals the pane has forget their past too, so that the bateri that finds them again
    /// does not give back what was cleared. The default is an owner that keeps no terminals.
    fn forget_past(&self, _pane: &PaneUuid) {}
    /// How the pane asks for the unread input of the server terminal it shows to be dropped,
    /// when the program of a view ended on that server ([`bt_core::pencere::ViewOptions::drop_shown`]):
    /// a request that may be made from any thread and that does nothing where the pane shows no
    /// such terminal. The default is an owner that keeps no terminals.
    fn shown_dropper(&self, _pane: &PaneUuid) -> Option<bt_core::pencere::DropShown> {
        None
    }
    /// The folder this pane's host keeps on the machine its program runs on, for the bytes of a
    /// file to cross through (`bt_shell_common::stage`), and the way to it: this Mac's, for a
    /// pane whose program runs here. The default is an owner that keeps no folder, whose
    /// programs get their files in the terminal's stream.
    fn stage_folder(&self, _pane: &PaneUuid) -> Option<bt_shell_common::stage::Offered> {
        None
    }

    /// The folder the server of `account` keeps for its programs, once it is made
    /// (`bt_shell_common::kablo::service::Service::stage_of`); `None` before, for a host that
    /// keeps no servers' folders, and for an account of this Mac.
    fn stage_account(&self, _account: &str) -> Option<bt_shell_common::stage::Folder> {
        None
    }
    /// A program's view opened or closed in the pane: written beside the terminal of this
    /// Mac that carries the pane's bytes, so that a bateri that finds the terminal again
    /// offers the program a restart of it. The default is an owner that keeps no terminals.
    fn view_changed(&self, _pane: &PaneUuid, _open: bool, _program: Option<&str>) {}
    /// What the ledger says of the view the pane had open when the bateri before this one left,
    /// as [`PaneHost::view_changed`] wrote it: the program's name and whether the view waits for
    /// the person ([`PaneHost::view_waits`]); `None` when it had none.
    fn view_mark(&self, _pane: &PaneUuid) -> Option<ViewMark> {
        None
    }
    /// The view the pane had open waits behind a card for the person, and why (or no longer
    /// does): written with the view, so that a bateri that is left cleanly with the card
    /// unanswered does not open it by itself at the next launch, and the card then says the same.
    fn view_waits(&self, _pane: &PaneUuid, _waits: Option<WaitCause>) {}
    /// The program in front of the terminal of this Mac that carries the pane's bytes, as kablo
    /// last said. The default is an owner that keeps no terminals.
    fn local_program(&self, _pane: &PaneUuid) -> Option<String> {
        None
    }
    /// This launch follows a bateri that did not quit cleanly (a crash, a forced quit, a power
    /// cut) and not an update's relaunch: what it shows again of a program's view waits for the
    /// person.
    fn launch_was_unexpected(&self) -> bool {
        false
    }
    /// ⏎ in a pane that waits for its connection: the account of the terminal it
    /// shows dials now instead of waiting out its pause. The default is an
    /// owner that has no such terminals.
    fn retry_kept_terminal(&self, _pane: &PaneUuid) {}
    /// The person answered the first connection's row of the pane (*Plain ssh*, *Set Up*,
    /// *Cancel*): the service that asked goes on with it. The default is an owner that asks
    /// nothing.
    fn answer_setup(&self, _pane: &PaneUuid, _answer: Answer) {}
    /// ⏎ in a pane whose terminal another computer took: the terminal is taken back, and the
    /// pane goes on from where it was. The default is an owner that has no such terminals.
    fn bring_back_kept_terminal(&self, _pane: &PaneUuid) {}
    /// The login sheet's arbitration, for a pane whose terminal waits for a
    /// password ([`KeptLogin`]). The default is an owner that has no such terminals.
    fn kept_login(&self) -> Arc<dyn KeptLogin> {
        Arc::new(NoKeptLogin)
    }
}

/// What a pane's ⏎ on "Needs your password" does ([`KeptLogin::begin`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Login {
    /// No sheet is open for the account: this pane's is.
    Open,
    /// The account's sheet is open on this pane: that one is brought forward.
    Raise(PaneUuid),
}

/// The owner's side of the login that brings the terminals of a server back: one
/// sheet per account, whichever of its panes asked ([`TerminalPane::log_in_to_reconnect`]).
/// Shared with the sheet's thread, so `Send + Sync`; [`KeptLogin::raise`] is the
/// main thread's.
pub trait KeptLogin: Send + Sync {
    /// `pane` wants the account's login sheet.
    fn begin(&self, account: &str, pane: &PaneUuid) -> Login;
    /// The account's login ended (logged in, cancelled, failed).
    fn end(&self, account: &str);
    /// The user logged in: every terminal on the account dials now.
    fn done(&self, account: &str);
    /// Brings the tab of `pane` forward, the keyboard to the pane; `false` if it
    /// is gone. Main thread.
    fn raise(&self, pane: &PaneUuid) -> bool;
}

/// What the application does once bateri has been taken off a server (Shell ▸ Remove bateri from
/// “{host}”): the removal's steps after the server is clean. It is the owner's, not a pane's —
/// ending the terminals of the server ends the pane the person asked from, and a tab can be
/// closed while the removal waits for a login; this must still be done.
/// Shared with the removal's thread, so `Send + Sync`.
pub trait Removals: Send + Sync {
    /// The question was answered yes: the service writes nothing to the server's account until
    /// the removal ends (`account_removed`, or `removal_failed`).
    fn removing(&self, account: &str);
    /// The removal did not finish: the account is served as before.
    fn removal_failed(&self, account: &str);
    /// The service lets go of the server's account: the panes that showed its terminals end with
    /// a line, the ledger forgets it.
    fn account_removed(&self, account: &str);
}

/// A host with no terminals a server keeps: nothing waits for a login.
struct NoKeptLogin;

impl KeptLogin for NoKeptLogin {
    fn begin(&self, _: &str, _: &PaneUuid) -> Login {
        Login::Open
    }
    fn end(&self, _: &str) {}
    fn done(&self, _: &str) {}
    fn raise(&self, _: &PaneUuid) -> bool {
        false
    }
}

/// Column count of the smallest pane: a split that would drop
/// below it is not made. Not measured, a design constant — room for the
/// prompt's two columns, a short command and the folder name in the dock's
/// context line; narrower makes the shell's own line wrapping meaningless.
/// Tuned by eye.
const MIN_PANE_COLS: u16 = 20;

/// The number the keyboard last came to a pane by ([`TerminalPane::keyboard_order`]): counted up
/// for each pane it comes to, in the whole app.
static KEYBOARD_ORDER: AtomicU64 = AtomicU64::new(0);

/// Row count of the smallest pane, grid rows **excluding** the
/// dock's reserve. Design constant: one command and a few lines of its
/// output; a full-screen program (vim, htop) can show nothing but a status
/// line below it.
const MIN_PANE_ROWS: u16 = 5;

/// Opacity of the unfocused pane's veil: the theme's
/// background overlays the text at this ratio. Not measured, a design
/// constant (like `GUTTER_PT`) — Ghostty's `unfocused-split-opacity` default
/// is `0.7`, i.e. a veil of `0.3`; the same ratio: focus reads at a glance
/// and the dimmed pane's text is still readable. Tuned by eye.
const DIM_ALPHA: f64 = 0.3;

/// How long an inspector waits to ask again for what it asked while the page it looks at was in use,
/// in seconds. A design constant.
const INSPECTOR_RETRY: f64 = 0.05;

/// Opacity of the veil over a grid that is no longer live: a terminal the
/// server keeps while the connection to it is gone, and the pane shows its last
/// screen. Stronger than [`DIM_ALPHA`] on purpose and a separate constant: an
/// unfocused pane is a live one that is merely not the keyboard's, this one
/// cannot be typed to, and the two must not be read as each other when a
/// split has both. Not measured, a design constant (the user's choice of the
/// number: 0.5).
const LINK_VEIL_ALPHA: f64 = 0.5;

/// The dock rows a pane is born with: the integration's for a pane whose program is a shell, and
/// none for one opened for a program ([`Launch::program`]) — no shell will ever give it a
/// prompt, on this computer (where the integration says so itself) or on a server, where the
/// pane's first program is the pipe and the integration is the shell's that would follow it.
/// A reserve that no prompt fills is an empty dock with a cursor on it under the program.
fn birth_dock_rows(birth: &Birth) -> u16 {
    if birth.launch.program.is_some() {
        0
    } else {
        birth.integration.dock_rows
    }
}

define_class!(
    // SAFETY: NSBox is designed for subclassing; DimOverlay implements no
    // `Drop`, has no ivar and is born with NSBox's constructor (`new`).
    #[unsafe(super(NSBox))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriDimOverlay"]
    pub(crate) struct DimOverlay;

    unsafe impl NSObjectProtocol for DimOverlay {}

    impl DimOverlay {
        /// Never takes part in hit testing: clicks, drags and the wheel fall
        /// through to the `BateriView` underneath — clicking a dimmed pane
        /// focuses it (the click path) and the veil must not cut that.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl DimOverlay {
    /// Born hidden; the colour is [`DimOverlay::paint`], the visibility is the
    /// owner's ([`TerminalPane::set_dimmed`]).
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `NSBox`'s `init`; the subclass has no ivar.
        let this = Self::alloc(mtm).set_ivars(());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setBoxType(NSBoxType::Custom);
        this.setTitlePosition(NSTitlePosition::NoTitle);
        this.setBorderWidth(0.0);
        this.setHidden(true);
        this
    }

    /// The theme's background at [`DIM_ALPHA`] opacity. `NSColor` takes sRGB
    /// (the colour-space boundary; like the separator's `separator_srgb`).
    fn paint(&self, theme: &Theme) {
        self.paint_with(theme, DIM_ALPHA);
    }

    /// The theme's background at `alpha` opacity.
    fn paint_with(&self, theme: &Theme, alpha: f64) {
        let [r, g, b] = theme.background_srgb().map(|byte| f64::from(byte) / 255.0);
        self.setFillColor(&NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha));
    }
}

/// What a pane does with a key or a paste, by how its terminal's connection
/// stands.
#[derive(Debug, PartialEq, Eq)]
enum Wait {
    /// The terminal is there: the input goes to it.
    Pass,
    /// ⏎ while the bridge tries again: dial now.
    TryNow,
    /// ⏎ while the server wants a login nobody saved: the sheet.
    LogIn,
    /// ⏎ while another computer has the terminal: take it back.
    BringBack,
    /// Anything else while it waits: nothing goes to the terminal, the system beeps.
    Beep,
}

fn on_wait(link: PaneLink, enter: bool) -> Wait {
    match (link.is_passive(), enter, link) {
        (false, ..) => Wait::Pass,
        (true, true, PaneLink::NeedsLogin) => Wait::LogIn,
        (true, true, PaneLink::Taken) => Wait::BringBack,
        (true, true, _) => Wait::TryNow,
        (true, false, _) => Wait::Beep,
    }
}

/// The target label's distance from the pane's bottom-left corner and the
/// text's inset inside it, in points. Design constants (not measured) — a
/// browser's status bubble.
const LINK_LABEL_MARGIN: f64 = 6.0;

/// How far a card the application holds over the pane stands from its top and from its right edge
/// ([`TerminalPane::set_corner_card`]).
pub(crate) const CORNER_INSET: (f64, f64) = (10.0, 12.0);

/// How far from the top of its pane a card stands: [`CORNER_INSET`]'s, or, where the find panel
/// is open in the same corner (`panel` is its frame, in the pane's coordinates, y up), the same
/// distance under the panel's lower edge.
pub(crate) fn card_top_inset(pane_height: f64, panel: Option<NSRect>) -> f64 {
    match panel {
        Some(panel) => (pane_height - panel.origin.y) + CORNER_INSET.0,
        None => CORNER_INSET.0,
    }
}

/// Stands `card` over the top right corner of `pane`, `top` from the pane's top
/// ([`card_top_inset`]), as a view of `host`, the view `pane` stands in (it is moved there if it
/// is in another). A pane too low for the card keeps the card's foot (its buttons) in view and
/// loses the top of its title. The card's own stacking in `host` is the container's to keep: a
/// view put in is on top.
pub(crate) fn stand_card_over(card: &NSView, pane: &NSView, host: &NSView, top: f64) {
    // SAFETY: a read of the card's parent on the main thread, where the card is used.
    let there = unsafe { card.superview() }.is_some_and(|now| std::ptr::eq(&*now, host));
    if !there {
        card.removeFromSuperview();
        host.addSubview(card);
    }
    let bounds = pane.bounds();
    let size = card.frame().size;
    // The pane's own coordinates (y up), then the host's.
    let corner = NSRect::new(
        NSPoint::new(
            bounds.origin.x + (bounds.size.width - CORNER_INSET.1 - size.width).max(0.0),
            bounds.origin.y + (bounds.size.height - top - size.height).max(0.0),
        ),
        size,
    );
    card.setFrame(host.convertRect_fromView(corner, Some(pane)));
}
const LINK_LABEL_PAD_X: f64 = 6.0;
const LINK_LABEL_PAD_Y: f64 = 2.0;

define_class!(
    // SAFETY: NSBox is designed for subclassing; LinkLabel implements no
    // `Drop`, has no ivar and is born with NSBox's constructor (`new`).
    #[unsafe(super(NSBox))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriLinkLabel"]
    pub(crate) struct LinkLabel;

    unsafe impl NSObjectProtocol for LinkLabel {}

    impl LinkLabel {
        /// Never takes part in hit testing ([`DimOverlay`]'s rule): the label
        /// sits over the dock's context line and a click there must reach the
        /// `BateriView` underneath.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl LinkLabel {
    /// The ⌘-hovered OSC 8 link's target: a small box in the
    /// pane's bottom-left corner, born hidden, its single child the text. The
    /// text is the whole target, cut in the **middle** when it does not fit —
    /// the scheme and host on the left and the file name on the right are what
    /// tells a link apart.
    fn new(mtm: MainThreadMarker) -> (Retained<Self>, Retained<NSTextField>) {
        // SAFETY: `NSBox`'s `init`; the subclass has no ivar.
        let this = Self::alloc(mtm).set_ivars(());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setBoxType(NSBoxType::Custom);
        this.setTitlePosition(NSTitlePosition::NoTitle);
        this.setBorderWidth(1.0);
        this.setCornerRadius(4.0);
        this.setHidden(true);
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMaxXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        let text = NSTextField::labelWithString(ns_string!(""), mtm);
        text.setFont(Some(&NSFont::systemFontOfSize(
            NSFont::smallSystemFontSize(),
        )));
        text.setTextColor(Some(&NSColor::secondaryLabelColor()));
        text.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        // The text is the box's **content view**, not a plain subview: `NSBox`
        // forwards `addSubview:` into its content view, which sits inset by the
        // default margins and the border, so frames set in the box's own space
        // landed shifted right and up and the text overflowed the frame. The
        // padding is the margins; [`TerminalPane::set_link_target`] sizes the box
        // around the content with `setFrameFromContentFrame:`.
        this.setContentViewMargins(NSSize::new(LINK_LABEL_PAD_X, LINK_LABEL_PAD_Y));
        this.setContentView(Some(&text));
        (this, text)
    }

    /// The terminal's own surface ([`paint_surface`]).
    fn paint(&self, theme: &Theme) {
        paint_surface(self, theme);
    }
}

/// What a layout saved while a pane waits for its terminal keeps of the pane: the session has
/// said nothing yet (no directory, no remote line), so what the pane was born with stands for
/// what it has not said — the directory it starts in and the line it types first. Once the
/// terminal is there, or when the session has said it, the session's words are the pane's.
fn saved_while_waiting(
    dir: Option<std::path::PathBuf>,
    remote_line: Option<String>,
    waiting: bool,
    born_with: &(Option<std::path::PathBuf>, Option<String>),
) -> (Option<std::path::PathBuf>, Option<String>) {
    if !waiting {
        return (dir, remote_line);
    }
    (
        dir.or_else(|| born_with.0.clone()),
        remote_line.or_else(|| born_with.1.clone()),
    )
}

/// How long a pane born without its terminal waits before it says so.
pub(crate) const WAIT_LINE_AFTER: Duration = Duration::from_secs(2);

/// How long it waits before the line offers an ordinary shell instead: a wait that long is not
/// the usual one, and a link that came sooner would take the pane out of the terminal the person
/// was about to be given.
pub(crate) const ORDINARY_LINK_AFTER: Duration = Duration::from_secs(10);

/// The block tip's inset from its border and the gaps between its parts,
/// points — design constants (not measured), the link label's padding.
const TIP_PAD_X: f64 = 8.0;
const TIP_PAD_Y: f64 = 4.0;
const TIP_GAP: f64 = 6.0;
/// The colour dot's diameter, points.
const TIP_DOT: f64 = 8.0;
/// How far left of the scroll bar's strip the tip ends, points: clear of the
/// thumb the pointer is next to.
const TIP_OFFSET: f64 = 24.0;
/// The tip's widest, points: a long command is cut in its middle, the
/// metadata never.
const TIP_MAX_WIDTH: f64 = 440.0;
/// The tip's least distance from the pane's edges, points.
const TIP_MARGIN: f64 = 4.0;

define_class!(
    // SAFETY: NSBox is designed for subclassing; BlockTip implements no
    // `Drop`, has no ivar and is born with NSBox's constructor (`new`).
    #[unsafe(super(NSBox))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriBlockTip"]
    pub(crate) struct BlockTip;

    unsafe impl NSObjectProtocol for BlockTip {}

    impl BlockTip {
        /// Never takes part in hit testing ([`LinkLabel`]'s rule): the tip
        /// floats over the grid, and a click under it is the grid's.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

/// The scroll bar block mark's tip: a box on the terminal's own surface
/// ([`LinkLabel`]'s paint), born hidden — a dot in the block's stripe
/// colour, the command in bold (cut in the middle), then quieter
/// "exit N · 3.4s · 14:04" or "running · since 14:04"; what the ledger does
/// not know is left out. Shown by [`TerminalPane::show_block_tip`].
pub(crate) struct BlockTipParts {
    tip: Retained<BlockTip>,
    dot: Retained<NSBox>,
    command: Retained<NSTextField>,
    meta: Retained<NSTextField>,
}

impl BlockTipParts {
    fn new(mtm: MainThreadMarker) -> Self {
        // SAFETY: `NSBox`'s `init`; the subclass has no ivar.
        let tip = BlockTip::alloc(mtm).set_ivars(());
        let tip: Retained<BlockTip> = unsafe { msg_send![super(tip), init] };
        tip.setBoxType(NSBoxType::Custom);
        tip.setTitlePosition(NSTitlePosition::NoTitle);
        tip.setBorderWidth(1.0);
        tip.setCornerRadius(4.0);
        tip.setHidden(true);
        tip.setContentViewMargins(NSSize::new(TIP_PAD_X, TIP_PAD_Y));
        let content = NSView::new(mtm);
        let dot = NSBox::new(mtm);
        dot.setBoxType(NSBoxType::Custom);
        dot.setTitlePosition(NSTitlePosition::NoTitle);
        dot.setBorderWidth(0.0);
        dot.setCornerRadius(TIP_DOT / 2.0);
        let size = NSFont::smallSystemFontSize();
        let command = NSTextField::labelWithString(ns_string!(""), mtm);
        command.setFont(Some(&NSFont::boldSystemFontOfSize(size)));
        command.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        let meta = NSTextField::labelWithString(ns_string!(""), mtm);
        meta.setFont(Some(&NSFont::systemFontOfSize(size)));
        meta.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&dot);
        content.addSubview(&command);
        content.addSubview(&meta);
        // The content is the box's **content view** (the link label's
        // reason): frames inside it are its own, unshifted by the margins.
        tip.setContentView(Some(&content));
        Self {
            tip,
            dot,
            command,
            meta,
        }
    }

    /// The terminal's own surface ([`paint_surface`]).
    fn paint(&self, theme: &Theme) {
        paint_surface(&self.tip, theme);
    }

    /// Writes `info` into the parts and lays them out on one line, at most
    /// `room` points wide in all; returns the tip's content size.
    fn fill(&self, info: &BlockInfo, meta: &str, room: f64) -> NSSize {
        self.dot.setFillColor(&srgb_color(info.color));
        self.command
            .setStringValue(&NSString::from_str(&info.command));
        self.meta.setStringValue(&NSString::from_str(meta));
        self.meta.setHidden(meta.is_empty());
        let command = self.command.fittingSize();
        let meta_size = if meta.is_empty() {
            NSSize::new(0.0, 0.0)
        } else {
            self.meta.fittingSize()
        };
        let meta_room = if meta.is_empty() {
            0.0
        } else {
            TIP_GAP + meta_size.width
        };
        let room = (room - 2.0 * TIP_PAD_X - TIP_DOT - TIP_GAP - meta_room).max(0.0);
        let command_width = command.width.min(room);
        let height = command.height.max(meta_size.height).max(TIP_DOT);
        let middle = |h: f64| ((height - h) / 2.0).max(0.0);
        self.dot.setFrame(NSRect::new(
            NSPoint::new(0.0, middle(TIP_DOT)),
            NSSize::new(TIP_DOT, TIP_DOT),
        ));
        let x = TIP_DOT + TIP_GAP;
        self.command.setFrame(NSRect::new(
            NSPoint::new(x, middle(command.height)),
            NSSize::new(command_width, command.height),
        ));
        self.meta.setFrame(NSRect::new(
            NSPoint::new(x + command_width + TIP_GAP, middle(meta_size.height)),
            meta_size,
        ));
        NSSize::new(x + command_width + meta_room, height)
    }
}

/// A floating box painted as the terminal's own surface — the theme's
/// background and its separator tone (sRGB, `DimOverlay::paint`'s rule): the
/// link label and the block tip, one rule.
fn paint_surface(surface: &NSBox, theme: &Theme) {
    surface.setFillColor(&srgb_color(theme.background_srgb()));
    surface.setBorderColor(&srgb_color(theme.separator_srgb()));
}

/// The terminal layer's ground: the theme's background, what shows where a picture smaller
/// than the layer does not reach (a resize's frame that has not come yet, [`pin_picture`]).
/// Without an animation: the layer is the view's own and a ground that fades would show.
/// Whether a page's boxes are pulled past their ends: the one reading of `[motion] scroll_bounce`.
fn bounces(settings: &Settings) -> bool {
    settings.scroll_bounce == ScrollBounce::On
}

fn paint_layer(layer: &CAMetalLayer, theme: &Theme) {
    let ground = srgb_color(theme.background_srgb()).CGColor();
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    layer.setBackgroundColor(Some(&ground));
    CATransaction::commit();
}

/// A pane's body as a motion plays it ([`TerminalPane::motion_picture`]).
pub(crate) enum BodyPicture {
    /// The pane drawn in the room asked for: the picture is the room.
    Whole(CFRetained<CGImage>),
    /// A page of the kit in the room asked for, and what its text fields show, which is AppKit's
    /// and not in the page's own drawing ([`crate::native_page::PageFields::picture`]).
    Page(CFRetained<CGImage>, Retained<NSImage>),
    /// A web view: its own picture at the size it had, if one has come, to be drawn as it is at
    /// the top left corner of the room over the ground — the room is not the picture's size.
    Pinned(Option<pencere_view::Own>),
}

/// How the layer fits a picture of another size than its bounds (`contentsGravity`): the old
/// picture, while a resize's frame has not come yet. Under a page of the kit (`page`) it is
/// pinned to the top left, the corner the page is laid out from, over the theme's ground
/// ([`paint_layer`]); stretched, the page's text would swell and shrink with the drag. The
/// terminal keeps Core Animation's default (`resize`): its grid sits on the pane's bottom edge,
/// and a picture pinned to the top would jump for that frame instead.
///
/// Core Animation's "top" is the layer's greatest Y, which is the top on screen only in an
/// unflipped geometry: in a flipped one (`contentsAreFlipped`, which counts the superlayers
/// too) the visible top is "bottom". Set again only when it changes.
fn pin_picture(layer: &CAMetalLayer, page: bool) {
    // SAFETY: constant strings Core Animation exposes; they live for the whole process and are
    // only read.
    let gravity = unsafe {
        if !page {
            kCAGravityResize
        } else if layer.contentsAreFlipped() {
            kCAGravityBottomLeft
        } else {
            kCAGravityTopLeft
        }
    };
    if !layer.contentsGravity().isEqualToString(gravity) {
        layer.setContentsGravity(gravity);
    }
}

/// An sRGB `NSColor` from three bytes, opaque — the theme's colours cross
/// the boundary as sRGB for AppKit (`Theme::background_srgb`).
fn srgb_color([r, g, b]: [u8; 3]) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
        1.0,
    )
}

/// "Jump to latest"'s distance from the pane's right edge — and from the
/// always-up track's left edge, when there is one — and from the top of the
/// dock's reserve, points. Design constants (not measured): clear of the
/// thin bar's strip, floating above the dock's hairline.
const JUMP_RIGHT: f64 = 20.0;
const JUMP_ABOVE: f64 = 12.0;
/// The box's inset around its button, points — the block tip's.
const JUMP_PAD_X: f64 = TIP_PAD_X;
const JUMP_PAD_Y: f64 = TIP_PAD_Y;

define_class!(
    // SAFETY: NSButton is designed for subclassing; JumpButton implements no
    // `Drop`, has no ivar and is born with NSButton's constructor (`new`).
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriJumpButton"]
    pub(crate) struct JumpButton;

    unsafe impl NSObjectProtocol for JumpButton {}

    impl JumpButton {
        /// The hand cursor over the whole button: AppKit's cursor rect, the
        /// upload buttons' rule (`BateriView::hand_cursor_rects` — a cursor
        /// set by hand turns back into the arrow at the next evaluation).
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if !self.isHiddenOrHasHiddenAncestor() {
                self.addCursorRect_cursor(self.bounds(), &NSCursor::pointingHandCursor());
            }
        }
    }
);

/// "Jump to latest": a real button on the terminal's own surface (the block
/// tip's paint) in the pane's bottom-right corner, above the dock — a down
/// arrow and the verb, then the quieter count of the lines that came below
/// a window scrolled up ([`Session::unseen_rows`]). Born hidden; shown,
/// relabelled and hidden by [`TerminalPane::refresh_jump`]; a click is
/// [`TerminalPane::jump_to_latest`]. AppKit's, outside the frame path: it
/// asks for no frame.
pub(crate) struct JumpLatest {
    surface: Retained<NSBox>,
    button: Retained<JumpButton>,
    /// The count the title says; `None` before the first. While output
    /// streams under a scrolled window the count moves every drawn frame,
    /// and an unchanged one is not laid out again.
    count: Cell<Option<u32>>,
}

impl JumpLatest {
    /// The box and its button; the target is set once the pane is born
    /// ([`JumpLatest::aim`]).
    fn new(mtm: MainThreadMarker) -> Self {
        let surface = NSBox::new(mtm);
        surface.setBoxType(NSBoxType::Custom);
        surface.setTitlePosition(NSTitlePosition::NoTitle);
        surface.setBorderWidth(1.0);
        surface.setCornerRadius(4.0);
        surface.setHidden(true);
        // The corner it sits in stays put while the pane resizes.
        surface.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        // No margins: the button fills the box and carries the padding
        // itself, so the whole box takes the click and the hand cursor.
        surface.setContentViewMargins(NSSize::new(0.0, 0.0));
        // SAFETY: `NSButton`'s `init`; the subclass has no ivar.
        let button = JumpButton::alloc(mtm).set_ivars(());
        let button: Retained<JumpButton> = unsafe { msg_send![super(button), init] };
        button.setBordered(false);
        // The keyboard stays with the terminal.
        button.setRefusesFirstResponder(true);
        // The button is the box's **content view** (the link label's
        // reason): its frame is the content's, unshifted by the margins.
        surface.setContentView(Some(&button));
        Self {
            surface,
            button,
            count: Cell::new(None),
        }
    }

    /// Points the button at the pane's `jumpToLatest:`.
    fn aim(&self, pane: &TerminalPane) {
        let target: &AnyObject = pane.as_ref();
        // SAFETY: the selector is the pane's `jumpToLatest:`, which takes a
        // single `Option<&AnyObject>`; the pane holds the button (the target
        // is weak).
        unsafe {
            self.button.setTarget(Some(target));
            self.button.setAction(Some(sel!(jumpToLatest:)));
        }
    }

    /// The terminal's own surface ([`paint_surface`]).
    fn paint(&self, theme: &Theme) {
        paint_surface(&self.surface, theme);
    }

    /// Shows the box saying `rows` where `place` puts a box of its size (the
    /// pane's points), or hides it (`None` either way). The hand cursor's
    /// rect is rebuilt only when the box appeared, went or moved.
    fn set(&self, rows: Option<u32>, place: impl FnOnce(NSSize) -> Option<NSPoint>) {
        let before = (!self.surface.isHidden()).then(|| self.surface.frame());
        let origin = rows.and_then(|rows| place(self.fill(rows)));
        match origin {
            Some(origin) => {
                self.surface.setFrameOrigin(origin);
                self.surface.setHidden(false);
            }
            None => self.surface.setHidden(true),
        }
        let after = origin.map(|_| self.surface.frame());
        if before != after
            && let Some(window) = self.button.window()
        {
            window.invalidateCursorRectsForView(&self.button);
        }
    }

    /// Writes the count into the title and sizes the box around it — only
    /// when it changed; returns the box's size. The count's digits are
    /// fixed-width, so the box keeps its width while the number climbs.
    fn fill(&self, rows: u32) -> NSSize {
        if self.count.replace(Some(rows)) == Some(rows) {
            return self.surface.frame().size;
        }
        let size = NSFont::smallSystemFontSize();
        let verb = NSFont::systemFontOfSize(size);
        // SAFETY: a constant AppKit exposes, it lives for the whole process.
        let digits =
            NSFont::monospacedDigitSystemFontOfSize_weight(size, unsafe { NSFontWeightRegular });
        let part = |text: &str, color: &NSColor, font: &NSFont| {
            let values: [&AnyObject; 2] = [color.as_ref(), font.as_ref()];
            // SAFETY: AppKit's two attribute keys (extern statics), each with
            // the value type it documents — an `NSColor` and an `NSFont`.
            unsafe {
                let attributes = NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
                    &[NSForegroundColorAttributeName, NSFontAttributeName],
                    &values,
                );
                NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes)
            }
        };
        let title = NSMutableAttributedString::new();
        title.appendAttributedString(&part("↓  Jump to latest", &NSColor::labelColor(), &verb));
        title.appendAttributedString(&part(
            &format!("   {}", jump_count(rows)),
            &NSColor::secondaryLabelColor(),
            &digits,
        ));
        self.button.setAttributedTitle(&title);
        let fit = self.button.fittingSize();
        let content = NSSize::new(fit.width + 2.0 * JUMP_PAD_X, fit.height + 2.0 * JUMP_PAD_Y);
        self.surface
            .setFrameFromContentFrame(NSRect::new(NSPoint::new(0.0, 0.0), content));
        self.surface.frame().size
    }
}

/// The quieter half of "Jump to latest": "1 new line", "12 new lines".
fn jump_count(rows: u32) -> String {
    if rows == 1 {
        "1 new line".to_owned()
    } else {
        format!("{rows} new lines")
    }
}

/// Where "Jump to latest" stands in the pane's (unflipped) points: its right
/// edge [`JUMP_RIGHT`] in from the pane's right, and further in by the
/// always-up track (`track`, points; zero in the other forms), its bottom
/// [`JUMP_ABOVE`] above the dock's reserve (`dock`, points; zero without a
/// dock) — never past the pane's left edge.
fn jump_origin(pane: NSSize, size: NSSize, track: f64, dock: f64) -> NSPoint {
    NSPoint::new(
        (pane.width - JUMP_RIGHT - track - size.width).max(TIP_MARGIN),
        dock + JUMP_ABOVE,
    )
}

/// The tip's quieter half: "exit N · 3.4s · 14:04" for a finished block,
/// "running · since 14:04" for a running one, each part only when known —
/// a restored block says nothing. `clock` renders a start (Unix seconds) as
/// the user's short time of day.
fn block_meta(info: &BlockInfo, clock: impl Fn(u32) -> String) -> String {
    if info.running {
        return match info.started {
            Some(started) => format!("running · since {}", clock(started)),
            None => "running".to_owned(),
        };
    }
    let mut parts = Vec::new();
    if let Some(exit) = info.exit {
        parts.push(format!("exit {exit}"));
    }
    if let Some(duration) = &info.duration {
        parts.push(duration.clone());
    }
    if info.exit.is_some()
        && let Some(started) = info.started
    {
        parts.push(clock(started));
    }
    parts.join(" · ")
}

/// The path by which main-queue returns find the pane by id — every pane's is
/// [`crate::embed::pane`], whoever its owner. A plain `fn` pointer, not a
/// closure: `Send` and `Copy`, so every job thrown from the reader thread to
/// the main queue can capture it and it opens no reference cycle. It must not
/// find a pane whose close has begun ([`TerminalPane::is_closed`]).
pub(crate) type PaneLookup = fn(MainThreadMarker, u64) -> Option<Retained<TerminalPane>>;

/// How many times the `posix` row's write is tried ([`TerminalPane::check_remote_up`]);
/// each attempt waits up to the state file's lock patience. A design constant.
const POSIX_ATTEMPTS: usize = 3;

/// The pane's half of the bootstrap's proof: the bootstrap's
/// `8133;i;up;{nonce}` (in the session, [`bt_core::Session::remote_up`]) and
/// the wrapped `ssh` the remote probe found arrive in either order — `up` is
/// the bootstrap's first byte and routinely beats the probe — so whichever
/// comes second does the check.
#[derive(Debug, Default)]
struct WrapProof {
    /// The probe's command generation, the wrapped argv's nonce
    /// (`jobs::Target::nonce`) and the user's argv (`ssh -G`'s input for the
    /// server's key). Only a call bateri wrapped has one.
    wrapped: Option<(u64, String, Vec<String>)>,
    /// The generation whose server was recorded: once per remote generation.
    recorded: Option<u64>,
    /// The last `up` whose nonce was marked seen ([`bt_shell_common::ssh_wrap::mark_up`]):
    /// once per arrival.
    marked: Option<(u64, String)>,
    /// The generation whose attempt was marked used — the user typed after
    /// the login ([`bt_shell_common::ssh_wrap::mark_used`]): once per
    /// generation.
    used: Option<u64>,
    /// The generation whose attempt was marked logged in
    /// ([`bt_shell_common::ssh_wrap::mark_login`]): once per generation.
    login: Option<u64>,
}

/// The pane's birth package: all inputs in a single struct,
/// from the owner. Live changes go a separate way, through the pane's `set_*`
/// methods.
pub(crate) struct PaneLaunch {
    /// In-process identity ([`TerminalPane::id`]).
    pub(crate) id: u64,
    /// Timed-run recipe; `None` → interactive.
    pub(crate) run: Option<Run>,
    /// Owner of the events.
    pub(crate) host: Rc<dyn PaneHost>,
    /// The path by which main-queue returns find the pane.
    pub(crate) lookup: PaneLookup,
    /// Measurement ledger (the timed run's `BT_FRAME_STATS`), goes to the link.
    pub(crate) stats: Option<Arc<Stats>>,
    /// Copy of the settings at birth.
    pub(crate) settings: Settings,
    /// The session's theme.
    pub(crate) theme: Theme,
    /// Start directory and first input.
    pub(crate) launch: Launch,
    /// Shell integration's environment, the shell's arguments and the dock reserve — from **a
    /// single question** (`AppDelegate::shell_integration`): separate calls could diverge.
    pub(crate) integration: Integration,
    /// Resolved value of Reduce Motion.
    pub(crate) reduce_motion: bool,
    /// Resolved mode of the wheel.
    pub(crate) smooth_scroll: bool,
    /// Resolved form of the scroll bar — in the birth package because the
    /// grid's first size depends on it (the always-up form's reserve), and
    /// that size is computed before the session is born.
    pub(crate) scrollbar: ScrollbarMode,
    /// Inherited temporary point-size delta.
    pub(crate) zoom: Zoom,
    /// bateri's ssh masters: the application's registry, shared by every
    /// pane — one opening per host. `None` in a timed run: the remote jobs
    /// take today's argv.
    pub(crate) masters: Option<Arc<Masters>>,
    /// Who the application opening the pane is ([`Identity`]).
    pub(crate) identity: Rc<Identity>,
}

/// The half of the birth package that only [`TerminalPane::start`] consumes.
struct Birth {
    stats: Option<Arc<Stats>>,
    settings: Settings,
    theme: Theme,
    launch: Launch,
    integration: Integration,
}

/// Main-queue half of the title notification: the flag drops **before every
/// read** (a change arriving after the read wants a new job and is not
/// missed), then the pane's own edge (`edge`: the upload queue's connection)
/// and the owner re-read the title. The edge must also come after the flag:
/// an ssh that ends in between spawns no job and the queue would stay on a
/// dead connection. `swap`, because the read-modify-write
/// pairs with the writer's `swap` and makes what it wrote to the slot visible.
fn announce_title(pending: &AtomicBool, edge: impl FnOnce(), host: &dyn PaneHost, pane: u64) {
    pending.swap(false, Ordering::AcqRel);
    edge();
    host.title_changed(pane);
}

/// Main-queue half of the OSC 52 copy: the text in the slot goes to the owner
/// ([`PaneHost::copy_to_clipboard`]); if the slot is empty (another job took
/// it in a race) there is no event.
fn announce_copy(pending: &PendingCopy, host: &dyn PaneHost, pane: u64) {
    if let Some(text) = pending.take() {
        host.copy_to_clipboard(pane, text);
    }
}

/// Whether the copy or the cut an editor of a page made on `key` is written to the pasteboard
/// under `[clipboard] osc52` (`mode`): `"copy"` lets every one through, `"off"` the ones of the
/// system's own copy and cut keys only ([`copy_key`]) — a key the page chose for a copy
/// (`keymap = { a = "copy" }`) is a program's word, not the person's. No key (the system's
/// text commands) is the person's own.
fn editor_key_may_copy(mode: Osc52, key: Option<PagePress>) -> bool {
    mode.lets_a_page_copy(key.is_none_or(|press| copy_key(press.key, press.mods)))
}

/// Text on the system's find pasteboard (⌘E's cross-application
/// norm), through the same filter as ⌘E's query: its first line, `None` if
/// empty or only whitespace ([`selection_query`]).
fn find_pasteboard_text() -> Option<String> {
    // SAFETY: a constant name AppKit exposes, lives for the whole process.
    let name = unsafe { NSPasteboardNameFind };
    clipboard::read(&NSPasteboard::pasteboardWithName(name))
        .and_then(|text| selection_query(&text, false))
}

/// The six items that are greyed out on the alternate screen:
/// the two clear modes and the four scrolls — all touch the primary
/// scrollback and that scrollback is unreachable on the alternate screen.
fn is_scrollback_action(action: Sel) -> bool {
    [
        sel!(clearToStart:),
        sel!(clearScrollback:),
        sel!(scrollToTop:),
        sel!(scrollToBottom:),
        sel!(scrollPageUp:),
        sel!(scrollPageDown:),
    ]
    .contains(&action)
}

/// `bt-core`'s wake end — one per pane, together with its session.
///
/// `Session::spawn` asks for the `Wake` **before** the link, while the
/// `Waker` is born after the link; the slot's `None` closes the gap. No
/// frame is lost: the opening frame is requested by hand anyway and every
/// byte read up to that point has accumulated in the damage flag.
struct ShellWake {
    /// The pane's id: main-queue jobs find the pane with it
    /// ([`PaneLookup`], the pattern of the alternate-screen notifier) —
    /// holding a reference to the `Session` or the pane would close
    /// `wake.rs`'s ownership cycle.
    id: u64,
    /// The path from id to pane, from the owner ([`PaneLaunch::lookup`]).
    lookup: PaneLookup,
    /// Whether this is a timed run: `child_exit` splits into two paths
    /// ([`Wake::child_exit`]'s body). A digest of the recipe in the birth
    /// package (`PaneLaunch::run`); the reader thread cannot reach the pane.
    timed: bool,
    /// The link's `Waker` — under a **leaf lock** and **detachable**.
    ///
    /// When the pane closes it is `take()`n on the main thread
    /// ([`ShellWake::detach`]): the last copy of this object can drop on the
    /// `"PTY teardown"` thread (`wake.rs` → ownership) and if the `Waker`'s
    /// `MainThreadBound` dropped there, its `Drop` would throw a synchronous
    /// job at the main queue. A detached slot pins that `Drop` to the main
    /// thread structurally; before, the only protection was the window list
    /// outliving `app.run()`.
    ///
    /// The lock is a leaf: `wake()` takes it under the `Term` lock and
    /// releases it, and no other lock is taken under it (like `Theme`'s leaf
    /// lock).
    waker: Mutex<Option<Waker>>,
    /// Text OSC 52 has pending for the main queue. `Arc`, because the main
    /// queue's job wants `'static` and `Wake`'s call only gives `&self`; the
    /// job holds not `ShellWake` but only the slot.
    pending_copy: Arc<PendingCopy>,
    /// Whether the title job is waiting on the main queue — **at most one**
    /// job in the queue (`PendingCopy`'s pattern, a flag instead of a
    /// payload: the title itself is in the session, the job reads it).
    title_pending: Arc<AtomicBool>,
    /// Whether the search count's scrollback news is waiting on the main
    /// queue — `title_pending`'s twin.
    search_pending: Arc<AtomicBool>,
    /// Whether the command memory's turn is waiting on the main queue
    /// ([`TerminalPane::remember_commands`]) — `search_pending`'s twin: at most one job.
    memory_pending: Arc<AtomicBool>,
    /// The remote-session probe's arm and pending job; `Arc`, because
    /// the main queue's job holds it.
    remote_probe: Arc<RemoteProbe>,
    /// The login probe of the remote session: the same two bits as
    /// [`Self::remote_probe`] — armed on the remote edge while the user's ssh
    /// has not logged in, every output throws one check
    /// ([`TerminalPane::login_check`]); the login is the indicator's start.
    login_probe: Arc<RemoteProbe>,
    /// Whether the running program reads the keyboard itself: the same two
    /// bits again — armed on the `C` edge, settled by the raw modes
    /// ([`TerminalPane::probe_program`]) — but its job is **delayed**
    /// ([`PROBE_DELAY`]) and reads the moment it runs, so a burst of output
    /// is one probe and an idle pane runs none.
    program_probe: Arc<RemoteProbe>,
    /// The probe of a pane that waits for the program it was opened for
    /// ([`TerminalPane::probe_program_wait`]): the same two bits, armed at the pane's birth and
    /// until the terminal has drawn something. Never armed in any other pane.
    wait_probe: Arc<RemoteProbe>,
    /// Which program the pane runs, for its tab's icon: the same two bits again — armed on the
    /// `C` edge of a local command and on the edges of the remote shell's, a first look at once
    /// (the command's line is on the screen), then one look per [`IDENTITY_DELAY`] of output
    /// until the process table names the program ([`TerminalPane::probe_identity`]).
    identity_probe: Arc<RemoteProbe>,
    /// The listening ports' probe ([`PortProbe`]): on with `[shell] ports`,
    /// every edge (output, `C`, a prompt) schedules one delayed scan.
    pub(crate) port_probe: Arc<PortProbe>,
    /// Whether the environment's news is waiting on the main queue
    /// ([`TerminalPane::resolve_environment`]) — at most one job.
    environment_pending: Arc<AtomicBool>,
    /// Whether the stale-link news is waiting on the main queue —
    /// `search_pending`'s twin: at most one job.
    link_pending: Arc<AtomicBool>,
    /// Whether the news of a program's view is waiting on the main queue —
    /// `search_pending`'s twin: at most one job ([`TerminalPane::drain_views`]).
    views_pending: Arc<AtomicBool>,
    /// Whether the pointer shape's news is waiting on the main queue —
    /// `search_pending`'s twin: at most one job.
    pointer_pending: Arc<AtomicBool>,
    /// Whether the block index's news is waiting on the main queue —
    /// `search_pending`'s twin: at most one job.
    blocks_pending: Arc<AtomicBool>,
    /// Whether "Jump to latest"'s news is waiting on the main queue —
    /// `search_pending`'s twin: at most one job.
    unseen_pending: Arc<AtomicBool>,
    /// Whether the bootstrap's `up` check is waiting on the main queue
    /// ([`TerminalPane::check_remote_up`]) — at most one job.
    up_pending: Arc<AtomicBool>,
    /// Whether the "typed after the login" check is waiting on the main queue
    /// ([`TerminalPane::check_remote_typed`]) — at most one job.
    typed_pending: Arc<AtomicBool>,
    /// Whether the activity news ([`PaneHost::activity_changed`]) is waiting
    /// on the main queue — `title_pending`'s twin: at most one job, which
    /// reads the latest activity.
    activity_pending: Arc<AtomicBool>,
    /// Whether the notifications' news ([`PaneHost::program_notification`])
    /// is waiting: one job, which takes every notification waiting.
    notes_pending: Arc<AtomicBool>,
}

/// The two bits of the remote-session probe — and of the login
/// probe (the same semantics with "logged in" for "decided") and the program
/// probe (with "raw" for it, its job delayed): the **arm** (no
/// definitive answer yet for this command) and the **pending job** (a probe is
/// in the main queue — at most one, `title_pending`'s pattern).
///
/// The arm is set on the `C` edge; while set, every `wake` (output from the
/// PTY) throws a job, a definitive answer drops it and later output does not
/// probe. The cost of a running `cat` is a single probe.
///
/// **The job drops the arm before probing**, not after, and re-arms on an
/// undecided answer: while a probe runs, a new `C` on the reader thread can
/// set the arm and throw a new job, and if the ending old command's definitive
/// answer dropped it the new command would never be probed.
#[derive(Debug, Default)]
struct RemoteProbe {
    armed: AtomicBool,
    pending: AtomicBool,
}

impl RemoteProbe {
    /// The `C` edge: sets the arm; `true` if a job is to be thrown at the main queue.
    fn command_started(&self) -> bool {
        self.armed.store(true, Ordering::Release);
        self.claim()
    }

    /// The output edge (reader thread, possibly under the `Term` lock): `true`
    /// if the arm is set and no job is waiting. A single atomic read when unarmed.
    fn output(&self) -> bool {
        self.armed.load(Ordering::Acquire) && self.claim()
    }

    /// Takes the pending job's slot; `false` if one is already pending.
    fn claim(&self) -> bool {
        !self.pending.swap(true, Ordering::AcqRel)
    }

    /// The head of the main-queue job: releases the slot and drops the arm; if
    /// the arm is not set (a definitive answer was given) there is no probe.
    fn begin(&self) -> bool {
        self.pending.store(false, Ordering::Release);
        self.armed.swap(false, Ordering::AcqRel)
    }

    /// Undecided answer: the arm is set back, no job is thrown — the next
    /// output throws one. Also the login probe's arming on the remote edge.
    fn rearm(&self) {
        self.armed.store(true, Ordering::Release);
    }

    /// A claimed job that could not be scheduled gives its slot back; the arm
    /// stays, so the next edge tries again.
    fn release(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

/// The listening ports' probe: whether it is **on** (`[shell] ports`; never in a
/// timed run) and the **pending** delayed job — at most one in the main
/// queue ([`PORTS_DELAY`]), `title_pending`'s pattern. Not armed per command
/// like [`RemoteProbe`]: a background server outlives its command, so every
/// edge may have opened or closed a port. An idle pane has no edge and runs
/// no scan; an edge costs one atomic swap.
#[derive(Debug, Default)]
pub(crate) struct PortProbe {
    on: AtomicBool,
    pending: AtomicBool,
}

impl PortProbe {
    fn new(on: bool) -> Self {
        Self {
            on: AtomicBool::new(on),
            pending: AtomicBool::new(false),
        }
    }

    /// An edge: `true` if the probe is on and no job is waiting — the caller
    /// schedules one.
    fn edge(&self) -> bool {
        self.on.load(Ordering::Acquire) && !self.pending.swap(true, Ordering::AcqRel)
    }

    /// The head of the job: releases the slot; `false` if the probe was
    /// turned off meanwhile.
    fn begin(&self) -> bool {
        self.pending.store(false, Ordering::Release);
        self.on.load(Ordering::Acquire)
    }

    /// A claimed job that could not be scheduled gives its slot back.
    fn release(&self) {
        self.pending.store(false, Ordering::Release);
    }

    pub(crate) fn is_on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    pub(crate) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Release);
    }
}

/// How long after an edge (output, `C`, a prompt) the listening ports are
/// scanned — a **design constant**, not a measurement. A server prints its
/// address once its port is open (measured on `next dev`: the port is open
/// when `Local:` prints), so the scan after that line finds it; the delay
/// folds a burst of output into one scan and stays short next to the time it
/// takes to read the line and reach for the mouse.
const PORTS_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// How long an unfinished block index waits for its next step while output
/// streams ([`TerminalPane::drive_chunk`]) — a display frame at 60 Hz, a
/// **design constant**: the frame path tells the index of output at most
/// once a frame, and a scan that keeps restarting under streaming output
/// must not take the main thread and `Term` turn after turn.
const BLOCK_PACE: std::time::Duration = std::time::Duration::from_millis(16);

/// How long after an edge (`C`, output) the program probe reads the PTY's
/// modes — a **design constant**, not a measurement.
///
/// Why not at once: at `C` the modes are still the shell's own, cooked from
/// ZLE's hand-off, and a REPL prints its banner in canonical mode and goes
/// raw only for its first prompt. A job that read at the edge would say "not
/// raw" exactly when the program is about to be; read a little later, it
/// sees the program's own mode, and the prompt printed after the switch is a
/// new edge that schedules the next look. The value folds a burst of output
/// into one probe and stays well under the time a person takes to start
/// typing at a prompt that just appeared, so the dock is gone before the first
/// key. A program that goes raw after its last output and later than this
/// stays unseen — the dock stays, today's behaviour, the safe direction.
const PROBE_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// How long the identity probe lets a burst of output gather before it looks at the process
/// table again. Slower than [`PROBE_DELAY`]: a command whose program the table does not know (a
/// build tool's helper, a script of its own) is asked once per delay for as long as it prints,
/// and the icon is not a decision the next keystroke waits for.
const IDENTITY_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// How many times the identity probe looks at the process table for one command before it gives
/// up on a program nobody names: at least ten seconds of output at [`IDENTITY_DELAY`].
const IDENTITY_LOOKS: u16 = 40;

impl ShellWake {
    /// Throws the remote-session probe to the main queue ([`RemoteProbe`]).
    fn dispatch_remote_probe(&self) {
        let probe = Arc::clone(&self.remote_probe);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            // If the pane closed in the meantime there is no shell to probe.
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            let outcome = pane.probe_remote();
            // The remote state's edge is the edge of the upload queue, the
            // window title and the tab's label ([`TerminalPane::remote_or_title_changed`]).
            if outcome.changed {
                pane.remote_or_title_changed();
            }
            if outcome.undecided {
                probe.rearm();
            }
        });
    }

    /// Throws the login check to the main queue ([`ShellWake::login_probe`]).
    fn dispatch_login_probe(&self) {
        let probe = Arc::clone(&self.login_probe);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            if pane.login_check() {
                probe.rearm();
            }
        });
    }

    /// Schedules the listening ports' scan on the main queue **after
    /// [`PORTS_DELAY`]** if the probe is on and none is waiting
    /// ([`PortProbe`]); the job releases its slot before scanning, so an edge
    /// that arrives meanwhile schedules the next one.
    fn poke_ports(&self) {
        if !self.port_probe.edge() {
            return;
        }
        let Ok(when) = DispatchTime::try_from(PORTS_DELAY) else {
            self.port_probe.release();
            return;
        };
        let probe = Arc::clone(&self.port_probe);
        let (id, lookup) = (self.id, self.lookup);
        let _ = DispatchQueue::main().after(when, move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.scan_ports();
            }
        });
    }

    /// Throws the wait probe to the main queue ([`ShellWake::wait_probe`]): the terminal of a
    /// pane that waits for its program said something. A look that found nothing drawn yet
    /// arms the next.
    fn dispatch_wait_probe(&self) {
        let probe = Arc::clone(&self.wait_probe);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            if pane.probe_program_wait() {
                probe.rearm();
            }
        });
    }

    /// Throws the program probe to the main queue **after [`PROBE_DELAY`]**
    /// ([`ShellWake::program_probe`]); the job drops its slot before reading,
    /// so an edge that arrives while it runs schedules the next look.
    fn dispatch_program_probe(&self) {
        let Ok(when) = DispatchTime::try_from(PROBE_DELAY) else {
            self.program_probe.release();
            return;
        };
        let probe = Arc::clone(&self.program_probe);
        let (id, lookup) = (self.id, self.lookup);
        let _ = DispatchQueue::main().after(when, move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            if pane.probe_program() {
                probe.rearm();
            }
        });
    }

    /// Throws the identity probe to the main queue ([`ShellWake::identity_probe`]): at once for a
    /// command's start (`delay` is `None`), after [`IDENTITY_DELAY`] for output. A look that
    /// changed what the pane is says so to the tab; one that could not tell arms the next.
    fn dispatch_identity_probe(&self, delay: Option<std::time::Duration>) {
        let probe = Arc::clone(&self.identity_probe);
        let (id, lookup) = (self.id, self.lookup);
        let job = move || {
            if !probe.begin() {
                return;
            }
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            let outcome = pane.probe_identity();
            if outcome.changed {
                pane.host().program_changed(id);
            }
            if outcome.undecided {
                probe.rearm();
            }
        };
        match delay {
            None => DispatchQueue::main().exec_async(job),
            Some(delay) => {
                let Ok(when) = DispatchTime::try_from(delay) else {
                    self.identity_probe.release();
                    return;
                };
                let _ = DispatchQueue::main().after(when, job);
            }
        }
    }

    /// Takes the leaf lock; if poisoned it continues with what is inside — the
    /// slot's only invariant is "either a `Waker` exists or not" and it cannot
    /// have a half-written state.
    fn slot(&self) -> MutexGuard<'_, Option<Waker>> {
        self.waker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Detaches the `Waker` from the slot and hands it to the caller — so that
    /// it drops on the main thread ([`ShellWake::waker`]). The second call is `None`.
    fn detach(&self) -> Option<Waker> {
        self.slot().take()
    }

    /// A command's edge: the owner reads the pane's activity again on the
    /// next main-queue turn ([`PaneHost::activity_changed`]). The flag drops
    /// before the job reads, so an edge after the read schedules the next.
    fn announce_activity(&self) {
        if self.activity_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.activity_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.host().activity_changed(id);
            }
        });
    }

    /// A command started: the main queue's next turn reads its line into the pane's command
    /// memory ([`bt_core::Session::remember_commands`]) while the rows that carry it are still
    /// on the grid. At most one job waits; a second start folds into it (the memory reads
    /// every command since its last look). Reader thread, the `Term` lock may be held.
    fn remember_soon(&self) {
        if self.memory_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.memory_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.store(false, Ordering::Release);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.remember_commands();
            }
        });
    }
}

impl Wake for ShellWake {
    fn wake(&self) {
        // Reader thread; the `Term` lock may be held. One job: throw the
        // "open the link" job to the main queue and return at once.
        // The waker is **not copied**, it is called under the lock: a copy
        // could end up as the last reference here and drop on the reader
        // thread — the very path detaching closed.
        if let Some(waker) = self.slot().as_ref() {
            waker.wake();
        }
        // If the remote-session probe stayed undecided this output re-triggers
        // it; when unarmed the cost is one atomic read.
        if self.remote_probe.output() {
            self.dispatch_remote_probe();
        }
        // The user's ssh logs in with output (a prompt, the MOTD): one check
        // per output edge while armed; one atomic read otherwise.
        if self.login_probe.output() {
            self.dispatch_login_probe();
        }
        // A program that goes raw prints its prompt after the switch: while
        // armed, an edge with no look pending schedules one.
        if self.program_probe.output() {
            self.dispatch_program_probe();
        }
        // A pane that waits for its program: has the terminal drawn anything yet.
        if self.wait_probe.output() {
            self.dispatch_wait_probe();
        }
        // The program the process table has not named yet: one look per burst of output.
        if self.identity_probe.output() {
            self.dispatch_identity_probe(Some(IDENTITY_DELAY));
        }
        // A server prints its address once it listens; a burst is one scan.
        self.poke_ports();
    }

    fn child_exit(&self, code: Option<i32>) {
        // The shell is gone, the pane has nothing to stand on: **that window**
        // closes, not the application. Closing goes through the
        // window's own `windowWillClose:` — the red button, ⌘W and `exit` reach
        // the same sequence.
        //
        // **In a timed run** the old path: directly `terminate:`. The report
        // reads the window's counters and if the window dropped off the list
        // before the report, when the smoke recipe ended shorter than the
        // deadline the report would run with an empty list (`will_terminate`'s doc).
        //
        // It is thrown to the main queue for two reasons and both are required:
        // AppKit wants the main thread, and this call arrives **on the reader
        // thread** — a synchronous path to closing would make the reader thread
        // wait on its own closing (`wake.rs` → ownership).
        //
        // **Known limit:** the shell's last output may not reach the screen.
        // alacritty orders it `ChildExit` → `Wakeup`, so when we get here the
        // last byte may not have been drawn yet; and closing runs without a
        // vsync in between. Guaranteeing it would be either a magic delay or
        // adding "damage exhausted, exit now" semantics to the display link —
        // the second would put terminal knowledge into the renderer. When the
        // `bateri -e cmd` path arrives it will be designed together with
        // `drain_on_exit`.
        let (timed, id, lookup) = (self.timed, self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if timed {
                NSApplication::sharedApplication(mtm).terminate(None);
                return;
            }
            // If the pane closed in the meantime (⌘W's `SIGHUP` killed the
            // shell and the news came later) there is nothing to close. Closing
            // is the owner's job ([`PaneHost::shell_exited`]).
            if let Some(pane) = lookup(mtm, id) {
                pane.ivars().exit_status.set(code);
                pane.host().shell_exited(id);
            }
        });
    }

    fn copy_to_clipboard(&self, text: String) {
        // Reader thread, the `Term` lock may be held: the text goes to the
        // lock-free slot, at most **one** job to the main queue (`PendingCopy`'s
        // doc). If there is text waiting in the slot the job that will take it
        // is already in the queue.
        //
        // The owner chooses the pasteboard ([`PaneHost::copy_to_clipboard`];
        // default the general pasteboard, the same as Cmd-C's); the job's order
        // is for the same reason as `child_exit`'s: the main queue. If the pane
        // closed in the meantime the text is dropped.
        if self.pending_copy.put(text) {
            let pending = Arc::clone(&self.pending_copy);
            let (id, lookup) = (self.id, self.lookup);
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    announce_copy(&pending, pane.host(), id);
                }
            });
        }
    }

    fn title_changed(&self) {
        // Reader thread (or the settings watcher's thread), the `Term` lock
        // may be held: set the flag, return if a job is already waiting.
        if self.title_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.title_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            // If the pane closed in the meantime there is no title to write either
            // (the flag stays set; a closed pane's news is dropped anyway).
            if let Some(pane) = lookup(mtm, id) {
                // The remote state's edge (`D`/`A`'s deletion) is also the
                // upload queue's edge — it first, then the owner reads the title.
                announce_title(&pending, || pane.remote_edge(), pane.host(), id);
            }
        });
    }

    fn search_changed(&self) {
        // Reader thread, the `Term` lock may be held (or the main thread's
        // `resize`): `title_changed`'s pattern — at most one job in the main
        // queue. The core already reports on the edge; this flag folds the
        // second of two reports while the job waits in the queue.
        if self.search_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.search_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            // Also works in a background tab: the news is not tied to the frame
            // path. If the pane closed in the meantime there is nothing to count.
            if let Some(pane) = lookup(mtm, id) {
                pane.kick_search();
            }
        });
    }

    fn command_started(&self) {
        // The tab's ring hears every start; it asks for no frame, so the
        // timed run's tokens are not its concern.
        self.announce_activity();
        // Reader thread, lock-free. A timed run does not detect: its tokens
        // must stay as today (and the fixed script has no integration either).
        if self.timed {
            return;
        }
        self.remember_soon();
        if self.remote_probe.command_started() {
            self.dispatch_remote_probe();
        }
        if self.program_probe.command_started() {
            self.dispatch_program_probe();
        }
        if self.identity_probe.command_started() {
            self.dispatch_identity_probe(None);
        }
        self.poke_ports();
    }

    fn phase_edge(&self) {
        // Reader thread, lock-free: a prompt or a command's end — the
        // tab's ring stops or its "finished" mark comes.
        self.announce_activity();
        // A command's end: its servers stopped listening, or a background
        // one started without a word.
        self.poke_ports();
    }

    fn remote_command_edge(&self) {
        // Reader thread, lock-free: a command on the far end of ssh started
        // or ended — the tab's indicator alone hears it, and its icon: the command's line is
        // all there is to know the program by on this side.
        self.announce_activity();
        if !self.timed {
            self.remember_soon();
        }
        if !self.timed && self.identity_probe.command_started() {
            self.dispatch_identity_probe(None);
        }
    }

    fn mirror_changed(&self) {
        // Reader thread, per keystroke: the dock reads the mirror from the session on
        // its own frames, nobody follows the change.
    }

    fn environment_changed(&self) {
        // Reader thread, after the ledger's lock: the report or its directory
        // changed — one job, which reads the report itself.
        if self.timed || self.environment_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.environment_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.store(false, Ordering::Release);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.resolve_environment();
            }
        });
    }

    fn notification(&self) {
        // Reader thread: one job, which takes what waits in the ledger.
        if self.timed || self.notes_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.notes_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.store(false, Ordering::Release);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(pane) = lookup(mtm, id) else {
                return;
            };
            let Some(session) = pane.session().cloned() else {
                return;
            };
            for note in session.take_notifications() {
                pane.host()
                    .program_notification(id, note.title.as_deref(), &note.body);
            }
        });
    }

    fn completion_changed(&self) {
        // Reader thread. The shell waits for the answer, so there is one job per word
        // of it, none folded into another.
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.completion_changed();
            }
        });
    }

    fn program_status_changed(&self) {
        // Reader thread, lock-free: a program said what it is doing — the
        // tab's ring, its waiting mark and its finished tick hear it.
        self.announce_activity();
    }

    fn screen_changed(&self) {
        // Reader thread, under the `Term` lock, lock-free: a program took the
        // whole screen or gave it back — the tab's ring hears it (a full-screen
        // program gets none), whether or not the pane draws.
        self.announce_activity();
    }

    fn remote_up(&self) {
        // Reader thread, lock-free: `command_started`'s gate (a timed run
        // learns nothing) and `title_changed`'s at-most-one job.
        if self.timed || self.up_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.up_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.store(false, Ordering::Release);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.check_remote_up();
            }
        });
    }

    fn remote_typed(&self) {
        // The main thread, inside the input call: `remote_up`'s gate and its
        // at-most-one job, the check on the next main-queue turn.
        if self.timed || self.typed_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.typed_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.store(false, Ordering::Release);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.check_remote_typed();
            }
        });
    }

    fn link_hover_lost(&self) {
        // The frame path (main thread, after the `Term` lock): the hover's stamp
        // went stale and the slot was dropped. The view re-finds the link if ⌘
        // is still down (`BateriView::link_lost`) — on the next main-queue turn,
        // not inside the frame; at most one job (`search_changed`'s pattern).
        if self.link_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.link_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.view().link_lost();
            }
        });
    }

    fn view_changed(&self) {
        // The reader thread (or the thread of the call the news answers), and the
        // `Term` lock may be held — a command's end or the child's exit that tore
        // the view down says so under it — while the desk's own locks are not: a
        // program's view has something for the pane, or a wait that only the pane
        // has a clock for. Nothing is taken here (the three prohibitions of
        // `Wake`); the pane takes everything on the next main-queue turn — no
        // frame; at most one job (`search_changed`'s pattern). The flag goes down
        // **before** the take, so news that comes while the pane acts on it is
        // another job.
        if self.views_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.views_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.drain_views();
            }
        });
    }

    fn pointer_changed(&self) {
        // The reader thread, under the `Term` lock or right after the scan:
        // the shape the program asks for changed. The view redoes its cursor
        // rectangles on the next main-queue turn — no frame; at most one job
        // (`search_changed`'s pattern).
        if self.pointer_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.pointer_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.view().sync_cursor_rects();
            }
        });
    }

    fn blocks_changed(&self) {
        // The frame path (main thread, after the `Term` lock): the history
        // moved while the block marks are wanted. The index is driven on the
        // next main-queue turn, not inside the frame; at most one job
        // (`search_changed`'s pattern).
        if self.blocks_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.blocks_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.kick_search();
            }
        });
    }

    fn unseen_changed(&self) {
        // The frame path (main thread, after the `Term` lock): the count of
        // lines below a scrolled window changed. The button follows on the
        // next main-queue turn, not inside the frame; at most one job
        // (`search_changed`'s pattern) — the job reads the latest count.
        if self.unseen_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.unseen_pending);
        let (id, lookup) = (self.id, self.lookup);
        DispatchQueue::main().exec_async(move || {
            pending.swap(false, Ordering::AcqRel);
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.refresh_jump();
            }
        });
    }
}

/// `bt-gpu`'s alternate-screen notifier: throws the work **to the main queue**.
///
/// Its call comes from the frame path, i.e. already from the main thread —
/// the queue is not for a thread hop but to **defer by one turn**: at the
/// moment of the call the frame has been drawn and changing the window
/// geometry (drawable size, grid, `DisplayLink` layout) there would pull the
/// rug from under the drawn frame.
///
/// **Pane id, not a targetless action.** The responder chain goes to the key
/// window: exiting vim in a background tab would resize the wrong pane. The
/// job captures the id (`id`), finds the pane through the owner's path
/// ([`PaneLookup`]) and drops if it cannot — if the pane closed in the
/// meantime there is nothing to resize either.
///
/// The only thing it captures is an integer. The reason for the old "captures
/// nothing" rule was a **reference cycle** (`DisplayLink` sits in the pane's
/// ivar, a closure holding the pane would tie it to itself); an integer opens
/// no cycle. Besides, `exec_async` wants `Send` and the pane object is pinned
/// to the main thread — there was nothing else it could hold anyway.
///
/// It carries no payload: the receiver re-reads the truth
/// ([`TerminalPane::alt_screen_did_change`]), so two transitions chasing each
/// other (vim open-close) cannot act on a stale value.
fn alt_screen_notifier(id: u64, lookup: PaneLookup) -> Box<dyn Fn()> {
    Box::new(move || {
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.alt_screen_did_change();
            }
        });
    })
}

/// `bt-gpu`'s block-marks notifier ([`alt_screen_notifier`]'s pattern): the
/// drawn block marks changed under a still pointer, so the view asks again
/// where the pointer is — on the next main-queue turn, not inside the frame.
fn marks_notifier(id: u64, lookup: PaneLookup) -> Box<dyn Fn()> {
    Box::new(move || {
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.view().recheck_block_hover();
            }
        });
    })
}

/// Whether the identity probe looks again after `looks` looks at the process table of one
/// command, `wait` being what the table left it ([`after_table`]): a command nobody names (a
/// server, `tail -f`) is looked at this many times while it prints and then left alone — what it
/// says of itself (`OSC 7501`) is still heard.
fn keep_looking(wait: bool, looks: u16) -> bool {
    wait && looks < IDENTITY_LOOKS
}

/// What a look at the process table leaves the identity probe to keep and to do: the program it
/// named, if it did, and whether to look again at the next output — only while neither it nor the
/// command's line has named one. A line
/// that names a program is enough to rest on: the table would only second it. A shell in the
/// foreground is no answer and looks again: it is most often a program's launcher in the moment
/// before it replaces itself with the program (Pi's `sh`, Cursor CLI's `bash`), and kept as one
/// it would stand over the line that named the program.
fn after_table(seen: Seen, line: Option<Kind>) -> (Option<Kind>, bool) {
    match seen {
        Seen::Kind(Kind::Shell) => (None, true),
        Seen::Kind(kind) => (Some(kind), false),
        Seen::Waiting | Seen::Nothing => (None, line.is_none()),
    }
}

/// The program of the command that just ended, from what [`TerminalPane::program_kind`] last saw
/// (`ran`: the command it was seen during, and the kind) and the newest command now: what it saw
/// counts only if that is the command that ended; anything older is a command that came and went
/// unseen, and the pane was at its prompt. By the command, not by a count of ends: a program that
/// says it is done and then the command's own end are two ends of one command, and they may be
/// noticed together.
fn kind_of_end<K: PartialEq>(ran: Option<(K, Kind)>, newest: Option<K>) -> Kind {
    ran.filter(|(seen, _)| newest.as_ref() == Some(seen))
        .map_or(Kind::Shell, |(_, kind)| kind)
}

/// What the pane has read of the program it runs, kept for the tab's icon
/// ([`TerminalPane::program_kind`]). Main thread only.
#[derive(Clone, Copy, Debug, Default)]
struct ProgramMemo {
    /// What the line of the newest command (ours or the remote shell's) said, by its id: read
    /// once, from the screen, when the command was first looked at — the row scrolls away.
    line: Option<(CommandId, Option<Kind>)>,
    /// What the process table named, by the local command's generation. Only a program it named
    /// is kept: "nothing known" is asked again.
    group: Option<(u64, Kind)>,
    /// What the pane was last seen to run, and during which command: the program of the command
    /// that ends next, which is what the tab keeps showing for it ([`TerminalPane::ended_kind`]).
    ran: Option<(CommandId, Kind)>,
    /// How many times the process table was looked at for the local command of this generation
    /// without naming a program (bounded by [`IDENTITY_LOOKS`]).
    looks: Option<(u64, u16)>,
}

/// Result of the remote-session probe ([`TerminalPane::probe_remote`]): two
/// separate answers, because their consumers are separate — undecidedness
/// re-arms (the pane's job), a change in the remote state refreshes the title
/// and the tab's label (the window's job).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteProbeOutcome {
    /// The answer is undecided: the arm stays set, the next output probes again.
    pub(crate) undecided: bool,
    /// The session's remote state changed (the return of `Session::set_remote`).
    pub(crate) changed: bool,
}

/// The pane's state. `OnceCell`: the session and link are born once inside
/// `start`, then only read. The view, surface and renderer are born in the
/// constructor.
///
/// **The window is not held here**: the pane is the window's `contentView`,
/// i.e. the window holds it strongly and a back reference would be a cycle.
/// The window is looked at with `NSView::window` whenever needed (scale, key bit).
pub struct PaneIvars {
    /// Our own counter ([`AppDelegate`] hands it out, from the same counter as
    /// the windows'): the key by which jobs returning from the reader thread
    /// to the main queue find the pane (`AppDelegate::pane`).
    id: u64,
    /// The timed run's recipe, from the birth package (`Copy`): the focus path
    /// asks it on every application switch ([`TerminalPane::apply_focus`]).
    run: Option<Run>,
    /// Owner of the events ([`PaneHost`]).
    host: Rc<dyn PaneHost>,
    /// The path by which main-queue returns find the pane ([`PaneLookup`]).
    lookup: PaneLookup,
    /// The half of the birth package that `start` consumes; `None` after `start`.
    birth: RefCell<Option<Birth>>,
    /// The settings' font — the point-size delta is applied to it
    /// ([`TerminalPane::change_zoom`]); its live change is [`TerminalPane::set_font`].
    font: RefCell<FontOptions>,
    /// Resolved value of Reduce Motion — the search panel's animation looks
    /// at it too; its live change is [`TerminalPane::set_reduce_motion`].
    reduce_motion: Cell<bool>,
    /// Resolved mode of the wheel — the search's trip to a match looks at it
    /// too; its live change is [`TerminalPane::set_smooth_scroll`].
    smooth_scroll: Cell<bool>,
    /// Whether a page's boxes are pulled past their ends (`[motion] scroll_bounce`), read by
    /// [`TerminalPane::page_scrolling`]; its live change is [`TerminalPane::set_scroll_bounce`].
    scroll_bounce: Cell<bool>,
    /// Resolved form of the scroll bar: the grid's reserve
    /// ([`TerminalPane::sync_geometry`]) reads it from the first geometry on,
    /// the link gets it in `start_session`; its live change is
    /// [`TerminalPane::set_scrollbar_mode`].
    scrollbar: Cell<ScrollbarMode>,
    /// What the content does at the pane's top edge (`[appearance]
    /// content_edge`), the scroll bar's sibling: the grid's top reserve
    /// ([`TerminalPane::sync_geometry`]) reads it from the first geometry on,
    /// so it is the birth settings' from `new`; the link gets it in
    /// `start_session`; its live change is [`TerminalPane::set_content_edge`].
    content_edge: Cell<ContentEdge>,
    /// The radii, in points, of the pane's bottom left and right corners:
    /// what the container tells it ([`TerminalPane::set_corners`]) and the
    /// grid's and the dock's side margin follows ([`CellMetrics::with_corners`]).
    /// Zero until told: a square corner, the gutter alone.
    corners: Cell<(f64, f64)>,
    /// `Rc`: the renderer is pinned to the main thread (see `bt_gpu::DisplayLink`)
    /// and the link holds a copy too.
    renderer: Rc<Renderer>,
    /// The terminal view's layer — this pane owns it: it is
    /// hung on the view here and its scale is set from the window
    /// (`sync_geometry`); `bt-gpu` draws into it through [`Surface`].
    layer: Retained<CAMetalLayer>,
    /// The wgpu surface over `layer`; shared with the link, which acquires
    /// each frame's texture from it.
    surface: Rc<Surface>,
    /// The inputs of the mouse translation are refreshed with the pane's size
    /// (`set_metrics`); this view is also the source of the geometry (`sync_geometry`).
    view: Retained<BateriView>,
    /// The unfocused pane's dim veil (`[appearance] dim_unfocused_splits`),
    /// a sibling of the Metal layer — it is not in the frame path, its
    /// composition is CoreAnimation's. The owner determines its visibility.
    dim: Retained<DimOverlay>,
    /// The veil over the **grid** while the connection to the server of the
    /// terminal the pane shows is gone ([`TerminalPane::set_connection`]): not
    /// the dock — its context row says what is happening and stays at full
    /// clarity. CoreAnimation's, like [`PaneIvars::dim`]: it asks for no frame.
    link_veil: Retained<DimOverlay>,
    /// What the pane wears while the program it was opened for is on its way
    /// ([`crate::program_wait`]): there from the pane's birth until there is something to see
    /// ([`TerminalPane::end_program_wait`]). `None` in a pane that was not opened for a program,
    /// and once the wait is over. Only in memory: a pane shown again is not waiting.
    program_wait: RefCell<Option<Retained<ProgramWait>>>,
    /// What the header over the pane says while it waits ([`TerminalPane::view_head`]): the
    /// program and what it opens, with the way out a view has. There and gone with
    /// [`PaneIvars::program_wait`].
    wait_words: RefCell<Option<pencere_view::Words>>,
    /// The cover waits for the first page of a view that has started
    /// ([`TerminalPane::wait_for_page`]), and no longer for what the terminal draws.
    page_wait: Cell<bool>,
    /// The page's own failure said its line in the log ([`PageHost::ended`]), with the words it
    /// failed with: the end of the view it brings is not said again ([`TerminalPane::note_view_end`]).
    view_end_said: Cell<bool>,
    /// How the connection stands for the terminal the pane shows, as the
    /// application's bridge last said (`Live` for a pane that shows its own
    /// shell). Passive states ([`PaneLink::is_passive`]) take the keys.
    connection: Cell<PaneLink>,
    /// The card's frame: the topmost child, above the veil
    /// ([`crate::card`]). Invisible unless the pane is one of several.
    card_frame: Retained<FrameBox>,
    /// The pane has a header over it (`pane_head`): its top corners and its card's
    /// light are the header's ([`TerminalPane::set_headed`]).
    headed: Cell<bool>,
    /// The ⌘-hovered OSC 8 link's target and its text: above the
    /// terminal and the search panel, below the dim veil. AppKit's, outside the
    /// frame path; shown by [`TerminalPane::set_link_target`].
    link_label: (Retained<LinkLabel>, Retained<NSTextField>),
    /// What the pane says of its terminal of this Mac while it is on its way — a dim line in the
    /// top left corner led by three moving bars, shown once, two seconds after the pane was
    /// born without it ([`TerminalPane::wait_for_terminal`]), and, ten seconds in, a link to an
    /// ordinary shell instead ([`TerminalPane::open_ordinary_shell`]). AppKit's, outside the frame
    /// path; the line takes no hit.
    wait_line: crate::wait_line::WaitLine,
    /// What the pane asks its stream's owner of when the person chooses the ordinary shell
    /// ([`bt_core::PtyOps::ordinary_instead`]) — the owner's own ops, not the wrapper the session
    /// holds — and the pid whose wait the pane shows. Kept while the pane waits, and while a wait
    /// that ended before the pid was known may begin again ([`bt_core::ChildPid::waits_again`]).
    wait_ops: RefCell<Option<(Arc<dyn bt_core::PtyOps>, bt_core::ChildPid)>>,
    /// What the pane was born with that its session cannot say until its terminal has come: the
    /// directory it starts in and the line it types first ([`saved_while_waiting`]).
    born_with: RefCell<(Option<std::path::PathBuf>, Option<String>)>,
    link: OnceCell<DisplayLink>,
    /// What a still of the pane keeps between two ([`TerminalPane::snapshot`]): its frame, its
    /// buffers and the textures the picture is shrunk through. Empty until a card first asks and
    /// given back when the card goes ([`TerminalPane::release_snapshot`]).
    shot: RefCell<Option<Shot>>,
    /// The second step of the closing sequence is called from here; `DisplayLink`
    /// holds a copy too but reaching there after `stop()` would be wrong.
    session: OnceCell<Arc<Session>>,
    /// Whether the shell is the PTY's child or its child's child — written at
    /// the same moment as the session, **from the command**
    /// ([`TerminalPane::start_session`]); detecting the running job finds the
    /// shell with it ([`TerminalPane::foreground`]).
    shell_parent: OnceCell<ShellParent>,
    wake: Arc<ShellWake>,
    /// Cmd +/−/0's temporary point-size delta — **this pane's**: the font that
    /// goes to the renderer is `zoom.apply(&settings.font)` ([`TerminalPane::apply_font`]).
    /// Reset when `size` in the file changes ([`TerminalPane::zoom_after_reload`]).
    zoom: Cell<Zoom>,
    /// How many rows the dock has; `0` → this pane has no dock.
    ///
    /// **Decided when the session is born**: the source is
    /// whether the integration was installed and it is asked **once** in
    /// [`TerminalPane::start`]. The slot exists for that reason: `sync_geometry`
    /// runs on every geometry event and must know the answer when computing the
    /// grid height; asking a second time would mean, in a future where the two
    /// calls can diverge, "the pane lost two rows but there is no dock".
    ///
    /// Consequence: the smoke recipe running `/bin/sh` **does not get** a dock,
    /// so `smoke_shell` and the `cells=8 glyphs=6 rules=15` contract tied to it
    /// stay untouched.
    ///
    /// `Cell`, not `OnceCell`: its pre-launch value is `0` and that is the
    /// **right** answer (no session yet, no first frame either); `OnceCell`
    /// would close this path with an `unwrap`.
    ///
    /// **This field is the current reserve**, not the birth value: it drops to
    /// zero on the alternate screen and comes back on exit. The birth
    /// value is in a separate field ([`PaneIvars::dock_rows_at_birth`]) and
    /// keeping the two apart is required — otherwise leaving the alternate
    /// screen would conjure a dock in a pane that never had one.
    dock_rows: Cell<u16>,
    /// The dock reserve decided when the session is born: `DOCK_ROWS` if the
    /// integration was installed, `0` if not.
    ///
    /// It does **not move** during the run; this is the value the alternate
    /// screen will bring back and its only writer is the session's birth.
    dock_rows_at_birth: Cell<u16>,
    /// The session's persistent identity: goes to the
    /// shell as `TERM_SESSION_ID` and `BATERI_TAB_URL`, `bateri://tab/<id>`
    /// finds the pane with it. Constant for the pane's lifetime; the
    /// in-process [`id`] is a separate thing (the key of main-queue returns).
    uuid: PaneUuid,
    /// Closing has begun ([`TerminalPane::begin_close`]): the pane's window
    /// leaves the list one turn later (`forget_window`) and in the meantime
    /// `AppDelegate::pane` must not find it — so that a stale report from the
    /// reader thread does not act on a closed session and `bateri://tab/`
    /// does not bring a sessionless window to the screen.
    closed: Cell<bool>,
    /// The user chose **Leave Running** for this pane ([`TerminalPane::leave_running`]):
    /// the close that follows lets the terminal a server keeps for it run on instead of
    /// ending it. Spent by that close ([`TerminalPane::end_kept_terminal`]).
    leaving: Cell<bool>,
    /// The scrollback search's panel — born on the first ⌘F: a pane
    /// that never searches carries no views. The query and keys are in the
    /// panel, i.e. **per pane**, and are not forgotten on close.
    search: OnceCell<SearchBar>,
    /// The card a pane with no dock shows its transfer line on ([`UploadCard`]) — born on the
    /// first line such a pane shows.
    upload_card: OnceCell<UploadCard>,
    /// The state of the last query given to the session — the label's input.
    search_status: Cell<SearchStatus>,
    /// Whether the driver of the two indexes — the search's count and the
    /// scroll bar's blocks — is waiting one turn in the main queue
    /// ([`TerminalPane::kick_search`]): so that a second driver is not set
    /// up.
    driving: Cell<bool>,
    /// The pointer over the scroll bar's strip, and the thumb held — what
    /// the view last said ([`TerminalPane::set_scrollbar_hover`],
    /// [`TerminalPane::set_scrollbar_drag`]); with the form and the pane's
    /// visibility, whether the block marks are wanted.
    bar_pointer: Cell<(bool, bool)>,
    /// Whether the pane can be seen — [`TerminalPane::set_visible`]'s last
    /// word; a pane is born seen.
    seen: Cell<bool>,
    /// What an agent holds of this pane's page between its `bateri view` requests (the menu it
    /// asked for, the field the page's keyboard is in) and whether one is carried out now: while it
    /// is, what the page asks of the pane is held back ([`Held`]).
    agent: AgentSession,
    /// Where this pane stands in the order the keyboard came to the panes of the app: the number
    /// [`KEYBOARD_ORDER`] gave when it last came here, 0 while it has not. `bateri ls` tells the
    /// order ([`TerminalPane::keyboard_order`]).
    keyboard_order: Cell<u64>,
    /// The view a program in this pane shows, over the terminal, while it does
    /// ([`TerminalPane::drain_views`]); the terminal's frames stop for as long as
    /// it is there.
    pencere: RefCell<Option<ViewHost>>,
    /// The folder the pane's host keeps on the machine the program runs on, as the program's
    /// `welcome` offers it, and the way to it ([`TerminalPane::offer_stage`]): the files of a
    /// view that starts carry out its transfers there.
    stage: RefCell<Option<bt_shell_common::stage::Offered>>,
    /// What the header over the pane says of a page of the kit, while one is up
    /// ([`TerminalPane::view_head`]: the same words a program's web view has).
    page_words: RefCell<Option<pencere_view::Words>>,
    /// What a page of the kit needs to be used while it is up — a debug demo, or the view a
    /// program opened: whose it is, the handle its input goes by, the filter's text field, the
    /// pointer's tracking area (`crate::native_page`).
    page_up: RefCell<Option<crate::native_page::Page>>,
    /// The page that is up failed and waits to be taken down ([`TerminalPane::page_failed`]).
    page_failure: Cell<bool>,
    /// What bateri made the pane for when it is one of its own tools ([`Tool`]), from its birth.
    tool: Option<crate::launch::Tool>,
    /// What an inspector's page is answered by, while the page is up
    /// ([`TerminalPane::start_inspector`]).
    inspector: RefCell<Option<crate::inspector::Inspecting>>,
    /// The box an inspector shows over the pane's page, where the element it chose is: a veil of
    /// no fill that no click stops at ([`TerminalPane::set_spotlight`]). Made when it is first
    /// asked for.
    spotlight: RefCell<Option<Retained<DimOverlay>>>,
    /// Which wait of the inspector's responder is the one that is armed
    /// ([`TerminalPane::schedule_inspector`]).
    inspector_clock: Cell<u64>,
    /// How many points the text of the page that is up is larger (or smaller) than the terminal's:
    /// what the page said by `text_size` (`pencere_drive::Host::text_size`), 0 for a page that
    /// said none. The terminal's own text does not change by it: it is the page's alone, and
    /// forgotten where the page goes ([`TerminalPane::take_page_down`]).
    page_text_size: Cell<i32>,
    /// How the terminal draws its cursor and its selection, told to the page that is up
    /// (`pencere.terminal_look()`): the part that is the person's settings (`look_base`, from
    /// the birth settings and the save-time path alike, [`TerminalPane::set_terminal_look`]) and
    /// the slot the page's program reads it from, on the module's thread (`look`, the same slot
    /// as the one a page is opened with). The pane only **says** it; the page decides what its
    /// editors take.
    look_base: Cell<TerminalLook>,
    look: LookSlot,
    /// Whether a page of this pane can have a file opened, read by its program on the module's
    /// thread ([`TerminalPane::refresh_opens_files`]).
    opens_files: Arc<AtomicBool>,
    /// The clock that wakes the page up while the pane is not seen and draws no frames
    /// ([`TerminalPane::wake_unseen_page`]): the number of the delayed block that is the one, and
    /// the time it was armed for (`None`: none is armed).
    unseen_wake: Cell<(u64, Option<f64>)>,
    /// The clock that drains the page when it gives up on the oldest sound it is still decoding
    /// ([`TerminalPane::wake_for_sounds`]): the number of the delayed block that is the one, and
    /// the time it was armed for (`None`: none is armed).
    sounds_wake: Cell<(u64, Option<Instant>)>,
    /// The deadlines set on the conversation with that program's view
    /// ([`TerminalPane::wait_for_view`]).
    view_waits: RefCell<Waits>,
    /// The terminal a server keeps whose program is owed its view: the messages the view lives
    /// on did not survive the connection going, or a new bateri showing the terminal. Offered to
    /// the program once its server says what is in front of it
    /// ([`TerminalPane::offer_owed_view`]). `None` when nothing is owed.
    view_owed: RefCell<Option<Resume>>,
    /// A terminal of this Mac shown again had a program's view open: the program is owed a
    /// restart, offered once what runs in the terminal is known ([`TerminalPane::front_polled`]
    /// → [`TerminalPane::offer_restart_here`]).
    restart_here: Cell<bool>,
    /// The poll for what runs in the terminal ([`TerminalPane::front_polled`]) ran out of tries
    /// before the terminal's pid came: it polls again when the pid is said
    /// ([`TerminalPane::terminal_settled`]).
    front_gave_up: Cell<bool>,
    /// The program's view waits behind a card: bateri quit unexpectedly with it open (or a page of
    /// it failed), so it is not offered a restart by itself ([`TerminalPane::restart_view_offered`]
    /// holds the offer back) until the person answers the card ([`TerminalPane::reopen_view`]).
    /// `None` when nothing waits.
    view_hold: RefCell<Option<ViewHold>>,
    /// What the program whose view is up calls itself (`ViewStart::program`): the name its card
    /// says when the view stops ([`TerminalPane::start_view`]); `None` while no view is up.
    view_program: RefCell<Option<String>>,
    /// The questions the program's view has put to the person and that are up
    /// ([`pencere_view::ask`]).
    view_asking: pencere_view::ask::Asking,
    /// The size, in points, the conversation was last told the view's container
    /// is ([`TerminalPane::sync_view_size`]).
    view_size: Cell<(u32, u32)>,
    /// The shell's exit code once it exited normally; `None` before, and for one killed by a
    /// signal ([`TerminalPane::exit_status`]).
    exit_status: Cell<Option<i32>>,
    /// Whether the block marks are wanted, as last told to the session
    /// ([`TerminalPane::refresh_marks_wanted`]).
    marks_wanted: Cell<bool>,
    /// When the block index last stepped while output streamed and it was
    /// unfinished — the start of its pace ([`TerminalPane::blocks_chunk`]);
    /// `None` otherwise.
    block_paced: Cell<Option<Instant>>,
    /// The scroll bar block mark's tip ([`BlockTipParts`]) and the mark it
    /// shows — the same mark again is a no-op.
    block_tip: BlockTipParts,
    tip_for: Cell<Option<BlockHandle>>,
    /// The tip's time of day: the user's short time style (12 or 24 hours),
    /// made at the first tip.
    time_format: OnceCell<Retained<NSDateFormatter>>,
    /// "Jump to latest" ([`JumpLatest`]): above the terminal, under the
    /// dim veil.
    jump: JumpLatest,
    /// "Jump to latest" was clicked and the window is on its way down, with
    /// the count it had then: the button stays hidden until the count is
    /// zero — output during the glide must not bring it back for a moment
    /// — or another scroll input takes the window
    /// ([`TerminalPane::poke_scrollbar`]).
    jumping: Cell<Option<u32>>,
    /// Upload of a Finder drop to the remote directory: queue,
    /// progress and result line ([`crate::upload::Transfers`]). The queue is
    /// **this pane's ssh connection's** — switching to another tab does not stop it.
    uploads: RefCell<Transfers>,
    /// The first connection's row: the question after the login, the wait while bateri goes up,
    /// and the end ([`crate::setup_row`]). It shares the dock's transfer slot with the queue.
    setup: RefCell<SetupRow>,
    /// The open upload sheet (confirmation or error): lives for the sheet's duration.
    upload_alert: RefCell<Option<Retained<NSAlert>>>,
    /// The open stop question ([`crate::uploader`]).
    upload_stop: RefCell<Option<StopSheet>>,
    /// The open password sheet ([`crate::password_sheet`]): its sender is
    /// what the waiting job's thread blocks on — dropping it answers "nobody".
    password: RefCell<Option<PasswordSheet>>,
    /// The application's ssh masters ([`PaneLaunch::masters`]).
    masters: Option<Arc<Masters>>,
    /// Who the application that opened the pane is ([`PaneLaunch::identity`]).
    identity: Rc<Identity>,
    /// What made the pane a program's, from its start ([`crate::launch::Held`]): it closes when
    /// its terminal ends, and who asked for it. Session restore saves both, so a pane born again
    /// after a restart is still that program's.
    asked_for: RefCell<AskedFor>,
    /// What the pane runs, from its start ([`PaneRuns`]): session restore saves it, so a pane born
    /// again after a restart is what it was.
    runs: RefCell<PaneRuns>,
    /// The program a pane on a server was opened for ([`crate::launch::ProgramStart`]), kept for
    /// as long as the pane is: the service asks for it when the pipe connects
    /// ([`Self::program_start`]). Not saved, and empty for a pane of this Mac, whose program is
    /// started by the pane itself.
    program: RefCell<Option<crate::launch::ProgramStart>>,
    /// The remote generation this pane reported to the masters' registry
    /// ([`Masters::session_started`]); `None` locally.
    ssh_session: Cell<Option<u64>>,
    /// The wrapped `ssh` the probe found and whether its server was recorded
    /// ([`TerminalPane::check_remote_up`]).
    wrap_proof: RefCell<WrapProof>,
    /// What was read of the program the pane runs ([`ProgramMemo`]).
    program_memo: Cell<ProgramMemo>,
    /// The open "Show files (N)" popover.
    upload_list: RefCell<Option<UploadPopover>>,
    /// Time of the event that closed the popover (`popoverWillClose:`): so that
    /// pressing the button again does not reopen the popover.
    list_closed_at: Cell<Option<f64>>,
    /// The open server card ([`crate::server_card`]).
    server_card: RefCell<Option<ServerCard>>,
    /// A card the application holds over the pane's top right corner
    /// ([`TerminalPane::set_corner_card`]).
    corner_card: RefCell<Option<Retained<NSView>>>,
    /// The list of what Tab found ([`crate::completion_card`]).
    completion: CompletionSeat,
    /// The ports the pane's programs listen on, as the last scan found them
    /// ([`crate::footer`]): the dock shows their numbers, the ports menu
    /// these records.
    listeners: RefCell<Vec<Listener>>,
    /// What the context row shows of the active environment
    /// (`[shell] python_env`, `node_version`; [`crate::environment`]).
    environment_wants: Cell<Wants>,
    /// The listening processes whose exit is watched — `(pid, start)`, one
    /// thread each ([`crate::footer`]).
    watched: RefCell<HashSet<(u32, u64)>>,
    /// The server's listening ports in a remote session ([`crate::remote_ports`]).
    remote_ports: RefCell<RemotePorts>,
    /// Time of the event that closed the server card — its own slot, so a
    /// press on one control never swallows the other's.
    card_closed_at: Cell<Option<f64>>,
    /// The helper ssh session that verifies remote links and counts a download:
    /// its worker is born at the first question, its session
    /// closes on another generation, when idle and with the pane — while the
    /// load indicator samples it is never idle.
    remote_helper: RefCell<RemoteHelper>,
    /// The pane's seat in its server's load sampling ([`crate::stats`]): the
    /// load is measured once for the server, not per pane. The settings' value
    /// from the birth package, refreshed live ([`TerminalPane::set_stats_settings`]).
    stats: RefCell<StatsSeat>,
    /// The pane's last input: a key, a press, the wheel, a mouse move or
    /// its window becoming key — set at birth, then only by
    /// [`TerminalPane::note_interaction`]. On the sleep-counting clock, so the
    /// focus query's `idle` does not stop with the lid closed.
    last_input: Cell<Moment>,
    /// `[remote]`'s download keys: from the birth package,
    /// refreshed live with the host marks ([`TerminalPane::set_host_marks`]).
    remote_files: RefCell<RemoteFiles>,
    /// The file promises of ⌘-dragged remote links: the delegates
    /// kept alive and the Finder downloads that fulfil them.
    finder: RefCell<FinderDrops>,
    /// The questions this pane asked while its tab was not on screen,
    /// waiting to open when it is ([`crate::sheets`]); emptied with a
    /// `Cancel` answer when the pane closes.
    parked: RefCell<crate::sheets::ParkedQueue>,
    /// The questions this pane has up on its tab's owner right now, so a
    /// pane that moves to another tab can lower them and ask again where it
    /// lands ([`crate::sheets::lift`]).
    opened: RefCell<Vec<crate::sheets::Opened>>,
}

define_class!(
    // SAFETY: NSView is designed for subclassing; TerminalPane implements no `Drop`
    // and offers no constructor besides `initWithFrame:`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriTerminalPane"]
    #[ivars = PaneIvars]
    pub struct TerminalPane;

    unsafe impl NSObjectProtocol for TerminalPane {}

    impl TerminalPane {
        /// The terminal view's frame changed (`NSViewFrameDidChangeNotification`,
        /// the observer is set up in [`TerminalPane::observe_frame`]).
        ///
        /// The source is **not** `windowDidResize:`, because the content changes
        /// without the window size changing too: when a second tab opens the tab
        /// bar enters the title area and the content shortens, when only one tab
        /// is left the bar goes away and the content lengthens — the window's
        /// frame is the same in both. Bound to the window notification the
        /// drawable stayed at the old size, the layer **stretched** it to the new
        /// size and the text blurred vertically (measured). The view's
        /// notification also covers window
        /// resizing, so a single source.
        #[unsafe(method(viewFrameDidChange:))]
        fn view_frame_did_change(&self, _n: &NSNotification) {
            self.refresh_geometry();
            // The line of a wait stands again in the pane's new size, its link within it.
            self.ivars().wait_line.fit(self.bounds());
            // A card in the corner is made for the pane's size, width and height: it is told of
            // the new size on the next turn of the loop, outside of the layout this runs in.
            if self.ivars().corner_card.borrow().is_some()
                || self.host().view_notice_waits_for_its_card(self.id())
            {
                self.host().resized(self.id());
            }
        }
    }

    /// Closing of the "Show files (N)" popover and of the server card, told
    /// apart by the notification's object: AppKit also closes a `transient`
    /// popover (click outside) and its Esc monitor (and the list button's
    /// pressed tone) must go away then too.
    unsafe impl NSPopoverDelegate for TerminalPane {
        #[unsafe(method(popoverWillClose:))]
        fn popover_will_close(&self, n: &NSNotification) {
            if self.is_server_card(n) {
                self.server_card_will_close();
            } else {
                self.upload_list_will_close();
            }
        }

        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, n: &NSNotification) {
            if self.is_server_card(n) {
                self.close_server_card();
            } else {
                self.close_upload_list();
            }
        }
    }

    // The search field's delegate: all methods of all three protocols
    // are optional; the ones used are in the `impl` below.
    unsafe impl NSControlTextEditingDelegate for TerminalPane {}
    unsafe impl NSTextFieldDelegate for TerminalPane {}
    unsafe impl NSSearchFieldDelegate for TerminalPane {}

    // **Pane-level menu selectors**: each is a one-line wrapper
    // around a named method — an owner without a menu can call the
    // same method directly. The responder chain of a targetless action is
    // `BateriView` → pane → window → delegate, and while the search field has
    // focus field editor → field → … → pane; so the item reaches the focused
    // pane and the "while the field has focus the chain does not pass
    // through `BateriView`" reason is moot. Application-wide ones
    // (`settingsDidChange:`, theme) are in `AppDelegate`, tab jobs
    // (`closeTab:`, `selectTab:`) in the window.
    impl TerminalPane {
        /// View ▸ Bigger (Cmd +).
        #[unsafe(method(makeFontBigger:))]
        fn make_font_bigger(&self, _sender: Option<&AnyObject>) {
            self.zoom_in();
        }

        /// View ▸ Smaller (Cmd −).
        #[unsafe(method(makeFontSmaller:))]
        fn make_font_smaller(&self, _sender: Option<&AnyObject>) {
            self.zoom_out();
        }

        /// View ▸ Actual Size (Cmd 0).
        #[unsafe(method(resetFontSize:))]
        fn reset_font_size(&self, _sender: Option<&AnyObject>) {
            self.zoom_reset();
        }

        /// Edit ▸ Find ▸ Find… (⌘F).
        ///
        /// The selectors are **our own names**, not `performFindPanelAction:`:
        /// while the field has focus the first responder is
        /// AppKit's field editor and it would implement that selector itself and swallow it.
        #[unsafe(method(findInScrollback:))]
        fn find_in_scrollback(&self, _sender: Option<&AnyObject>) {
            self.find();
        }

        /// Edit ▸ Find ▸ Find Next (⌘G) and the panel's up arrow.
        #[unsafe(method(findNextMatch:))]
        fn find_next_match(&self, _sender: Option<&AnyObject>) {
            self.find_next();
        }

        /// Edit ▸ Find ▸ Find Previous (⇧⌘G) and the panel's down arrow.
        #[unsafe(method(findPreviousMatch:))]
        fn find_previous_match(&self, _sender: Option<&AnyObject>) {
            self.find_previous();
        }

        /// Edit ▸ Find ▸ Use Selection for Find (⌘E).
        #[unsafe(method(useSelectionForFind:))]
        fn use_selection_for_find_action(&self, _sender: Option<&AnyObject>) {
            self.use_selection_for_find();
        }

        /// Edit ▸ Clear to Start (⌘K).
        #[unsafe(method(clearToStart:))]
        fn clear_to_start_action(&self, _sender: Option<&AnyObject>) {
            self.clear_to_start();
        }

        /// Edit ▸ Clear Scrollback (⌥⌘K).
        #[unsafe(method(clearScrollback:))]
        fn clear_scrollback_action(&self, _sender: Option<&AnyObject>) {
            self.clear_scrollback();
        }

        /// View ▸ Scroll to Top (⌘Home).
        #[unsafe(method(scrollToTop:))]
        fn scroll_to_top_action(&self, _sender: Option<&AnyObject>) {
            self.scroll_to_top();
        }

        /// View ▸ Scroll to Bottom (⌘End).
        #[unsafe(method(scrollToBottom:))]
        fn scroll_to_bottom_action(&self, _sender: Option<&AnyObject>) {
            self.scroll_to_bottom();
        }

        /// View ▸ Page Up (⌘PgUp).
        #[unsafe(method(scrollPageUp:))]
        fn scroll_page_up_action(&self, _sender: Option<&AnyObject>) {
            self.page_up();
        }

        /// View ▸ Page Down (⌘PgDn).
        #[unsafe(method(scrollPageDown:))]
        fn scroll_page_down_action(&self, _sender: Option<&AnyObject>) {
            self.page_down();
        }

        /// The panel's close button — the same path as Esc.
        #[unsafe(method(closeSearch:))]
        fn close_search_action(&self, _sender: Option<&AnyObject>) {
            self.close_search();
        }

        /// The field's action: every text change (`sendsSearchStringImmediately`)
        /// and the ⊗ button.
        #[unsafe(method(searchFieldChanged:))]
        fn search_field_changed(&self, _sender: Option<&AnyObject>) {
            // Typing in the field is input to this pane: the focus
            // query counts the field as the pane's focus, so its `idle` too.
            self.note_interaction();
            self.apply_search();
        }

        /// The `Aa` or `.*` switch changed.
        #[unsafe(method(searchOptionsChanged:))]
        fn search_options_changed(&self, _sender: Option<&AnyObject>) {
            self.apply_search();
        }

        /// The text of a field this pane is the delegate of changed: a page's filter (the
        /// search field has its action, `searchFieldChanged:`).
        #[unsafe(method_id(accessibilityChildren))]
        fn accessibility_children(&self) -> Option<Retained<NSArray>> {
            // What the screen reader is given of the pane: a page of the kit's elements and fields
            // in place of the terminal's view while one is up.
            // SAFETY: NSView's own answer, which takes nothing.
            let below: Option<Retained<NSArray>> =
                unsafe { msg_send![super(self), accessibilityChildren] };
            match self.page_accessibility(below.clone()) {
                Some(page) => Some(page),
                None => below,
            }
        }

        /// While a page of the kit is up the pane is an element of its own: the group a screen
        /// reader enters to read the page, which the page's elements name as their parent. Left
        /// out of the tree, as a view is, its elements' parent would be something the window does
        /// not list, and VoiceOver, inside a dialog or a table of the page, could not move from
        /// the first thing in it. A pane with no page is what AppKit makes of a view.
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            if self.ivars().page_up.borrow().is_some() {
                true
            } else {
                // SAFETY: NSView's own answer, which takes nothing.
                unsafe { msg_send![super(self), isAccessibilityElement] }
            }
        }

        /// A group while a page is up (see `isAccessibilityElement`).
        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Option<Retained<NSString>> {
            if self.ivars().page_up.borrow().is_some() {
                // SAFETY: AppKit's own constant.
                Some(objc2::Message::retain(unsafe {
                    objc2_app_kit::NSAccessibilityGroupRole
                }))
            } else {
                // SAFETY: NSView's own answer, which takes nothing.
                unsafe { msg_send![super(self), accessibilityRole] }
            }
        }

        /// What the group of a page is called: the program, and the view's title where it has
        /// one, as the pane's header says them.
        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Option<Retained<NSString>> {
            match self.page_accessibility_name() {
                Some(name) => Some(NSString::from_str(&name)),
                // SAFETY: NSView's own answer, which takes nothing.
                None => unsafe { msg_send![super(self), accessibilityLabel] },
            }
        }

        /// What stands at `point` (on the screen) while a page is up: the innermost of the page's
        /// elements there, which is what a screen reader's pointer and its check of what it moved
        /// to find. AppKit's own search sees views only, and found none of the page's.
        #[unsafe(method_id(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: NSPoint) -> Option<Retained<AnyObject>> {
            match self.page_element_at(point) {
                Some(element) => Some(element),
                // SAFETY: NSView's own answer, with the same point.
                None => unsafe { msg_send![super(self), accessibilityHitTest: point] },
            }
        }

        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            if let Some(object) = notification.object() {
                self.page_field_changed(&object);
            }
        }

        /// The field's command hook: ⏎ the previous (older), ⇧⏎
        /// the next (newer) match; Esc closes the panel — instead of
        /// `NSSearchField`'s "clear the text" default. The remaining commands
        /// go to the field itself (`false`).
        ///
        /// Shift cannot be read from the selector — both keys are
        /// `insertNewline:` — so it is read from the event itself.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn control_do_command(
            &self,
            control: &AnyObject,
            text_view: &AnyObject,
            command: Sel,
        ) -> bool {
            self.note_interaction();
            // A page's fields have this pane for their delegate too: their keys are not the
            // search bar's.
            let page_field = self
                .page_field_of(control)
                .map(|(id, kind)| self.page_field_command(id, kind, text_view, command));
            // No `return`: `define_class!` converts the `bool` at the end of the body.
            if let Some(handled) = page_field {
                handled
            } else if command == sel!(insertNewline:) {
                let shift = NSApplication::sharedApplication(self.mtm())
                    .currentEvent()
                    .is_some_and(|event| event.modifierFlags().contains(NSEventModifierFlags::Shift));
                self.search_step(if shift {
                    SearchDirection::Newer
                } else {
                    SearchDirection::Older
                });
                true
            } else if command == sel!(cancelOperation:) {
                self.close_search();
                true
            } else {
                false
            }
        }

        /// Enabled state of the Find items, clearing, scrolling and upload
        /// cancel; **an unknown item is `true`** — point size is always enabled.
        /// Clearing and scrolling are greyed out on the alternate screen: the
        /// primary scrollback is unreachable there, a grey item is
        /// an honest "not here"; they are grey without a session too.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            let action = item.action();
            // No `return`: `define_class!` converts the `bool` at the end of the body.
            if self.view_owns_item(item) {
                false
            } else if action.is_some_and(is_scrollback_action) {
                self.session()
                    .is_some_and(|session| !session.on_alternate_screen())
            } else if action == Some(sel!(findNextMatch:)) || action == Some(sel!(findPreviousMatch:)) {
                self.has_query()
            } else if action == Some(sel!(useSelectionForFind:)) {
                self.session()
                    .is_some_and(|session| session.has_selection())
            } else if action == Some(sel!(cancelUpload:)) {
                // ⌘. only while this pane has a queue; the grey
                // item's shortcut falls to `keyDown:` and is swallowed there.
                self.ivars().uploads.borrow().active()
            } else if action == Some(sel!(forgetPassword:)) {
                // A remote tab with a saved password.
                self.can_forget_password()
            } else if action == Some(sel!(inspectPage:)) {
                // View ▸ Inspect Page: grey where the pane shows no page of the kit.
                bt_shell_common::native_view::inspect(self.inspect_asked(false))
                    != bt_shell_common::native_view::Inspect::Grey
            } else if action == Some(sel!(pageCommand:)) {
                // View ▸ Page Commands ▸: the command of the item's tag can be done now.
                usize::try_from(item.tag())
                    .ok()
                    .and_then(|index| self.page_commands().into_iter().nth(index))
                    .is_some_and(|command| command.enabled)
            } else if action == Some(sel!(copyLastCommand:)) || action == Some(sel!(copyLastOutput:))
            {
                // Something has run in this pane.
                self.session().is_some_and(|session| session.has_commands())
            } else if action == Some(sel!(copyFolderPath:)) {
                self.folder_text().is_some()
            } else if action == Some(sel!(showFolderInFinder:)) {
                // A folder of this Mac: a remote tab's is the server's.
                self.local_folder().is_some_and(|folder| folder.is_dir())
            } else if cfg!(debug_assertions)
                && (action == Some(sel!(showUiSamplePage:))
                    || action == Some(sel!(showContainerDemo:)))
            {
                // The gauge page is the terminal's cover, like a program's view:
                // not while one of those is up.
                !self.shows_view()
            } else {
                true
            }
        }

        /// Shell ▸ Cancel Upload (⌘.) and the popover's `Cancel all ⌘.`: this
        /// pane's **whole** upload queue;
        /// if the flowing item has gone past 30 seconds it asks first.
        /// Not Esc, because the keyboard goes to the remote shell at
        /// that moment. The menu shortcut is caught before `keyDown:`, so it
        /// also works on the alternate screen (vim) — its only gate is the queue
        /// (`validateMenuItem:`).
        #[unsafe(method(cancelUpload:))]
        fn cancel_upload(&self, _sender: Option<&AnyObject>) {
            self.cancel_uploads();
        }

        /// View ▸ Page Commands ▸ (and the palette, which lists it): the command of the page up
        /// whose place in the list is the item's tag.
        #[unsafe(method(pageCommand:))]
        fn page_command(&self, sender: Option<&AnyObject>) {
            if let Some(item) = sender.and_then(|sender| sender.downcast_ref::<NSMenuItem>())
                && let Ok(index) = usize::try_from(item.tag())
            {
                self.do_page_command(index);
            }
        }

        /// Shell ▸ Forget Password for “{host}”: this pane's remote
        /// account's saved password (`validateMenuItem:` greys it without one).
        #[unsafe(method(forgetPassword:))]
        fn forget_password_sent(&self, _sender: Option<&AnyObject>) {
            self.forget_password();
        }

        /// Edit ▸ Copy Last Command: the line of the newest command this pane ran, on the
        /// pasteboard.
        #[unsafe(method(copyLastCommand:))]
        fn copy_last_command_sent(&self, _sender: Option<&AnyObject>) {
            match self.session().and_then(|session| session.last_remembered()) {
                Some((_, text)) => {
                    clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
                }
                None => crate::sheets::beep(),
            }
        }

        /// Edit ▸ Copy Last Output: the newest command's output, on the pasteboard — nothing
        /// (a beep) once its rows have left the history or when it printed nothing (a program
        /// that holds the screen has its own screen, not rows to read).
        #[unsafe(method(copyLastOutput:))]
        fn copy_last_output_sent(&self, _sender: Option<&AnyObject>) {
            let output = self.session().and_then(|session| {
                let (id, _) = session.last_remembered()?;
                session.command_output(id)
            });
            match output {
                Some(text) if !text.is_empty() => {
                    clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
                }
                _ => crate::sheets::beep(),
            }
        }

        /// Shell ▸ Copy Folder Path: this pane's folder on the pasteboard — the path, or
        /// `host:path` in a remote session ([`TerminalPane::folder_text`]).
        #[unsafe(method(copyFolderPath:))]
        fn copy_folder_path_sent(&self, _sender: Option<&AnyObject>) {
            if let Some(text) = self.folder_text() {
                clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
            }
        }

        /// Debug ▸ Show UI Sample Page: the kit's gauge page over this pane's
        /// terminal, or off again (debug builds, `crate::sample_page`).
        #[cfg(debug_assertions)]
        #[unsafe(method(showUiSamplePage:))]
        fn show_ui_sample_page_sent(&self, _sender: Option<&AnyObject>) {
            self.toggle_sample_page();
        }

        /// Debug ▸ Show Container List Demo: the engine's page over this pane's terminal,
        /// or off again (debug builds, `crate::native_page`).
        #[cfg(debug_assertions)]
        #[unsafe(method(showContainerDemo:))]
        fn show_container_demo_sent(&self, _sender: Option<&AnyObject>) {
            self.toggle_container_demo();
        }

        /// View ▸ Inspect Page: the page inspector of this pane's page beside it, or closed again
        /// where it is open (`crate::inspector`).
        #[unsafe(method(inspectPage:))]
        fn inspect_page_sent(&self, _sender: Option<&AnyObject>) {
            use bt_shell_common::native_view::{Inspect, inspect};
            // A menu's key is caught before the pane's own key: the current event says it was
            // the key, and the browser's tools were what the key meant where there is a browser.
            let by_key = NSApplication::sharedApplication(self.mtm())
                .currentEvent()
                .is_some_and(|event| crate::native_browser::is_tools_key(&event));
            match inspect(self.inspect_asked(by_key)) {
                Inspect::Grey => {}
                Inspect::Tools => {
                    if let Some(browsers) = self.page_browsers() {
                        browsers.open_tools(self);
                    }
                }
                Inspect::Open | Inspect::Close => self.host().open_inspector(self),
                Inspect::End => self.end_tool(),
            }
        }

        /// The header's button over a page of the kit's own: the page comes down and the
        /// terminal is the pane's again — and over the inspector's, which is all the pane has,
        /// the pane closes.
        #[unsafe(method(closeUiPage:))]
        fn close_ui_page_sent(&self, _sender: Option<&AnyObject>) {
            if self.inspector_up() {
                self.end_tool();
            } else {
                self.take_page_down();
            }
        }

        /// Shell ▸ Show Folder in Finder (grey in a remote session).
        #[unsafe(method(showFolderInFinder:))]
        fn show_folder_in_finder_sent(&self, _sender: Option<&AnyObject>) {
            if let Some(folder) = self.local_folder() {
                crate::hyperlink::show_folder(&folder);
            }
        }

        /// A listening port's item (the dock's ports menu, Shell ▸ Open
        /// Port ▸): opens `http://localhost:{tag}` ([`crate::footer`]).
        #[unsafe(method(openPort:))]
        fn open_port_action(&self, sender: Option<&AnyObject>) {
            self.open_port_sent(sender);
        }

        /// The item's ⌥ alternate: copies the address.
        #[unsafe(method(copyPortURL:))]
        fn copy_port_url_action(&self, sender: Option<&AnyObject>) {
            self.copy_port_url_sent(sender);
        }

        /// A server's port (the ports menu's "On {host}" half): opens it,
        /// forwarding it first when it does not open from this Mac
        /// ([`crate::remote_ports`]).
        #[unsafe(method(openRemotePort:))]
        fn open_remote_port_action(&self, sender: Option<&AnyObject>) {
            self.open_remote_port_sent(sender);
        }

        /// Its ⌥ alternate: copies the address that opens it.
        #[unsafe(method(copyRemotePortURL:))]
        fn copy_remote_port_url_action(&self, sender: Option<&AnyObject>) {
            self.copy_remote_port_url_sent(sender);
        }

        /// The link of the wait for a terminal ([`crate::wait_line::WaitLine`]).
        #[unsafe(method(openOrdinaryShell:))]
        fn open_ordinary_shell_sent(&self, _sender: Option<&AnyObject>) {
            self.open_ordinary_shell();
        }

        /// "Jump to latest"'s button ([`JumpLatest`]).
        #[unsafe(method(jumpToLatest:))]
        fn jump_to_latest_sent(&self, _sender: Option<&AnyObject>) {
            self.jump_to_latest();
        }

        /// The header's "Quit ⌃C" over a program's view: ⌃C, as the key.
        #[unsafe(method(quitProgram:))]
        fn quit_program_sent(&self, _sender: Option<&AnyObject>) {
            self.interrupt_program();
        }

        /// The popover row's button (`Cancel`/`Remove`): `tag` is the item's
        /// id, not its position — positions shift with finished and removed items.
        #[unsafe(method(uploadRowAction:))]
        fn upload_row_action_sent(&self, sender: Option<&AnyObject>) {
            let Some(button) = sender.and_then(|sender| sender.downcast_ref::<NSButton>()) else {
                return;
            };
            if let Ok(id) = u64::try_from(button.tag()) {
                self.upload_row_action(id);
            }
        }
    }
);

impl TerminalPane {
    /// Builds the view, the surface and the renderer; the session and link are
    /// **not there yet** ([`TerminalPane::start`]). The frame observer is not
    /// there yet either: the window sets it up after making the pane the
    /// `contentView` ([`TerminalPane::observe_frame`]).
    ///
    /// The renderer is born here and its error returns to the caller: if the
    /// GPU device or the pipelines cannot be built the pane has nothing to
    /// draw. The font is given to the renderer here as a **request**, with
    /// the inherited point-size delta ([`TerminalPane::request_font`]): the
    /// first atlas opens in `start`'s geometry with the enlarged point size.
    pub(crate) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        launch: PaneLaunch,
    ) -> Result<Retained<Self>, GpuError> {
        let PaneLaunch {
            id,
            run,
            host,
            lookup,
            stats,
            settings,
            theme,
            mut launch,
            integration,
            reduce_motion,
            smooth_scroll,
            scrollbar,
            zoom,
            masters,
            identity,
        } = launch;
        // The saved identity of a restored pane, a new one otherwise.
        let uuid = launch.uuid.take().unwrap_or_else(new_pane_uuid);
        let renderer = Rc::new(Renderer::system_default()?);
        // The layer is ours: wgpu configures its device,
        // format and drawable size, the scale stays with its owner.
        let layer = CAMetalLayer::new();
        // SAFETY: `layer` is a live `CAMetalLayer`; wgpu retains it.
        let surface = Rc::new(unsafe {
            Surface::from_layer(&renderer, NonNull::from(&*layer).cast::<c_void>())
        }?);
        let view = BateriView::new(mtm, frame);
        // Order matters: layer first, then wantsLayer — the reverse makes
        // AppKit build its own layer and the CAMetalLayer is dropped.
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);
        // The ground a page's picture is pinned over while a resize's frame has not come
        // ([`pin_picture`]).
        paint_layer(&layer, &theme);
        let font = settings.font.clone();
        let content_edge = settings.content_edge;
        let scroll_bounce = bounces(&settings);
        let remote_files = settings.remote_files.clone();
        let stats_seat = StatsSeat::new(settings.remote_stats);
        let ports_on = run.is_none() && settings.shell_ports;
        // A timed run has nobody to choose from a list.
        let completion_list = run.is_none() && settings.shell_completion_list;
        // A timed run reads no file for the row, like it scans no port.
        let environment_wants = Wants {
            python: run.is_none() && settings.shell_python_env,
            node: run.is_none() && settings.shell_node_version,
        };
        let dim = DimOverlay::new(mtm);
        dim.paint(&theme);
        let link_veil = DimOverlay::new(mtm);
        link_veil.paint_with(&theme, LINK_VEIL_ALPHA);
        // A pane opened for a program waits for it under a cover, from its first moment.
        let program_wait = launch
            .program
            .is_some()
            .then(|| ProgramWait::new(mtm, &theme, reduce_motion));
        // And says in its header what is on its way, in the words its view will stand under.
        let tool = launch.tool;
        let wait_words = launch.program.as_ref().map(|program| {
            let opens = &program.opens;
            let strip = view_strip::strip(
                Some(&opens.what),
                opens.place.as_deref(),
                Some(&opens.program),
            );
            pencere_view::Words::new(strip, &[], pencere_view::Exit::Quit)
        });
        let card_frame = FrameBox::new(mtm, &theme);
        let link_label = LinkLabel::new(mtm);
        link_label.0.paint(&theme);
        // The line of the wait is set in the terminal's own font (its family and its size, as the
        // zoom made it).
        let wait_line = crate::wait_line::WaitLine::new(
            mtm,
            reduce_motion,
            crate::wait_line::line_font(&zoom.apply(&font)),
        );
        let block_tip = BlockTipParts::new(mtm);
        block_tip.paint(&theme);
        let tip = block_tip.tip.clone();
        let jump = JumpLatest::new(mtm);
        jump.paint(&theme);
        let jump_surface = jump.surface.clone();
        let look_base = terminal_look(&settings);
        let this = Self::alloc(mtm).set_ivars(PaneIvars {
            id,
            run,
            host,
            lookup,
            birth: RefCell::new(Some(Birth {
                stats,
                settings,
                theme,
                launch,
                integration,
            })),
            font: RefCell::new(font),
            reduce_motion: Cell::new(reduce_motion),
            smooth_scroll: Cell::new(smooth_scroll),
            scroll_bounce: Cell::new(scroll_bounce),
            scrollbar: Cell::new(scrollbar),
            content_edge: Cell::new(content_edge),
            corners: Cell::new((0.0, 0.0)),
            renderer,
            layer,
            surface,
            view: view.clone(),
            dim: dim.clone(),
            link_veil: link_veil.clone(),
            program_wait: RefCell::new(program_wait.clone()),
            wait_words: RefCell::new(wait_words),
            page_wait: Cell::new(false),
            view_end_said: Cell::new(false),
            connection: Cell::new(PaneLink::Live),
            card_frame: card_frame.clone(),
            headed: Cell::new(false),
            link_label: link_label.clone(),
            wait_line: wait_line.clone(),
            wait_ops: RefCell::new(None),
            born_with: RefCell::new((None, None)),
            link: OnceCell::new(),
            shot: RefCell::new(None),
            session: OnceCell::new(),
            shell_parent: OnceCell::new(),
            wake: Arc::new(ShellWake {
                id,
                lookup,
                timed: run.is_some(),
                waker: Mutex::new(None),
                pending_copy: Arc::default(),
                title_pending: Arc::default(),
                search_pending: Arc::default(),
                memory_pending: Arc::default(),
                remote_probe: Arc::default(),
                login_probe: Arc::default(),
                program_probe: Arc::default(),
                wait_probe: {
                    let probe = Arc::<RemoteProbe>::default();
                    if program_wait.is_some() {
                        probe.rearm();
                    }
                    probe
                },
                identity_probe: Arc::default(),
                port_probe: Arc::new(PortProbe::new(ports_on)),
                environment_pending: Arc::default(),
                link_pending: Arc::default(),
                views_pending: Arc::default(),
                pointer_pending: Arc::default(),
                blocks_pending: Arc::default(),
                unseen_pending: Arc::default(),
                up_pending: Arc::default(),
                typed_pending: Arc::default(),
                activity_pending: Arc::default(),
                notes_pending: Arc::default(),
            }),
            zoom: Cell::new(zoom),
            // No dock at launch: `start` decides and computes the geometry
            // after that.
            dock_rows: Cell::new(0),
            dock_rows_at_birth: Cell::new(0),
            uuid,
            closed: Cell::new(false),
            leaving: Cell::new(false),
            search: OnceCell::new(),
            upload_card: OnceCell::new(),
            search_status: Cell::new(SearchStatus::Empty),
            driving: Cell::new(false),
            bar_pointer: Cell::new((false, false)),
            seen: Cell::new(true),
            agent: AgentSession::default(),
            keyboard_order: Cell::new(0),
            pencere: RefCell::new(None),
            stage: RefCell::new(None),
            page_words: RefCell::new(None),
            page_up: RefCell::new(None),
            page_failure: Cell::new(false),
            tool,
            inspector: RefCell::new(None),
            spotlight: RefCell::new(None),
            inspector_clock: Cell::new(0),
            page_text_size: Cell::new(0),
            look_base: Cell::new(look_base),
            look: LookSlot::new(look_base),
            opens_files: Arc::default(),
            unseen_wake: Cell::new((0, None)),
            sounds_wake: Cell::new((0, None)),
            view_waits: RefCell::new(Waits::default()),
            view_owed: RefCell::new(None),
            restart_here: Cell::new(false),
            front_gave_up: Cell::new(false),
            view_hold: RefCell::new(None),
            view_program: RefCell::new(None),
            view_asking: pencere_view::ask::Asking::default(),
            view_size: Cell::new((0, 0)),
            exit_status: Cell::new(None),
            marks_wanted: Cell::new(false),
            block_paced: Cell::new(None),
            block_tip,
            tip_for: Cell::new(None),
            time_format: OnceCell::new(),
            jump,
            jumping: Cell::new(None),
            uploads: RefCell::new(Transfers::default()),
            setup: RefCell::new(SetupRow::default()),
            upload_alert: RefCell::new(None),
            upload_stop: RefCell::new(None),
            password: RefCell::new(None),
            masters,
            identity,
            asked_for: RefCell::new(AskedFor::default()),
            runs: RefCell::new(PaneRuns::default()),
            program: RefCell::new(None),
            ssh_session: Cell::new(None),
            wrap_proof: RefCell::new(WrapProof::default()),
            program_memo: Cell::new(ProgramMemo::default()),
            upload_list: RefCell::new(None),
            list_closed_at: Cell::new(None),
            server_card: RefCell::new(None),
            corner_card: RefCell::new(None),
            completion: CompletionSeat::new(completion_list),
            card_closed_at: Cell::new(None),
            listeners: RefCell::new(Vec::new()),
            environment_wants: Cell::new(environment_wants),
            watched: RefCell::new(HashSet::new()),
            remote_ports: RefCell::new(RemotePorts::default()),
            remote_helper: RefCell::new(RemoteHelper::default()),
            stats: RefCell::new(stats_seat),
            last_input: Cell::new(Moment::now()),
            remote_files: RefCell::new(remote_files),
            finder: RefCell::new(FinderDrops::default()),
            parked: RefCell::new(crate::sheets::ParkedQueue::new()),
            opened: RefCell::new(Vec::new()),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer and the
        // ivars are set.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // The pane is a plain **container**, `BateriView` is its child: the
        // search panel will float above the terminal and must be a
        // sibling of the Metal layer, not its child — the subviews of a
        // layer-hosting view are outside AppKit's contract. The pane is
        // layer-backed, otherwise the sibling panel could end up **below** the
        // Metal layer. It draws nothing itself and receives no events:
        // `BateriView` fills it completely, hit testing falls to the topmost child.
        this.setWantsLayer(true);
        // The child is fitted to the pane and follows its size by
        // autoresizing. The source of the geometry is still `BateriView`
        // (`sync_geometry`), and so is the notification's frame.
        view.setFrame(this.bounds());
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        this.addSubview(&view);
        // The link label under the veil (an unfocused pane gets no hover anyway).
        this.addSubview(&link_label.0);
        for view in wait_line.views() {
            this.addSubview(view);
        }
        wait_line.aim(&this);
        // The block tip beside it, under the veil too.
        this.addSubview(&tip);
        // "Jump to latest" too; its button's target is this pane.
        this.addSubview(&jump_surface);
        this.ivars().jump.aim(&this);
        // The veil is on top: the search panel goes right above `view`
        // (`SearchBar::new`), so it too stays under the veil and the dimmed
        // pane's panel is dimmed too.
        // The cover of a pane that waits for its program: over the terminal and its small
        // surfaces, under the veils, which dim it as they dim a view.
        if let Some(wait) = &program_wait {
            wait.setFrame(this.bounds());
            this.addSubview(wait);
        }
        // The connection's veil lies under the dim one and over the grid only:
        // [`TerminalPane::place_link_veil`] keeps the dock out of it.
        link_veil.setFrame(this.bounds());
        this.addSubview(&link_veil);
        dim.setFrame(this.bounds());
        dim.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        this.addSubview(&dim);
        // The card's frame lies over the veil: a quiet pane keeps its frame
        // at full clarity, the veil dims only the grid.
        card_frame.setFrame(this.bounds());
        card_frame.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        this.addSubview(&card_frame);
        let font = this.ivars().font.borrow().clone();
        this.request_font(&font);
        Ok(this)
    }

    /// Subscribes to the terminal view's frame notification
    /// (`viewFrameDidChange:`). The content's size changes independently of the
    /// window too (the title row, a split); so the geometry comes from the view's own
    /// notification. `postsFrameChangedNotifications` is on by default.
    ///
    /// The **last** step of the window's constructor: a notification arriving
    /// before the pane becomes `contentView` would try to build the geometry
    /// without a window. The observer is removed when the pane closes
    /// ([`TerminalPane::begin_close`]), without waiting for the window's closing.
    pub fn observe_frame(&self) {
        // SAFETY: the selector is defined on this class and takes a single
        // `&NSNotification`; the name is a constant AppKit exposes, the object
        // is this pane's view.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(viewFrameDidChange:),
                Some(NSViewFrameDidChangeNotification),
                Some(&self.ivars().view),
            );
        }
    }

    /// Whether the pane's window can be seen — not covered, not miniaturized.
    fn window_seen(&self) -> bool {
        self.window().is_some_and(|window| {
            window
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible)
        })
    }

    /// The pane's window became key and the pane is on screen in it: the
    /// caret fills, the pointer's footer hover comes back, and coming back
    /// counts as an interaction (the remote load indicator samples at once).
    pub fn window_became_key(&self) {
        self.apply_focus(true);
        self.rehover_footer();
        self.note_interaction();
    }

    /// The pane's window resigned key: focus off, and what follows the
    /// pointer or ⌘ goes — ⌘'s release, or the pointer's leaving, may reach
    /// another application: the ⌘-hovered link, the footer's hover and the
    /// scroll bar's wide strip (tracked in the key window only).
    pub fn window_resigned_key(&self) {
        self.apply_focus(false);
        self.unhover_footer();
        self.view().clear_link();
        self.view().release_scrollbar_hover();
    }

    /// Whether the pane can be seen (`visible`): a covered pane draws no
    /// frame and drives no sampling or block index, and one coming back is
    /// drawn again — the compositor may have emptied its layer.
    pub fn set_visibility(&self, visible: bool) {
        // A program's view over the terminal keeps its frames stopped whatever
        // the pane's visibility says; they come back with the view's end.
        if let Some(link) = self.link() {
            link.set_visible(visible && !self.shows_web_view());
        }
        self.set_visible(visible);
        // A page up that waits for a wake is woken from the pane's own clock now that its frames
        // stop.
        self.wake_unseen_page();
    }

    /// Gives the keyboard to the pane: its terminal view becomes its window's
    /// first responder, and the pane's host hears [`PaneHost::focused`].
    /// `false` when the pane is in no window or the window refused.
    pub fn focus(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        // The keyboard belongs to a program's view while it covers the terminal.
        match self.view_host() {
            Some(host) => {
                let taken = window.makeFirstResponder(Some(host.web()));
                host.focus_page();
                taken
            }
            None => window.makeFirstResponder(Some(self.view())),
        }
    }

    /// The host hid or showed the pane, or a view above it: the pane reads
    /// where it stands again. Hidden, it leaves the screen
    /// ([`Self::leave_screen`]); shown, it draws if its window is seen, takes
    /// the focus if its window is key, and a question it parked opens.
    pub fn refresh_visibility(&self) {
        if self.isHiddenOrHasHiddenAncestor() {
            self.set_visibility(false);
            self.leave_screen();
            return;
        }
        self.set_visibility(self.window_seen());
        let key = self.is_active();
        self.apply_focus(key);
        if key {
            self.rehover_footer();
        }
        crate::sheets::open_parked(self);
    }

    pub fn id(&self) -> u64 {
        self.ivars().id
    }

    /// The session's persistent identity (`TERM_SESSION_ID`, `bateri://tab/<id>`).
    /// Separate from the in-process [`TerminalPane::id`]: that one is
    /// the key of main-queue returns, this is the name given outward.
    pub fn uuid(&self) -> &PaneUuid {
        &self.ivars().uuid
    }

    /// The shell's exit code, once it has exited normally; `None` before, and
    /// for a shell killed by a signal — read when [`PaneHost::shell_exited`]
    /// comes.
    pub fn exit_status(&self) -> Option<i32> {
        self.ivars().exit_status.get()
    }

    /// Whether closing has begun ([`PaneIvars::closed`]).
    pub fn is_closed(&self) -> bool {
        self.ivars().closed.get()
    }

    /// Whether this pane's **tab** is on screen in its window: the tab's
    /// container (the pane's superview) is not hidden, nor anything above
    /// it. A window carries several tabs and only the selected one's
    /// container is shown; the others stay in the hierarchy, hidden.
    ///
    /// The container, not the pane itself: a pane hidden behind the zoom
    /// (⌥⌘.) is still in the tab on screen — its focus bit must be right
    /// the moment the zoom drops, and nothing else would send it again.
    pub(crate) fn tab_shown(&self) -> bool {
        // SAFETY: reading the superview; we are on the main thread (`MainThreadOnly`).
        unsafe { self.superview() }
            .is_some_and(|container| !container.isHiddenOrHasHiddenAncestor())
    }

    /// Whether this pane is the user's: its window is key **and** its tab
    /// is the one on screen ([`Self::tab_shown`]). The single answer to
    /// "is this pane focused" — a pane of a background tab sits in the key
    /// window too, so reading `isKeyWindow` alone would call it focused.
    pub(crate) fn is_active(&self) -> bool {
        self.window().is_some_and(|window| window.isKeyWindow()) && self.tab_shown()
    }

    /// This pane's temporary point-size delta — a new tab inherits it.
    pub(crate) fn zoom(&self) -> Zoom {
        self.ivars().zoom.get()
    }

    /// What session restore saves of this pane. `None` for a pane without a session or whose
    /// closing has begun: there is nothing live to save.
    pub(crate) fn saved(&self) -> Option<SavedPane> {
        if self.is_closed() {
            return None;
        }
        let session = self.session()?;
        let (dir, remote_line) = saved_while_waiting(
            session.working_directory(),
            session.remote_line(),
            !session.child_settled(),
            &self.ivars().born_with.borrow(),
        );
        Some(SavedPane {
            uuid: self.ivars().uuid.clone(),
            dir,
            zoom_steps: self.zoom().steps(),
            remote_line,
            kept: self.saved_kept(),
            history: false,
            runs: self.ivars().runs.borrow().clone(),
        })
    }

    /// The terminal a server keeps that this pane shows, as session restore saves it: the
    /// account that holds it, its name there and the `ssh` arguments that reach the server
    /// (the program's name left out). `None` for a pane that shows its own shell, and for
    /// a terminal whose server has not been named by arguments.
    pub(crate) fn saved_kept(&self) -> Option<SavedKept> {
        let shown = self.host().kept_terminal(self.uuid())?;
        let args = shown.argv.get(1..)?.to_vec();
        let asked_for = self.ivars().asked_for.borrow().clone();
        (!args.is_empty()).then_some(SavedKept {
            account: shown.account,
            terminal: shown.terminal,
            args,
            close_at_end: asked_for.close_at_end,
            opener: asked_for.opener,
        })
    }

    /// The program a ⌘-click on a path in this pane opens in: on this Mac, or on the server whose
    /// terminal the pane shows (`remote`). `None` is no program, and the path is no link there.
    pub(crate) fn open_choice(&self, remote: bool) -> Option<bt_shell_common::open_with::Choice> {
        if remote {
            let shown = self.host().kept_terminal(self.uuid())?;
            self.host().open_choice(Some(&shown.account))
        } else {
            self.host().open_choice(None)
        }
    }

    /// Opens the program a click chose, in a floating pane of this pane's tab.
    pub(crate) fn open_program(&self, open: crate::launch::OpenProgram) {
        self.host().open_program(self, open);
    }

    /// Opens a web address ⌘-clicked in this pane where the person asked for them to open
    /// (`[apps] open_links_with`). `false` when the pane's owner does not decide: the caller
    /// hands the address to the system.
    pub(crate) fn open_web_address(&self, url: &str) -> bool {
        self.host().open_web_address(self, url)
    }

    /// Opens what the person asked a page of this pane for, as a ⌘-click on it in the terminal
    /// does: an address where `[apps] open_links_with` says (`outside`: in the browser of this Mac,
    /// whatever the setting is), a file or a folder in the program of `[apps] open_with`, on the
    /// machine the page's program runs on.
    fn open_for_page(&self, target: Take, outside: bool) {
        match target {
            Take::Url(url) => self.open_address(&url, outside),
            Take::File { path, line, .. } => {
                self.view().open_path(path, OpenThing::File, line);
            }
            Take::Folder(path) => self.view().open_path(path, OpenThing::Folder, None),
        }
    }

    /// Opens an address a view asked for: in the browser of this Mac (`outside`), or where the
    /// person has the addresses they click open.
    pub(crate) fn open_address(&self, url: &str, outside: bool) {
        if outside {
            crate::hyperlink::open_url(url);
        } else {
            self.view().open_web_address(url);
        }
    }

    /// Whether a page of this pane can have a file opened (`pencere.has("open.file")`): the person
    /// chose a program for files, and the machine the page's program is on has it. Said to the page
    /// that is up through the slot its program reads ([`Opening::opens_files`]).
    pub(crate) fn refresh_opens_files(&self) {
        let choice = match self.machine() {
            PaneMachine::Here => self.open_choice(false).filter(|choice| choice.is_here()),
            PaneMachine::Server(_) => self.open_choice(true),
            PaneMachine::Elsewhere => None,
        };
        self.ivars()
            .opens_files
            .store(choice.is_some(), Ordering::Relaxed);
    }

    /// The program this pane was opened for, if it was: what the terminal a server keeps for it
    /// is asked to run, and where.
    pub(crate) fn program_start(&self) -> Option<crate::launch::ProgramStart> {
        self.ivars().program.borrow().clone()
    }

    /// Whether nothing follows the program the pane was asked for on a server
    /// ([`Held::program_only`]).
    pub(crate) fn program_only(&self) -> bool {
        self.ivars().asked_for.borrow().program_only
    }

    /// Whether nothing is to be said of how the pane's terminal is started again
    /// ([`Held::keep_unsaid`]).
    pub(crate) fn keep_unsaid(&self) -> bool {
        self.ivars().asked_for.borrow().keep_unsaid
    }

    /// Who asked for this pane, when a program on a server did ("Claude (t4)"), while the pane
    /// shows the terminal it was asked for: what its tab's card says.
    pub(crate) fn opener(&self) -> Option<String> {
        self.host().kept_terminal(self.uuid())?;
        self.ivars().asked_for.borrow().opener.clone()
    }

    /// Whether this pane shows a terminal a server keeps (rather than its own shell).
    pub(crate) fn shows_kept_terminal(&self) -> bool {
        self.host().kept_terminal(self.uuid()).is_some()
    }

    /// What tells whether a process is in this pane
    /// ([`bt_shell_common::kablo::service::locate`]): whether the pane's wait for its program is
    /// over, then the device of the terminal it is on. **In that order**: the program's pid is set
    /// before the wait is said to be over ([`bt_core::ChildPid::set`]), so a wait read as over has
    /// a pid to read; read the other way round, a pid set between the two reads shows a pane on no
    /// terminal whose wait is over — nobody's, and a pipe in it would be told it is in no pane.
    /// A pane whose session has not started has said nothing yet.
    pub(crate) fn terminal_for_lookup(&self) -> bt_shell_common::kablo::service::PaneTerminal {
        let Some(session) = self.session() else {
            return bt_shell_common::kablo::service::PaneTerminal {
                device: None,
                settled: false,
            };
        };
        let settled = session.child_settled();
        bt_shell_common::kablo::service::PaneTerminal {
            device: jobs::session_device(session),
            settled,
        }
    }

    /// Whether the pane's shell runs in a terminal of this Mac that kablo keeps
    /// ([`Session::streamed`]) — one that is on its way as well — and not in a child of this
    /// process: not a pane that was refused its terminal and has an ordinary shell behind its
    /// stream ([`Session::is_kept`]).
    pub(crate) fn keeps_local_terminal(&self) -> bool {
        self.session().is_some_and(|session| session.is_kept())
    }

    /// The remote session bateri does things on a server for, if the pane has
    /// one: [`Session::remote_target`] (the running command's generation, the
    /// server, the folder it reported) **when the pane shows a terminal that
    /// server keeps** ([`Shown::serves`]). `None` for a local pane and for a plain
    /// `ssh` — an `ssh` the integration is off for, a `production` host, a
    /// server kablo cannot be kept on, a call that runs a command — which gets
    /// nothing of bateri's on the server: no file drop or download,
    /// no load indicator, no ports, no ⌘ check of a path, and no
    /// connection of bateri's own to the host.
    ///
    /// **The one gate.** Every add-on that works on a server starts from this and
    /// not from `remote_target` (which says only that an `ssh` is running, and
    /// is for what the pane *shows*: the line under it, the tab's mark). The
    /// pane learns it is a server pane when the terminal appears
    /// ([`Self::remote_edge`] is run again by `hold_service`), so whichever of the
    /// process-table probe and the terminal comes second still opens the gate.
    pub(crate) fn server_target(&self) -> Option<(u64, RemoteTarget, String)> {
        let target = self.session()?.remote_target()?;
        let shown = self.host().kept_terminal(self.uuid())?;
        shown.serves(&target.1).then_some(target)
    }

    /// The machine the pane's terminal is on, as far as what a click opens is concerned
    /// ([`PaneMachine`]): the server whose terminal the pane shows, this computer, or another
    /// machine bateri has no part in (a plain `ssh`).
    pub(crate) fn machine(&self) -> PaneMachine {
        match self.host().kept_terminal(self.uuid()) {
            Some(shown) => PaneMachine::Server(shown.account),
            None if self.is_plain_ssh() => PaneMachine::Elsewhere,
            None => PaneMachine::Here,
        }
    }

    /// Whether the pane is in a remote session that is a plain `ssh`: an `ssh`
    /// runs and the pane is not a server pane ([`Self::server_target`]). What
    /// the pane *does* with a thing the user hands it (a Finder drop) differs
    /// from a local pane's: a local path means nothing to the remote shell, so
    /// nothing is written to it either.
    pub(crate) fn is_plain_ssh(&self) -> bool {
        self.session()
            .is_some_and(|session| session.remote_target().is_some())
            && self.server_target().is_none()
    }

    /// Owner of the events ([`PaneHost`]).
    pub(crate) fn host(&self) -> &dyn PaneHost {
        &*self.ivars().host
    }

    /// Who the application that opened the pane is.
    pub(crate) fn identity(&self) -> &Identity {
        &self.ivars().identity
    }

    /// The path by which main-queue returns find the pane (`uploader`'s jobs
    /// capture it too).
    pub(crate) fn lookup(&self) -> PaneLookup {
        self.ivars().lookup
    }

    /// The report path reads the counters from here (`AppDelegate::report_and_exit`).
    pub(crate) fn renderer(&self) -> &Renderer {
        &self.ivars().renderer
    }

    pub(crate) fn link(&self) -> Option<&DisplayLink> {
        self.ivars().link.get()
    }

    /// The pane as a PNG, for an agent's `bateri view … shot`: its terminal or its page, brought
    /// down to the size `bt_shell_common::agent::view::picture_size` says (the pane's own with
    /// `full`). A page that is on the screen is the picture its last frame drew; `fresh` (a pane
    /// that is not seen, whose page was laid out for the request) is the page as it is now, and a
    /// page that has not drawn is that too. The terminal under a page is never its picture.
    ///
    /// Like a card's picture it is pulled and never pushed ([`TerminalPane::snapshot`]): no frame
    /// is asked for or counted. The buffers it fills are its own (`Shot`) and are given back with
    /// it, not kept as the card's are. The reason it cannot be made, when it cannot.
    pub(crate) fn view_picture(&self, full: bool, fresh: bool) -> Result<Vec<u8>, &'static str> {
        let link = self.link().ok_or("the pane is not up yet")?;
        let source = self
            .ivars()
            .surface
            .size()
            .filter(|(width, height)| *width > 0 && *height > 0)
            .ok_or("the pane has no room yet")?;
        let tile = bt_shell_common::agent::view::picture_size(source, full);
        let mut shot = Shot::default();
        let still = if link.shows_page() {
            link.snapshot_page(&mut shot, tile, fresh, frames_clock())
        } else {
            link.snapshot(&mut shot, tile)
        };
        let still = still.ok_or("the GPU could not draw it")?;
        bt_core::encode_png(still.width, still.height, &still.rgba)
            .ok_or("the picture could not be encoded")
    }

    /// The pane as it is now, as an image for a tile `size` points across at `scale` pixels to the
    /// point (a split tab's summary card, `tab_bar`): the whole of its frame — grid, history band,
    /// dock, pictures — drawn at the pane's own size and shrunk on the GPU, so the pixels that
    /// cross are the tile's. `None` before the pane has been laid out or if the GPU declined.
    ///
    /// Pulled, never pushed: it asks the link for no frame and takes none of its damage, counts in
    /// none of its tokens and steps none of its animations (`bt_gpu::DisplayLink::snapshot`). A
    /// pane in a tab that is not shown answers like any other — its renderer, surface and session
    /// live while it is hidden; only its frames stop. The cursor is where it is heading, drawn in
    /// the open phase of its blink.
    ///
    /// The textures stay between two calls (the card asks every half second) until
    /// [`TerminalPane::release_snapshot`].
    ///
    /// **This is the card's picture**: a page's last frame is scaled to the tile on purpose, as a
    /// thumbnail. A motion that plays a pane at its own size asks [`TerminalPane::motion_picture`],
    /// which never scales a page.
    ///
    /// **A pane that shows a program's view is the view's picture**, not the terminal's under it:
    /// the web view's own, asked for and kept (`pencere_view::still`). The view takes its first
    /// picture when it has loaded, so there is one almost always; for the call or two before
    /// any has come (or after the card let go of them) the pane's terminal is what the tile
    /// shows, below, since a tile is never empty. **A page of the kit's own** (a view bateri
    /// draws, `crate::native_page`) is its last drawn picture, images among it, kept by the
    /// link for the purpose: the page is not asked to build or move, and until it has drawn
    /// the terminal is the picture, as for the web view.
    pub fn snapshot(&self, size: (f64, f64), scale: f64) -> Option<CFRetained<CGImage>> {
        let tile = |points: f64| (points * scale).round().max(1.0) as u32;
        if let Some(host) = self.view_host()
            && let Some(image) = host.still((tile(size.0), tile(size.1)), scale)
        {
            return Some(image);
        }
        let link = self.link()?;
        // A still asked for from inside a still (the session's notices run on this thread) gets
        // none rather than a second borrow.
        let mut shot = self.ivars().shot.try_borrow_mut().ok()?;
        let still = link.snapshot(
            shot.get_or_insert_with(Shot::default),
            (tile(size.0), tile(size.1)),
        )?;
        crate::snapshot::image(&still)
    }

    /// The pane's body as a picture for a motion that plays while the pane changes size (a split
    /// that opens or closes, Zoom Pane), for a room `size` points across at `scale` pixels to the
    /// point: **what the pane shows in that room, never the last picture stretched to it**
    /// ([`BodyPicture`]). A terminal is [`TerminalPane::snapshot`]'s. A page of the kit is laid out
    /// once for the room and drawn at one pixel to a pixel — what the pane showed when its last
    /// frame was built for exactly that room, the page as it will be when the room is another
    /// (`bt_gpu::DisplayLink::snapshot_page_sized`); the card's picture, which scales the page's
    /// last frame to a tile on purpose, would blow a small page up or cut a reshaped one. A web
    /// view cannot be laid out off screen: its own picture, at its own size
    /// ([`ViewHost::own_still`]). `None` before the pane has been laid out, when
    /// the page is being built or if the GPU declined: a motion with a picture missing does not
    /// play, and the terminal under a view is never what the pane shows.
    ///
    /// Pulled like [`TerminalPane::snapshot`]: the link is asked for no frame and its damage,
    /// statistics, clock and counters are not touched. A page of the kit is built for the room
    /// as it is for a frame, though (and, like the unseen page of a `bateri view` picture, tells
    /// the pane its outline as a frame does), so the page's own layout is at that room from here
    /// on: the room it is about to have, which the next frame lays it out at again. Let go of
    /// with [`TerminalPane::release_snapshot`].
    pub(crate) fn motion_picture(&self, size: (f64, f64), scale: f64) -> Option<BodyPicture> {
        if let Some(host) = self.view_host() {
            return Some(BodyPicture::Pinned(host.own_still()));
        }
        let link = self.link()?;
        if link.shows_page() {
            let tile = |points: f64| (points * scale).round().max(1.0) as u32;
            // A still asked for from inside a still gets none rather than a second borrow.
            let mut shot = self.ivars().shot.try_borrow_mut().ok()?;
            let still = link.snapshot_page_sized(
                shot.get_or_insert_with(Shot::default),
                (tile(size.0), tile(size.1)),
                frames_clock(),
            )?;
            let page = crate::snapshot::image(&still)?;
            // Asked for after the page: the fields stand where the layout it was drawn in put them.
            return Some(
                match self.page_fields_up().and_then(|fields| fields.picture()) {
                    Some(fields) => BodyPicture::Page(page, fields),
                    None => BodyPicture::Whole(page),
                },
            );
        }
        self.snapshot(size, scale).map(BodyPicture::Whole)
    }

    /// The corner the pane's body holds to while its edges move ([`Hold`]): a program's view, a
    /// web view or a page of the kit, is laid out from the top left and keeps its first rows
    /// there; a terminal's text is anchored at its foot.
    pub(crate) fn body_hold(&self) -> Hold {
        Hold::of_body(self.shows_web_view() || self.shows_page())
    }

    /// A motion has ended: a web view over the pane asks for its picture again, to play in the
    /// next ([`ViewHost::keep_own_still`]). Nothing for any other pane.
    pub(crate) fn keep_view_picture(&self) {
        if let Some(host) = self.view_host() {
            host.keep_own_still();
        }
    }

    /// Lets go of what [`TerminalPane::snapshot`] kept: its textures and buffers. The next
    /// snapshot makes them again.
    pub fn release_snapshot(&self) {
        self.ivars().shot.replace(None);
        if let Some(host) = self.view_host() {
            host.release_still();
        }
    }

    /// Scrolling **input** reached this pane's grid — the wheel, a page
    /// scroll, a search jump: the scroll bar shows
    /// (`bt_gpu::DisplayLink::poke_scrollbar`). Every scroll gate calls this
    /// and nothing on the output path does, so streaming output never lights
    /// the bar. Silent before the link is born.
    ///
    /// Scrolling input also ends a jump to the latest line on its way
    /// ([`PaneIvars::jumping`]): the window is the user's again, so "Jump to
    /// latest" may come back at once.
    pub(crate) fn poke_scrollbar(&self) {
        if self.ivars().jumping.take().is_some() {
            self.refresh_jump();
        }
        if let Some(link) = self.link() {
            link.poke_scrollbar();
        }
    }

    /// Shows, relabels or hides "Jump to latest" ([`JumpLatest`]) from the
    /// session's count of lines below a scrolled window
    /// (`bt_core::Session::unseen_rows`) and puts it in the pane's
    /// bottom-right corner, above the dock. A zero count — the window back
    /// at the bottom — hides it and ends a jump on its way.
    ///
    /// **A count that moved during the jump lands it at once**: the glide
    /// was booked as a distance, and a window scrolled up stays on its rows
    /// while output comes, so it would stop that many rows short of a
    /// bottom that moved — under a flood, never arrive. The rest of the way
    /// is a jump. Asks for no frame itself.
    pub(crate) fn refresh_jump(&self) {
        let ivars = self.ivars();
        let rows = self.session().map_or(0, |session| session.unseen_rows());
        if rows == 0 {
            ivars.jumping.set(None);
        }
        match ivars.jumping.get() {
            _ if rows == 0 => ivars.jump.set(None, |_| None),
            Some(at) => {
                if rows != at
                    && let Some(session) = self.session()
                {
                    ivars.jumping.set(Some(rows));
                    session.scroll_to(f32::MAX, false);
                }
                ivars.jump.set(None, |_| None);
            }
            None => ivars.jump.set(Some(rows), |size| self.jump_place(size)),
        }
    }

    /// Where "Jump to latest" of `size` stands ([`jump_origin`]), from the
    /// grid's own two reserves in this pane's cell
    /// ([`TerminalPane::sync_geometry`]): the always-up track's
    /// (`ScrollbarMode::reserve_px`) and the dock's (`bt_gpu::dock_px`) —
    /// so a resize or a new point size places it without waiting for a
    /// frame. The dock's band grows past its reserve only while a command is
    /// typed, and typing returns the window to the bottom, which hides the
    /// button. `None` off a window.
    fn jump_place(&self, size: NSSize) -> Option<NSPoint> {
        let scale = self.window()?.backingScaleFactor();
        let ivars = self.ivars();
        let cell = self.cell_metrics(scale);
        let track = f64::from(ivars.scrollbar.get().reserve_px(cell)) / scale;
        let dock = f64::from(bt_gpu::dock_px(ivars.dock_rows.get(), cell)) / scale;
        Some(jump_origin(self.bounds().size, size, track, dock))
    }

    /// "Jump to latest" was clicked: the window goes to the bottom — gliding,
    /// or at once where the scroll is not smooth (Reduce Motion, `snap`) —
    /// and the bar shows the move (`go_to_block`'s shape). A window that
    /// moved hides the button until the count is zero
    /// ([`PaneIvars::jumping`]); one that did not keeps it, or nothing would
    /// bring it back.
    pub(crate) fn jump_to_latest(&self) {
        let Some(session) = self.session() else {
            return;
        };
        let rows = session.unseen_rows();
        // The travel's end is the bottom: `scroll_to` clamps past it.
        let moved = session.scroll_to(f32::MAX, self.ivars().smooth_scroll.get());
        self.poke_scrollbar();
        if moved == Some(true) {
            self.ivars().jumping.set(Some(rows));
            self.ivars().jump.set(None, |_| None);
        }
    }

    /// The pointer is over this pane's scroll bar strip, or not
    /// (`bt_gpu::DisplayLink::set_scrollbar_hover`) — the view's tracking
    /// area says so in an unfocused pane too. Silent before the link is born.
    pub(crate) fn set_scrollbar_hover(&self, on: bool) {
        let (_, drag) = self.ivars().bar_pointer.get();
        self.ivars().bar_pointer.set((on, drag));
        if let Some(link) = self.link() {
            link.set_scrollbar_hover(on);
        }
        self.refresh_marks_wanted();
    }

    /// The scroll bar's thumb is held, or let go
    /// (`bt_gpu::DisplayLink::set_scrollbar_drag`). Silent before the link
    /// is born.
    pub(crate) fn set_scrollbar_drag(&self, on: bool) {
        let (hover, _) = self.ivars().bar_pointer.get();
        self.ivars().bar_pointer.set((hover, on));
        if let Some(link) = self.link() {
            link.set_scrollbar_drag(on);
        }
        self.refresh_marks_wanted();
    }

    /// Whether the block marks are wanted — the bar is wide, so its block
    /// lane is on screen: the always-up form, or the pointer over the strip
    /// or holding the thumb; in a pane that can be seen and in a form that
    /// draws at all. A change goes to the session
    /// (`bt_core::Session::set_block_marks`); becoming wanted drives the index
    /// at once — a motion frame never reaches `bt-core`, so waiting for one
    /// would never bring the marks. While not wanted the index stops where it
    /// is; the tip goes with the marks.
    pub(crate) fn refresh_marks_wanted(&self) {
        let ivars = self.ivars();
        let (hover, drag) = ivars.bar_pointer.get();
        let wanted = ivars.seen.get()
            && match ivars.scrollbar.get() {
                ScrollbarMode::Always => true,
                ScrollbarMode::Auto => hover || drag,
                ScrollbarMode::Never => false,
            };
        // Before the session there is nobody to tell: its start asks again.
        let Some(session) = self.session() else {
            return;
        };
        if ivars.marks_wanted.replace(wanted) == wanted {
            return;
        }
        session.set_block_marks(wanted);
        if wanted {
            self.kick_search();
        } else {
            self.hide_block_tip();
        }
    }

    /// Whether the scroll bar's thumb is held — a drag in progress.
    pub(crate) fn thumb_held(&self) -> bool {
        self.ivars().bar_pointer.get().1
    }

    /// The pane became seen or covered ([`TerminalPane::set_visible`]'s
    /// half for the block marks): a covered pane drives no index.
    pub(crate) fn set_seen(&self, seen: bool) {
        self.ivars().seen.set(seen);
        self.refresh_marks_wanted();
    }

    /// Shows the tip of the block mark `handle` beside it — `mark` is the
    /// mark's target and `strip` the bar's left edge, both in the terminal
    /// view's points — or hides it (`None`, or a block that is gone). The
    /// same mark again is a no-op; asks for no frame.
    pub(crate) fn show_block_tip(&self, handle: Option<BlockHandle>, mark: NSRect, strip: f64) {
        let ivars = self.ivars();
        if handle.is_some() && ivars.tip_for.get() == handle {
            return;
        }
        let info = handle
            .zip(self.session())
            .and_then(|(handle, session)| session.block_info(handle));
        let Some(info) = info else {
            self.hide_block_tip();
            return;
        };
        ivars.tip_for.set(handle);
        let parts = &ivars.block_tip;
        let meta = block_meta(&info, |started| self.time_of_day(started));
        let border = parts.tip.borderWidth();
        let room = (strip - TIP_OFFSET - TIP_MARGIN - 2.0 * border).min(TIP_MAX_WIDTH);
        let size = parts.fill(&info, &meta, room);
        parts
            .tip
            .setFrameFromContentFrame(NSRect::new(NSPoint::new(0.0, 0.0), size));
        let frame = parts.tip.frame();
        // The view is flipped, the pane is not: the mark's middle in the
        // pane's own space, then the tip clamped inside the pane.
        let view = self.view();
        let middle = NSPoint::new(strip, mark.origin.y + mark.size.height / 2.0);
        let at = self.convertPoint_fromView(middle, Some(view));
        let bounds = self.bounds();
        let x = (at.x - TIP_OFFSET - frame.size.width)
            .min(bounds.size.width - TIP_MARGIN - frame.size.width)
            .max(TIP_MARGIN);
        let y = (at.y - frame.size.height / 2.0)
            .min(bounds.size.height - TIP_MARGIN - frame.size.height)
            .max(TIP_MARGIN);
        parts.tip.setFrameOrigin(NSPoint::new(x, y));
        parts.tip.setHidden(false);
    }

    /// Whether the block tip is showing.
    pub(crate) fn block_tip_shown(&self) -> bool {
        self.ivars().tip_for.get().is_some()
    }

    /// Hides the block tip.
    pub(crate) fn hide_block_tip(&self) {
        self.ivars().tip_for.set(None);
        self.ivars().block_tip.tip.setHidden(true);
    }

    /// A click on the block mark `handle`: the block's row goes two rows
    /// below the window's top — gliding, or at once where the scroll is not
    /// smooth (Reduce Motion, `snap`) — and the bar shows the move. `true` if
    /// the mark still pointed at a block.
    pub(crate) fn go_to_block(&self, handle: BlockHandle) -> bool {
        let Some(session) = self.session() else {
            return false;
        };
        let Some(info) = session.block_info(handle) else {
            return false;
        };
        let top = info.depth.saturating_sub(2) as f32;
        session.scroll_to(top, self.ivars().smooth_scroll.get());
        self.poke_scrollbar();
        true
    }

    /// Reads the lines of the commands that started into the pane's command memory
    /// ([`bt_core::Session::remember_commands`]); the main queue's turn after a start.
    pub(crate) fn remember_commands(&self) {
        if let Some(session) = self.session() {
            session.remember_commands();
        }
    }

    /// The window goes to command `id`'s row: it goes two rows below the window's top, as a click
    /// on its block mark does ([`Self::go_to_block`]). `false` once its row has left the history
    /// or while a program holds the screen.
    pub(crate) fn show_command(&self, id: CommandId) -> bool {
        let Some(session) = self.session() else {
            return false;
        };
        let Some(depth) = session.command_depth(id) else {
            return false;
        };
        session.scroll_to(
            depth.saturating_sub(2) as f32,
            self.ivars().smooth_scroll.get(),
        );
        self.poke_scrollbar();
        true
    }

    /// A start (Unix seconds) as the user's short time of day — `NSDateFormatter`'s
    /// short time style follows the 12/24-hour preference.
    fn time_of_day(&self, started: u32) -> String {
        let format = self.ivars().time_format.get_or_init(|| {
            let format = NSDateFormatter::new();
            format.setDateStyle(NSDateFormatterStyle::NoStyle);
            format.setTimeStyle(NSDateFormatterStyle::ShortStyle);
            format
        });
        let date = NSDate::dateWithTimeIntervalSince1970(f64::from(started));
        format.stringFromDate(&date).to_string()
    }

    /// The terminal view.
    pub(crate) fn view(&self) -> &BateriView {
        &self.ivars().view
    }

    pub fn session(&self) -> Option<&Arc<Session>> {
        self.ivars().session.get()
    }

    /// Gives the renderer the settings' font with this pane's point-size
    /// delta as a **request** — the launch path ([`TerminalPane::new`]): the
    /// atlas opens in `start`'s `sync_geometry` and that also writes the font
    /// slot. The return value (whether it changed) is not a question here: the
    /// geometry has not been built at all yet.
    fn request_font(&self, font: &FontOptions) {
        let _ = self
            .ivars()
            .renderer
            .set_font(&self.ivars().zoom.get().apply(font));
    }

    /// The font in the file changed: the point-size delta is updated by
    /// [`Zoom::after_reload`]'s rule. It does not apply the font; after the
    /// settings are written [`TerminalPane::apply_font`] applies it.
    pub(crate) fn zoom_after_reload(&self, old: &FontOptions, new: &FontOptions) {
        let zoom = self.ivars().zoom.get().after_reload(old, new);
        self.ivars().zoom.set(zoom);
    }

    /// Consumes the rest of the birth package: decides the dock reserve,
    /// builds the first geometry and opens the session.
    ///
    /// The integration was asked **once** on the owner's side and gave both
    /// answers together: the child's environment and the dock's existence
    /// (`AppDelegate::shell_integration`, [`PaneLaunch::integration`]).
    /// With two separate calls the two could diverge — a session that loses
    /// two rows from the window but has no dock (or the reverse), and the
    /// symptom would be silent. **Before** the geometry: the grid height must
    /// see the dock reserve, otherwise the shell is born at launch with one
    /// row too many and the first frame eats a `TIOCSWINSZ` for the correction.
    ///
    /// `working_directory` is the caller's decision (the active
    /// tab's directory, else home). The error returns to the caller: in the
    /// first window the process exits, in ⌘T/⌘N only that window closes —
    /// the other tabs' shells must not die because a new one could not be born.
    ///
    /// `launch.initial_input` is the shell's first input (⌘T in
    /// a remote tab, `AppDelegate::open_window`'s decision); `None` → an
    /// ordinary local shell.
    ///
    /// The pane must be attached to a window (`contentView`): the scale is
    /// read from it ([`TerminalPane::sync_geometry`]); if not, an error. A
    /// second call is an error too: the package is consumed once.
    pub fn start(&self, mtm: MainThreadMarker) -> std::io::Result<()> {
        let Some(birth) = self.ivars().birth.take() else {
            return Err(std::io::Error::other("pane started a second time"));
        };
        let rows = birth_dock_rows(&birth);
        self.ivars().dock_rows_at_birth.set(rows);
        self.ivars().dock_rows.set(rows);
        // The grid size derives from the window; the session is born with its
        // first size so the shell sees the right `TIOCSWINSZ` at launch.
        let Some(grid) = self.sync_geometry() else {
            return Err(std::io::Error::other("pane is not attached to a window"));
        };
        self.start_session(mtm, grid, birth)?;
        // A tool's face is a page of its own, up from the pane's first moment.
        if let Some(crate::launch::Tool::Inspector { target }) = self.ivars().tool {
            self.start_inspector(target);
        }
        Ok(())
    }

    /// The terminal of this Mac the pane's first program runs in: kablo's, started with what
    /// [`Session::spawn`] would start it with — the shell, or for a pane that shows a terminal
    /// a server keeps the pipe to it (`ssh-hold --first`), which is then this terminal's
    /// program and the pane's two terminals are two handles: this one carries the bytes, the
    /// server's is what the pane shows ([`Self::kept_terminal`]-side questions, [`Shown`]).
    /// `None` — an ordinary pane, the program is the session's own child — in a timed run
    /// (its scripts are the result and kablo is not part of it) and where there is no kablo to
    /// put it in ([`PaneHost::open_local_terminal`]). A pane like that does not outlive its
    /// session.
    ///
    /// The stream's ops read the pane's terminal from the outside, by the program's pid
    /// ([`jobs::StreamTty`]): `shell_parent` says how the shell is found below it. `program`
    /// is a child that is a program started in the shell's place: it asks its terminal the
    /// moment it starts, and its questions are kept for this pane. `pipe`: the child is the pipe
    /// to a terminal on a server, which is not kept to be started again — the server's is.
    /// `after_pipe`: the shell that follows the pipe in the same terminal, kept once the pipe is
    /// over. `resumes`: the shell carries the integration, so it brings a program back itself.
    /// `program`: a program of the pane's own, with what the person's shell has that was added
    /// to its environment — which goes to it and is not written to disk with its terminal.
    fn local_terminal(
        &self,
        options: &SessionOptions,
        shell_parent: ShellParent,
        program: Option<&[(String, String)]>,
        pipe: bool,
        after_pipe: Option<&bt_core::ChildLaunch>,
        resumes: bool,
    ) -> Option<bt_core::Stream> {
        // A tool's process is the pane's own and ends with it: no terminal of kablo's, which
        // would keep it past bateri, and no row for it in the ledger.
        if self.ivars().run.is_some() || self.ivars().tool.is_some() {
            return None;
        }
        let history = u32::try_from(options.terminal.scrollback).unwrap_or(u32::MAX);
        // A program's pane goes with its terminal: one that is gone before the pane comes for it
        // is not made again as a shell.
        let goes_with_it = self.ivars().runs.borrow().ends_with_its_terminal();
        // What shows a shell is started again after the Mac's restart, a program only when it
        // said how to be brought back, and the pipe to a server's terminal is not — the shell
        // that follows a pipe is, once it is there.
        let persons = program.unwrap_or_default();
        let kept = KeptFrom::of(
            goes_with_it,
            program.is_some(),
            pipe,
            after_pipe,
            resumes,
            persons,
        );
        let stream = self.host().open_local_terminal(
            self.uuid(),
            &options.child_launch(),
            history,
            program.is_some(),
            goes_with_it,
            kept,
        )?;
        *self.ivars().born_with.borrow_mut() = (
            options.working_directory.clone(),
            options
                .initial_input
                .as_ref()
                .map(|input| input.line.clone()),
        );
        self.wait_for_terminal(&stream);
        Some(bt_core::Stream {
            ops: Arc::new(jobs::StreamTty::new(stream.ops, shell_parent)),
            ..stream
        })
    }

    /// The pane is born over a stream whose terminal has not come: nothing waits for it, and
    /// the pane says so **once**, [`WAIT_LINE_AFTER`] in, if it is still waiting then — a dim line
    /// in the corner with three bars that rise and fall, not written to the terminal, that goes
    /// when the wait is over — and **once** more, [`ORDINARY_LINK_AFTER`] in, with a link to an ordinary shell
    /// instead ([`TerminalPane::open_ordinary_shell`]). What ends the wait says so
    /// ([`bt_core::ChildPid::when_settled`]): no timer repeats and nothing asks. A wait that ended
    /// as the pane showed a terminal that was not there after all begins again, and is said again
    /// the same way, its two clocks from the start ([`bt_core::ChildPid::waits_again`]).
    fn wait_for_terminal(&self, stream: &bt_core::Stream) {
        // A stream whose wait is over already (a refusal that gave the pane an ordinary shell
        // before the pane was built) has no wait to say.
        if stream.pid.is_settled() {
            return;
        }
        *self.ivars().wait_ops.borrow_mut() = Some((Arc::clone(&stream.ops), stream.pid.clone()));
        self.say_wait(stream.silence.is_some());
        let (id, lookup) = (self.id(), self.lookup());
        stream.pid.when_waiting_again(move || {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    // A new terminal is on its way in place of the one that was not there.
                    pane.say_wait(false);
                }
            });
        });
    }

    /// The wait [`TerminalPane::wait_for_terminal`] says, from now: the line and the link on
    /// their clocks, and their end with the wait's. `found`: the pane waits for a terminal found
    /// again, which the line names.
    fn say_wait(&self, found: bool) {
        let Some((ops, pid)) = self.ivars().wait_ops.borrow().clone() else {
            return;
        };
        let (id, lookup) = (self.id(), self.lookup());
        if let Ok(when) = DispatchTime::try_from(WAIT_LINE_AFTER) {
            let _ = DispatchQueue::main().after(when, move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.show_wait_line(found);
                    // The same moment says it to the log, with the step the wait is in: a
                    // terminal that never comes is written nowhere else.
                    ops.still_waiting();
                }
            });
        }
        if let Ok(when) = DispatchTime::try_from(ORDINARY_LINK_AFTER) {
            let _ = DispatchQueue::main().after(when, move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.offer_ordinary_shell();
                }
            });
        }
        pid.when_settled(move || {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.terminal_settled();
                }
            });
        });
    }

    /// Whether the pane still has no terminal: its session has not settled.
    fn still_waiting_for_terminal(&self) -> bool {
        self.session()
            .is_some_and(|session| !session.child_settled())
    }

    /// The line of the wait, if the pane still has no terminal.
    fn show_wait_line(&self, found: bool) {
        if !self.still_waiting_for_terminal() {
            return;
        }
        let text = if found {
            "Bringing the terminal back"
        } else {
            "Starting the terminal"
        };
        self.ivars().wait_line.show(text, self.bounds());
    }

    /// The link to an ordinary shell, beside the line, if the pane still has no terminal.
    fn offer_ordinary_shell(&self) {
        if self.still_waiting_for_terminal() {
            self.ivars().wait_line.offer(self.bounds());
        }
    }

    /// The person clicked the link: the owner of the pane's stream gives it an ordinary shell
    /// ([`bt_core::PtyOps::ordinary_instead`]), and what becomes of the terminal is its to say.
    /// Only a click gets here, once; the link goes at the click and the line with the terminal's
    /// stand-in (the shell is on the stream, [`TerminalPane::terminal_settled`]) — or, when the
    /// terminal came first and the choice is not taken, with the owner's word that the pane shows
    /// its terminal ([`bt_core::ChildPid::shown`]).
    fn open_ordinary_shell(&self) {
        self.ivars().wait_line.withdraw();
        let ops = self
            .ivars()
            .wait_ops
            .borrow()
            .as_ref()
            .map(|(ops, _)| Arc::clone(ops));
        if let Some(ops) = ops {
            ops.ordinary_instead();
        }
    }

    /// The wait for the terminal is over: the line, its bars and the link go. What the wait was
    /// said with is kept while the pid is not known: a wait that ended as the pane showed its
    /// terminal may begin again ([`bt_core::ChildPid::waits_again`]).
    fn terminal_settled(&self) {
        self.ivars().wait_line.hide();
        if !self.still_waiting_for_terminal() {
            self.ivars().wait_ops.borrow_mut().take();
            if self.ivars().front_gave_up.replace(false) {
                self.after_on_main(0, REPLAY_POLL, Self::front_polled);
            }
        }
    }

    /// The text of the line of the wait, while it shows ([`TerminalPane::show_wait_line`]).
    pub fn wait_line_text(&self) -> Option<String> {
        self.ivars().wait_line.words()
    }

    /// The text of the link to an ordinary shell, while it shows.
    pub fn ordinary_link_text(&self) -> Option<String> {
        self.ivars().wait_line.link_words()
    }

    /// Whether the bars of the wait are to move (the line is up and Reduce Motion is off).
    pub fn wait_bars_turn(&self) -> bool {
        self.ivars().wait_line.is_moving()
    }

    /// Whether every bar has its animation in a window: what a pane put back in a window must
    /// still have.
    pub fn wait_bars_play(&self) -> bool {
        self.ivars().wait_line.is_playing()
    }

    /// How low and how high the animation of each bar of the wait goes, as parts of the tallest
    /// the bars are now (`None` for a bar that has none): an animation made for an earlier font
    /// is off.
    pub fn wait_bars_reach(&self) -> Vec<Option<(f64, f64)>> {
        self.ivars().wait_line.reach()
    }

    /// When the animation of each bar of the wait begins, in Core Animation's time base (`None`
    /// for a bar that has none): an animation put again begins where the one before it did.
    pub fn wait_bars_begins(&self) -> Vec<Option<f64>> {
        self.ivars().wait_line.begins()
    }

    /// Takes the animation off the bars of the wait, as a layer may lose it when its window
    /// changes: a test does it by hand and looks that the pane puts it again.
    pub fn wait_bars_drop_animation(&self) {
        self.ivars().wait_line.drop_animation();
    }

    /// The heights of the bars at rest as parts of the tallest (the font's capital): what the
    /// layers say, which is the heights they stand at under Reduce Motion.
    pub fn wait_bars_rest(&self) -> Vec<f64> {
        self.ivars().wait_line.heights()
    }

    /// The heights the bars are drawn at now, in the same parts, as the animation has them.
    pub fn wait_bars_drawn(&self) -> Vec<f64> {
        self.ivars().wait_line.drawn_heights()
    }

    /// The colour of the bars and the colour of the words, each as red, green, blue and alpha.
    pub fn wait_colors(&self) -> Option<([f64; 4], [f64; 4])> {
        self.ivars().wait_line.colors()
    }

    /// The family the words of the wait are set in, whether it is one with a single width for
    /// every character, and the width of its cell in points.
    pub fn wait_font(&self) -> (String, bool, f64) {
        let line = &self.ivars().wait_line;
        (line.family(), line.is_fixed_pitch(), line.cell())
    }

    /// Where the line of the wait, its bars and the link are, in the pane's own coordinates,
    /// while they show: what a test hits.
    pub fn wait_frames(&self) -> (Option<NSRect>, Option<NSRect>, Option<NSRect>) {
        let line = &self.ivars().wait_line;
        (line.line_frame(), line.bars_frame(), line.link_frame())
    }

    /// Clicks the link, as a click does: through the control's action.
    pub fn click_ordinary_link(&self) {
        self.ivars().wait_line.press_link();
    }

    /// Opens the session and attaches the link that drives frames. The order
    /// is required: `Session` wants `Wake`, the link wants `Session`, `Waker`
    /// is born from the link.
    fn start_session(
        &self,
        mtm: MainThreadMarker,
        grid: Grid,
        birth: Birth,
    ) -> std::io::Result<()> {
        let Birth {
            stats,
            settings,
            theme,
            launch,
            integration:
                Integration {
                    env: integration,
                    shell_args,
                    dock_rows: _,
                },
        } = birth;
        let Launch {
            working_directory,
            initial_input,
            uuid: _,
            replay,
            env: extra_env,
            held,
            runs,
            program,
            tool: _,
        } = launch;
        // Whether the pipe is started or a terminal shown again goes on, the pane is the
        // program's it was asked for by: the pipe has the flag on its own command line, and
        // the pane's next save says it again.
        if let Some(held) = &held {
            self.ivars().asked_for.replace(AskedFor {
                close_at_end: held.close_at_end,
                program_only: held.program_only,
                keep_unsaid: held.keep_unsaid,
                opener: held.opener.clone(),
            });
        }
        // The program a click opened the pane for: on this Mac it is what the terminal runs in
        // place of the login shell, started directly, so the terminal ends with it; on a server
        // the pipe's terminal is asked for it by the service ([`Self::program_start`]).
        let local_program = program
            .as_ref()
            .filter(|_| held.is_none())
            .and_then(|program| program.argv.split_first())
            .map(|(program, args)| (program.clone(), args.to_vec()));
        // What the person's shell has, for a program that reads no startup file of its own:
        // under everything else that is added to the child, which is said of this pane.
        let program_env = program
            .as_ref()
            .filter(|_| held.is_none())
            .map(|program| program.env.clone())
            .unwrap_or_default();
        let persons = program_env.clone();
        self.ivars()
            .program
            .replace(program.filter(|_| held.is_some()));
        let asked_shell = runs.shell().map(std::path::Path::to_path_buf);
        // The pane's own program is a shell: only then is its name what the title says at the
        // prompt. A pane asked for `fish` says `fish`, whatever the user's own shell is.
        let shell_name = (self.ivars().run.is_none() && held.is_none())
            .then(|| runs.shell_name())
            .flatten();
        // A program in the shell's place is the terminal's own process, whoever started it: a
        // click that opened a path in it (the pane starts it), or a command (`bateri split --
        // PROGRAM`: the command started it, and the pane shows its terminal). What the pane runs
        // says where the terminal's shell is, so that no reading of the process table takes that
        // program for one ([`child::PaneRuns::shell_parent`]). Not in a pane whose program is the
        // pipe to a server.
        let says = (self.ivars().run.is_none() && held.is_none())
            .then(|| runs.shell_parent())
            .flatten();
        self.ivars().runs.replace(runs);
        // In smoke and measurement runs the shell is fixed: the result must not
        // depend on the user's `$SHELL` and rc file. The owner of the scripts
        // is `bt-core`; that `smoke_shell` gives eight cells and six glyphs is
        // tested there — so the `cells=8` and `glyphs=6` expectations are not a
        // documentation sentence but a tested claim.
        //
        // The branch asks for the **load**, not the duration: the same `Run`
        // sets up both the deadline and the guard, and the load is independent
        // of them.
        //
        // An untimed session's command and the shell's parent come from
        // one call ([`child::shell_command`]): on macOS `login(1)` with
        // `-q`, so its `Last login:` banner never lands on the grid (an
        // unresolved user or shell falls back to `None`, alacritty's own
        // `login` path). The timed run's scripts are the shell itself, so
        // they are `Direct`; deciding the parent in the same branch as the
        // command is what keeps the two from disagreeing.
        // A program the pane starts is one a click opened a path in, which runs in the shell's
        // place.
        debug_assert!(local_program.is_none() || says == Some(ShellParent::NoShell));
        // The terminal of a program the pane starts keeps the program's first questions for it.
        let starts_program = local_program.is_some();
        let (command, shell_parent, follows_pipe) = match self.ivars().run {
            None => {
                let shell = child::shell_command_for(asked_shell, &shell_args);
                // A terminal a server keeps shown first: the program in front is the
                // pipe to it, and `shell_parent` is the shell's, since that is what the
                // process is once the terminal ends and the pipe has taken its place.
                match held
                    .as_ref()
                    .filter(|_| shell.0.is_some())
                    .and_then(|held| crate::launch::held_command(held, &integration, &shell_args))
                {
                    // The shell follows the pipe in this terminal unless the pane is the server
                    // terminal's and no more.
                    Some(pipe) => {
                        let stays = held.as_ref().is_some_and(|held| !held.close_at_end);
                        (Some(pipe), shell.1, shell.0.filter(|_| stays))
                    }
                    // The program a click opened the pane for is started here, in the shell's
                    // place; a terminal a command started is shown, and the shell's command is only
                    // what a terminal made here runs.
                    None => (local_program.or(shell.0), says.unwrap_or(shell.1), None),
                }
            }
            Some(run) => (
                Some(match run.workload {
                    Workload::Smoke => smoke_shell(),
                    // The load's duration is the same as the deadline: if it
                    // falls short the window idles at the tail of the run and
                    // the measurement samples idle frames. A load without a
                    // duration is now **not representable** — `Run` carries the
                    // duration next to the load, so the old `unwrap_or(0)` and
                    // the `debug_assert` defending it are gone.
                    Workload::Load => load_shell(run.seconds),
                }),
                ShellParent::Direct,
                None,
            ),
        };
        // Whether the wrapper was installed: if the integration's environment
        // is non-empty the shell will print our identity (the `blocks` tier has
        // no dock but has marks, i.e. it cannot be derived from `dock`). Before
        // the environment is moved into `env` below.
        let shell_marks = !integration.is_empty();
        let system_locale = child::locale_env(locale::system_locale()).filter(|_| {
            !program_env.iter().any(|(name, value)| {
                matches!(name.as_str(), "LC_ALL" | "LC_CTYPE" | "LANG") && !value.is_empty()
            })
        });
        let options = SessionOptions {
            command,
            // Directory and locale follow the same rule in **every**
            // session, timed run included: the decision has a single arm,
            // without exception, and neither of
            // the two fixed scripts depends on directory or locale —
            // `printf` with `sleep`, `date` with `printf`; paths absolute
            // or from `PATH`, output ASCII.
            //
            // The directory now comes from the caller: a new tab is in the
            // active tab's OSC 7 directory; in a timed run
            // and the first window `child::working_directory()`.
            working_directory,
            // The title's `~` rule; **the same resolution** as the directory (`child::home`).
            home: child::home(),
            // Shell integration sits beside the locale, in the same map:
            // both are environment **added** to the child and both go only
            // to the child. Their keys are disjoint (`LANG` ↔ `ZDOTDIR`),
            // so order does not matter.
            // The integration's environment comes **from the caller**: the
            // same answer also determines the dock's existence (`start`)
            // and if it were asked a second time here the two decisions
            // could diverge.
            // What the person's shell has comes first, so that everything said of this pane
            // is written over it; and where their shell names a locale, the system's is not
            // added over theirs (the rule of the locale: only where there is none).
            env: program_env
                .into_iter()
                .chain(extra_env)
                .chain(system_locale)
                .chain(integration)
                .collect(),
            cols: grid.cols,
            rows: grid.rows,
            cell_px: grid.cell.cell_px(),
            terminal: settings.terminal(),
            theme,
            // The dock's **existence**, not its reserve: `bt-core` hands
            // the caret over accordingly. Its source is the birth-reserve
            // slot (`start` wrote it a line earlier) and the alternate-screen
            // notifier's gate reads the same slot too, so they cannot diverge.
            dock: self.ivars().dock_rows_at_birth.get() > 0,
            // Clustering is on in all windows, timed run included.
            // Not a settings key: rolling back is this one line.
            cluster: true,
            // A timed run always gets `None` from `open_window` (single
            // window, no ⌘T), so its fixed scripts are unaffected by this.
            initial_input,
            shell_marks,
            // The identity is in every window, timed run included: the
            // variables read no file and do not move the tokens.
            pane_uuid: Some(self.ivars().uuid.clone()),
            // The machine's name: `file://$HOST/…` (GNU `ls --hyperlink`)
            // and OSC 7's named authority count as local. One `gethostname`
            // per pane; the timed run's tokens do not depend on it.
            hostname: crate::links::hostname(),
            // The note line a restored pane starts with; `None` everywhere else.
            replay,
            // A program that writes pencere frames is answered, and its view is
            // shown, in every pane but a timed run's: there the program is the
            // gate's own script, the pane's reader hears no frame and nothing is
            // written to it.
            views: self.view_options(shell_parent),
        };
        let after_pipe = follows_pipe.map(|command| {
            SessionOptions {
                command: Some(command),
                initial_input: None,
                ..options.clone()
            }
            .child_launch()
        });
        let wake = Arc::clone(&self.ivars().wake) as Arc<dyn Wake>;
        // A terminal window without a shell is an empty box; what to do is the caller's call
        // (first window: the process exits; later ones: that window closes).
        let (session, shell_parent) = match self.local_terminal(
            &options,
            shell_parent,
            starts_program.then_some(persons.as_slice()),
            held.is_some(),
            after_pipe.as_ref(),
            shell_marks,
        ) {
            // The shell runs in a terminal of kablo's on this Mac and the session reads its
            // bytes; the child's parent there is what it is for a shell started here.
            Some(stream) => (Session::streamed(options, wake, stream)?, shell_parent),
            None => (Session::spawn(options, wake)?, shell_parent),
        };
        let session = Arc::new(session);
        // A terminal that was running when this bateri came: its screen is being built from its
        // own past, which also says (the ledger) whether a program's view was open over it. The
        // program's view did not come and its dock's mirror is the past's: the program is
        // offered a restart and nudged to redraw.
        let shown_again = session.is_shown_again();
        if shown_again {
            // Offered, not forced: the conversation answers only where a program is in front of
            // the pane (§6.2), and a pane that had no view gets nothing written.
            if let Some(mark) = self.host().view_mark(self.uuid()) {
                // A view that was open when bateri quit unexpectedly is not opened by itself: it
                // was the program's view that may have taken bateri with it, and the next launch
                // would find it open again. The same for one the person was asked about and did
                // not answer, whichever way the bateri after it was left.
                if let Some(why) = hold_at_launch(&mark, self.host().launch_was_unexpected()) {
                    self.hold_view(
                        mark.program,
                        why,
                        held.as_ref().is_some_and(|held| held.resume.is_some()),
                    );
                }
                match held.as_ref().and_then(|held| held.resume.clone()) {
                    // A terminal a server keeps has no bridge behind it yet: the offer waits for
                    // its server to say what is in front of it ([`Self::offer_owed_view`]).
                    Some(resume) => {
                        self.ivars().view_owed.replace(Some(resume));
                    }
                    // One of this Mac: the offer waits for its past and its process
                    // ([`Self::offer_restart_here`]). Made now, it cannot tell a shell at its
                    // prompt — no mark says one yet, there is no pid to ask the tty with — and is
                    // written into the shell's line, and its time runs before the terminal is
                    // even attached.
                    None => self.ivars().restart_here.set(true),
                }
            }
            nudge_program(&session);
        }
        // The closing sequence reaches the session from here, not through the
        // link, and the keyboard holds its own copy; all three live on the main
        // thread, so where the last reference drops is clear (see `shutdown`).
        let _ = self.ivars().session.set(Arc::clone(&session));
        let _ = self.ivars().shell_parent.set(shell_parent);
        // The host marks' list at birth; its live change comes
        // from `AppDelegate::reload_settings` ([`Self::set_host_marks`]).
        session.set_host_marks(&settings.remote_hosts);
        session.set_shell_name(shell_name);
        // The text's contrast floor, before the first frame (this turn of the
        // main thread); its live change is [`Self::set_minimum_contrast`].
        session.set_minimum_contrast(settings.minimum_contrast);
        // A title notification that arrived before the session entered the slot
        // may have found an empty slot and dropped; the window's `start` closes
        // that (`TerminalWindow::start` → `refresh_title`), right after this call returns.
        let view = &self.ivars().view;
        view.attach(Arc::clone(&session));
        // The mouse translation must see the same grid as the session: the
        // size and count are the same ones that went to the `SessionOptions`
        // above. On the `resize` path the same triple is also written together
        // (`refresh_geometry`).
        view.set_metrics(grid, self.ivars().dock_rows.get());
        // The rhythm is the view's display link, as a timer; it gets the
        // frame loop to tick right below.
        let pacer = MacPacer::new(mtm, view);
        let link = DisplayLink::new(
            Arc::clone(&pacer) as Arc<dyn Pacer>,
            Rc::clone(&self.ivars().surface),
            Rc::clone(&self.ivars().renderer),
            session,
            Layout {
                dock_cols: grid.dock_cols,
                context: grid.context,
                dock_rows: self.ivars().dock_rows.get(),
                cell: grid.cell,
            },
            stats,
            // **Every pane watches**: a transition turns the tab's ring off or
            // on (`tabs::ring_running`), dock or not. In a dockless session it
            // still resizes nothing — `grid::dock_rows_for` gives a zero-row
            // birth zero on both screens, so the reserve never moves.
            Some(alt_screen_notifier(self.ivars().id, self.ivars().lookup)),
        );
        pacer.attach(mtm, link.ticker());
        // We do not want frames before the wake path is closed: a `Wakeup`
        // in between would be dropped silently.
        //
        // audit: `start_session` is called once per window, from `start`.
        // A silently swallowed `Err` here would produce the most insidious bug:
        // the old link's `Waker` stays, the window never wakes to shell output
        // again and not a single line of trace remains.
        assert!(
            self.ivars().wake.slot().replace(link.waker()).is_none(),
            "waker set a second time"
        );
        // The mouse mapping's vertical origin: like `set_metrics` it comes not
        // from the window but from the **frame** path, so once, after the link
        // is born. The mouse thus reads the drawn offset; a second computation
        // would mean "the click is off by a row" (`bt_gpu::Origin`).
        view.attach_origin(link.origin());
        // The cursor's style is the setting's too: the link is born with
        // `CursorMotion::default()` and the call here pulls it to the file's
        // value (in a hermetic run `Settings::default()`'s). `set_font`'s place
        // is `load_settings` but the style's cannot be: the link does not exist yet.
        // The dock's typing effects are here for the same reason.
        link.set_cursor_motion(settings.cursor_motion);
        link.set_glyph_fx(settings.keypress, settings.erase);
        link.set_dock_arrival(settings.dock_arrival);
        // The scroll bar's form, for the same reason; the grid above was
        // already sized with its reserve (`sync_geometry`).
        link.set_scrollbar_mode(self.ivars().scrollbar.get());
        // The top edge's mode, the same way: the link is born with `Fade` and
        // the grid above was cut with this mode's reserve — the two must agree
        // before the first frame.
        link.set_content_edge(self.ivars().content_edge.get());
        // The pointer's hand and tip over the block marks follow the drawn
        // marks, not only the pointer's moves.
        link.on_marks_published(marks_notifier(self.ivars().id, self.ivars().lookup));
        // Opening frame: `Session` is born dirty, we open the link once by hand.
        link.request_frame();
        let _ = self.ivars().link.set(link);
        // Reduce Motion **after** the link enters the slot: the first value
        // (the birth package's resolved value) lands on this pane's link from
        // here, the system's notification and the settings write later reach
        // all panes through `AppDelegate::apply_reduce_motion`. In a hermetic
        // run the resolved value is `false` and the link is born with that
        // value, so the call is a no-op (`DisplayLink::set_reduce_motion`).
        self.set_reduce_motion(self.ivars().reduce_motion.get());
        // The wheel's mode comes from the same resolved input (Reduce Motion is
        // the setting's third input) and the same later path (`apply_reduce_motion`).
        self.set_smooth_scroll(self.ivars().smooth_scroll.get());
        // The cursor's drawing numbers also land once at launch and are read
        // **from the slot**, not from the `link` in hand: the link was moved
        // into the slot in that call. `set_caret_style` is a no-op on the same
        // value, so it does not collide with the save-time path.
        self.apply_caret(&settings);
        // **The focus is seeded too** and the reason is the same ordering: the
        // window becomes key with `makeKeyAndOrderFront`, so
        // `windowDidBecomeKey:` fires **before** the link enters the slot and
        // that call is silently dropped. Without the seeding, in a window
        // opened in the background (`open -g`, a login item, a script-launched
        // open while another application is in front) no notification would
        // arrive and `focused` would stay `true`: an unfocused window would
        // draw a filled caret and set up the blink clock.
        self.apply_focus(self.is_active());
        // **And the keyboard**, for the same ordering: the view became first
        // responder, or another pane did, before the link entered the slot, and
        // the link is born believing the keyboard is its own. Unseeded, every
        // pane of a window opened with a split (a restored session, a tab torn
        // off with its panes) would draw a filled, blinking caret until the
        // keyboard came to it and left.
        if self.ivars().run.is_none()
            && let Some(link) = self.ivars().link.get()
        {
            link.set_keyboard_in_terminal(self.view().is_first_responder());
        }
        // **The dock's arrival**, for a shell born here and only that: a pane
        // that shows a terminal again (an update, a crash recovery) has a
        // shell at its prompt already, and the timed run
        // (`run`) has no dock. After the focus above: a tab born in a window
        // that is key is still hidden at this point, and the link asks for
        // focus only when the prompt comes. The link itself arms nothing for a
        // pane without a dock or one that is hidden.
        if !shown_again
            && self.ivars().run.is_none()
            && let Some(link) = self.link()
        {
            link.arm_arrival(settings.dock_arrival);
        }
        // The block marks, for the same ordering: the always-up form wants
        // them from the first frame, and no change will say so.
        self.refresh_marks_wanted();
        // The past of a terminal shown again is read on the reader's thread, and what the tab and
        // the probes learn from edges was not told while it was: told once it has been read. A
        // program in the shell's place has no mark that says it started, shown again or not.
        if shown_again || !shell_parent.has_shell() {
            self.after_on_main(0, REPLAY_POLL, Self::front_polled);
        }
        Ok(())
    }

    /// Whether what runs in the pane's terminal can be told: the past of a terminal this pane
    /// shows again has been read and the terminal's process is known
    /// ([`bt_core::Session::front_known`]), asked every [`REPLAY_POLL`] (`tries` is the number
    /// of times it was asked) until it is — or for [`REPLAY_POLLS`] times, a bound for a
    /// connection that never says the past is complete or what runs. A terminal just made has no
    /// past and is told once it is there.
    ///
    /// The one moment everything below starts from: the pid of a terminal found again comes
    /// with kablo's list of the machine's terminals, which can be a second and more behind the
    /// terminal's own bytes, and what is asked of the process table without it is asked of
    /// nothing — the pane read as a shell at its prompt over a program that ran, and the tab
    /// showed a command of no kind, with nothing to ask again.
    fn front_polled(&self, tries: u64) {
        let Some(session) = self.session().cloned() else {
            return;
        };
        if !session.front_known() && tries < REPLAY_POLLS {
            self.after_on_main(tries + 1, REPLAY_POLL, Self::front_polled);
            return;
        }
        // Out of tries, it knows no more than the launch did: it is asked again when the pid
        // comes (a relay that answers after the bound).
        self.ivars().front_gave_up.set(!session.front_known());
        // No mark may say that a command runs where the pane would read as a shell at its prompt,
        // dock and all, over the program: a program in the shell's place prints none, and the
        // marks of a command that started long ago can be gone with the start of the past (the
        // relay was replaced and built its picture from what it still keeps). What the pane runs
        // says the first, and what holds this computer's terminal the second. A server's shell is
        // the server's to say.
        if session.reader_alive()
            && !self.shows_kept_terminal()
            && let Some(&parent) = self.ivars().shell_parent.get()
            && let Some(child) = session.child_pid()
            && (!parent.has_shell() || jobs::job_in_foreground(parent, child, &SystemTable))
            && session.note_program_in_front(jobs::own_directory(parent, child, &SystemTable))
        {
            self.host().title_changed(self.ivars().id);
        }
        // The restart the program is owed, now that what is in front of the terminal is known:
        // not on a poll that ran out of tries, which knows nothing more than the launch did, and
        // not over a terminal with no process of its own (the person chose an ordinary shell
        // instead: the terminal and its program live on in kablo, for the next launch).
        if session.front_known()
            && session.child_pid().is_some()
            && self.ivars().restart_here.replace(false)
        {
            self.offer_restart_here(&session);
        }
        // The edges the past raised were not told ([`bt_core::Silence`]): a command that runs
        // now is news to the tab (its ring, its program's icon) and the probes that start from
        // it — the remote session, the program in front — run once, as for any command that
        // starts.
        Wake::command_started(&*self.ivars().wake);
    }

    /// The restart a terminal of this Mac shown again owes the program whose view was open
    /// ([`Self::restart_here`]), offered once its past is read and its process known: the
    /// conversation then sees a shell at its prompt, and the time the program has to open again
    /// runs from a terminal that is there. A shell in front takes no offer (the program ended
    /// while no bateri was there, or fell back and was quit): nothing is written, and the ledger
    /// forgets the view, or it would offer it at every launch to whatever ran in the pane then —
    /// the server's terminal does the same ([`Self::offer_owed_view`]). A program that has a view
    /// again by itself (it said `hello` on its own) is owed nothing.
    fn offer_restart_here(&self, session: &Arc<Session>) {
        if session.view_state() != Some(State::Idle) {
            return;
        }
        self.restart_view_offered(session, Session::restart_view);
        if self.ivars().view_hold.borrow().is_none() && session.view_state() != Some(State::Offered)
        {
            self.host().view_changed(self.uuid(), false, None);
        }
    }

    /// The screen the last frame drew changed: the dock goes away or comes
    /// back. Not the tab's ring — it reads the screen the terminal is on, which
    /// moves without a frame and says so itself (`Wake::screen_changed`).
    ///
    /// The sender is the frame path's notifier ([`alt_screen_notifier`]) and
    /// this method runs **on the next main-queue turn** — so as not to pull
    /// the rug from under a drawn frame.
    ///
    /// **It re-reads the truth**, ignoring what the notification carried: if
    /// two transitions chase each other (vim open-close) both jobs waiting in
    /// the queue see the same, current answer. If the dock's share did not
    /// change it **does not resize** — this gate upholds the "one resize per
    /// transition" claim.
    pub(crate) fn alt_screen_did_change(&self) {
        let Some(session) = self.ivars().session.get() else {
            return;
        };
        let wanted = grid::dock_rows_for(
            session.alt_screen(),
            session.remote_mark().is_some(),
            self.ivars().dock_rows_at_birth.get(),
        );
        if self.ivars().dock_rows.replace(wanted) == wanted {
            return;
        }
        // Reserve, grid and link **in a single block**: the frame path is on the
        // main thread too, so no frame can slip in between and no half state is drawn.
        self.refresh_geometry();
    }

    /// View ▸ Bigger (Cmd +): the point-size delta grows one step.
    pub(crate) fn zoom_in(&self) {
        self.change_zoom(Zoom::bigger);
    }

    /// View ▸ Smaller (Cmd −): the point-size delta shrinks one step.
    pub(crate) fn zoom_out(&self) {
        self.change_zoom(Zoom::smaller);
    }

    /// View ▸ Actual Size (Cmd 0): the delta is reset, the setting's point size.
    pub(crate) fn zoom_reset(&self) {
        self.change_zoom(|_, _| Zoom::default());
    }

    /// Bigger, Smaller, Actual Size: changes this pane's temporary point-size
    /// delta with `step` and applies the font. It does not touch the file and
    /// also works in a timed run — it reads nothing from the user's world.
    fn change_zoom(&self, step: impl FnOnce(Zoom, &FontOptions) -> Zoom) {
        let zoom = step(self.ivars().zoom.get(), &self.ivars().font.borrow());
        self.ivars().zoom.set(zoom);
        self.apply_font();
    }

    /// The setting's font changed (`AppDelegate::reload_settings`, after the
    /// delta was updated by [`TerminalPane::zoom_after_reload`]): it is
    /// stored and applied.
    pub(crate) fn set_font(&self, font: &FontOptions) {
        self.ivars().font.replace(font.clone());
        // The view is given the family too (its colours follow `set_theme`), and with it the
        // family the grid opens when none is set.
        if let Some(session) = self.session() {
            session.set_view_font(font.family.as_deref(), bt_gpu::app_default_family());
        }
        self.apply_font();
    }

    /// Gives the renderer the settings' font with this pane's temporary
    /// point-size delta; if the request changed the geometry is rebuilt
    /// ([`TerminalPane::refresh_geometry`]: atlas, grid, PTY size, font slot).
    ///
    /// Two gates, both needed: the caller's gate (delta, press) says something
    /// changed, `set_font` says whether the renderer already wants that font —
    /// a press at the limit or a save that writes the same point size as the
    /// delta does not rebuild the atlas.
    fn apply_font(&self) {
        let font = self.ivars().zoom.get().apply(&self.ivars().font.borrow());
        if self.ivars().renderer.set_font(&font) {
            self.refresh_geometry();
        }
        // The line of the wait follows the terminal's font.
        self.ivars()
            .wait_line
            .set_font(crate::wait_line::line_font(&font), self.bounds());
        // A page of the kit is as large as the terminal's text, Bigger and Smaller with it.
        self.apply_page_zoom();
    }

    /// The page that is up is told how large it is drawn now ([`TerminalPane::page_zoom`]) and
    /// drawn again: after the terminal's text changed size, or the page said its own.
    fn apply_page_zoom(&self) {
        if let Some(page) = self.ivars().page_up.borrow().as_ref() {
            let zoom = self.page_zoom();
            page.fields.set_zoom(zoom);
            page.handle.page().set_zoom(zoom);
            if let Some(link) = self.link() {
                link.poke_page();
            }
        }
    }

    /// The page that is up says how many points larger than the terminal's its text is (negative:
    /// smaller): its own size, which the terminal's does not follow. Held to what a page can be
    /// drawn at ([`TerminalPane::page_zoom`]); said again, nothing is done.
    fn set_page_text_size(&self, points: i32) {
        let points = points.clamp(-PAGE_TEXT_SIZE_LIMIT, PAGE_TEXT_SIZE_LIMIT);
        if self.ivars().page_text_size.replace(points) != points {
            self.apply_page_zoom();
        }
    }

    /// What a frame of the page the pane drives brought that replies had asked of its fields (the
    /// texts and the keyboard, in the order asked), done by the pane's host
    /// ([`PageHost`], as the rest of what a page said is) now that the frame's fields exist
    /// (`PageFields::apply`, told before this). A page that went down meanwhile is not the pane's
    /// to do anything for ([`PageHost`] does each part only while the page is up).
    fn deliver_held(&self, painted: &mut bt_shell_common::native_view::Painted) {
        // While an agent's request is carried out, what the frame holds for the fields (a copy, the
        // keyboard) is told as the rest of what the page says is: held back from the person's pane.
        if self.agent_active()
            && let Some(handle) = self.page_handle()
        {
            let session = self.agent_session();
            let mut host = PageHost(self);
            painted.deliver_held(&mut Held::new(&mut host, &session, &handle));
            return;
        }
        painted.deliver_held(&mut PageHost(self));
    }

    /// How much larger than its own size a page of the kit is drawn: as the terminal's text is
    /// to the kit's ([`bt_shell_common::native_view::Placement::zoom_for`]).
    fn page_zoom(&self) -> f32 {
        let font = self.ivars().zoom.get().apply(&self.ivars().font.borrow());
        page_text_zoom(font.size, self.ivars().page_text_size.get())
    }

    /// The fields of the page `handle` drives: made and moved as its outline says, the size of
    /// the terminal's text, and the page told how large it is drawn, how its boxes scroll here and
    /// whether the keyboard is in it (its editors' carets blink only there).
    fn page_fields(
        &self,
        handle: &PageHandle,
        theme: &bt_core::Theme,
        family: Option<String>,
        browsers: Option<Rc<crate::native_browser::PageBrowsers>>,
    ) -> Rc<crate::native_page::PageFields> {
        // A page is its own: what the one before it said of its text is not this one's.
        self.ivars().page_text_size.set(0);
        let zoom = self.page_zoom();
        let fields =
            crate::native_page::PageFields::new(self, *theme, family, zoom, handle.field_line());
        // What AppKit says first, then the page borrowed: nothing of the pane runs while it is.
        let (scrolling, active) = (
            self.page_scrolling(),
            self.is_active() && self.keyboard_here(),
        );
        {
            let mut page = handle.page();
            page.set_zoom(zoom);
            page.set_scrolling(scrolling);
            // The pane begins the system's drag of what an element carries ([`PageHost::carry`]);
            // a page told otherwise would hear the moves of one it cannot drag.
            page.set_carry(true);
        }
        handle.set_active(active);
        {
            // The page says where its fields are whenever it is laid out another way.
            let fields = Rc::clone(&fields);
            let pane = WeakId::new(self);
            handle.watch_outline(Box::new(move |outline| {
                fields.apply(outline);
                // The browsers are made and moved as the outline says, and told how large the
                // display is: the engine draws in device pixels.
                if let (Some(browsers), Some(pane)) = (&browsers, pane.load()) {
                    browsers.outline(outline, pane.display_scale());
                }
            }));
        }
        {
            // What replies asked of the fields a frame brought (a find bar opened, filled and
            // given the keyboard in one reply), told right after the outline that made them: the
            // pane is held weakly, the page's handle is held by the pane.
            let pane = WeakId::new(self);
            handle.watch_held(Box::new(move |painted| {
                if let Some(pane) = pane.load() {
                    pane.deliver_held(painted);
                }
            }));
        }
        {
            // A failure of the page's code, caught where it ran, takes the page down on a later
            // turn ([`Self::page_failed`]).
            let pane = WeakId::new(self);
            handle.watch_failure(Box::new(move |words| {
                if let Some(pane) = pane.load() {
                    pane.page_failed(words);
                }
            }));
        }
        // A development copy told to fail a program's view does it at the frame.
        if crate::dev_fault::armed() {
            let pane = WeakId::new(self);
            handle.watch_frame_start(Box::new(move || {
                if let Some(pane) = pane.load() {
                    crate::dev_fault::page_delivered(pane.view_program_name().as_deref());
                }
            }));
        }
        fields
    }

    /// Puts the view the page's fields stand in over the page, under the veil links are opened
    /// from.
    pub(crate) fn add_page_fields_host(&self, host: &crate::native_page::FieldsHost) {
        self.addSubview_positioned_relativeTo(
            host,
            NSWindowOrderingMode::Below,
            Some(&self.ivars().link_veil),
        );
    }

    /// A press and a release on the page at `at` (the pane's points from its top): what a screen
    /// reader's press on a button of it is.
    pub(crate) fn press_page_at(&self, at: bt_shell_common::native_view::Point) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        let button = bt_shell_common::native_view::Button::Left;
        // A press ends what an input method composes in an editor, as a click does.
        self.end_composition();
        // The press carries its modifiers (none: a screen reader's press is not held with a key), so
        // the page is caught up with the same.
        let held = bt_shell_common::native_view::Mods::default();
        handle.input(
            Input::Press {
                at,
                button,
                mods: held,
                count: 1,
            },
            held,
        );
        handle.input(
            Input::Release {
                at,
                button,
                mods: held,
            },
            held,
        );
        self.drain_page();
    }

    /// A screen reader chose the command `command` of the element `target` (an action it lists for
    /// it): the page is told it, as it is told a command from the menu. `false` where no page is up.
    pub(crate) fn page_command_on(
        &self,
        command: bt_shell_common::native_view::Id,
        target: bt_shell_common::native_view::Id,
    ) -> bool {
        let Some(handle) = self.page_handle() else {
            return false;
        };
        handle.page().command_on(command, target);
        self.drain_page();
        true
    }

    /// A screen reader or an agent asks for the element `target`, or the `index`th row (from 1) of
    /// the list, table or tree of that name, to be shown: the page scrolls it into view and moves
    /// its cursor there. `false` where no page is up.
    pub(crate) fn page_reveal(
        &self,
        target: bt_shell_common::native_view::Id,
        index: Option<u32>,
    ) -> bool {
        let Some(handle) = self.page_handle() else {
            return false;
        };
        handle.page().reveal(target, index);
        self.drain_page();
        true
    }

    /// What the screen reader is given of the pane while a page of the kit is up: the page's own
    /// elements and fields in the order it reads them, after the pane's other views but in place of the terminal's view, which the page covers. `None` while no page is up.
    pub(crate) fn page_accessibility(
        &self,
        below: Option<Retained<NSArray>>,
    ) -> Option<Retained<NSArray>> {
        let page = self.ivars().page_up.borrow();
        let page = page.as_ref()?;
        let elements = page.fields.elements();
        // Of the page's own, whatever it is and wherever it stands in a group, none is given twice,
        // and none the page shut out (a field behind a modal) is given at all.
        let owned = page.fields.owned();
        let terminal: &AnyObject = self.view();
        let mut children: Vec<Retained<AnyObject>> = below
            .map(|below| below.to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|child| {
                let child: &AnyObject = child;
                !std::ptr::eq(child, terminal)
                    && !owned.iter().any(|element| std::ptr::eq(child, &**element))
            })
            .collect();
        children.extend(elements);
        Some(NSArray::from_retained_slice(&children))
    }

    /// The innermost of the page's elements at `point` (on the screen) while a page is up: what a
    /// screen reader's hit test finds there, asked of the pane or of the terminal's view under it.
    pub(crate) fn page_element_at(&self, point: NSPoint) -> Option<Retained<AnyObject>> {
        let page = self.ivars().page_up.borrow();
        crate::native_page::element_at(&page.as_ref()?.fields.elements(), point)
    }

    /// What the group a screen reader is given of the pane is called while a page is up: the
    /// program and the view's title, as the header shows them. `None` with no page up, or a page
    /// whose program is not known.
    pub(crate) fn page_accessibility_name(&self) -> Option<String> {
        self.ivars().page_up.borrow().as_ref()?;
        self.ivars()
            .page_words
            .borrow()
            .as_ref()
            .and_then(pencere_view::Words::spoken)
    }

    /// The person clicked into the page's field named `field` (or the keyboard left the fields
    /// of itself): the page is told.
    pub(crate) fn page_field_focused(&self, field: Option<bt_shell_common::native_view::Id>) {
        if field.is_some() {
            // A field of the page took the keyboard: it is not a browser's.
            if let Some(browsers) = self.page_browsers() {
                browsers.give_keyboard(None);
            }
            // A person's click into a field is the keyboard coming to the pane as much as its
            // terminal taking it is.
            self.note_keyboard_came();
        }
        if let Some(handle) = self.page_handle() {
            handle.guard("the keyboard", || handle.page().focus(field));
            self.drain_page();
        }
    }

    /// `[remote]` changed — the `hosts` pattern list goes to the session; the
    /// active remote host's mark is re-resolved there. The tab's
    /// dot is the window's job (`TerminalWindow::set_host_marks`). The
    /// download keys are kept here for the next download.
    pub(crate) fn set_host_marks(&self, settings: &Settings) {
        if let Some(session) = self.ivars().session.get() {
            session.set_host_marks(&settings.remote_hosts);
        }
        self.ivars()
            .remote_files
            .replace(settings.remote_files.clone());
    }

    /// `[appearance] minimum_contrast` changed — to the session, which draws
    /// its next frame with it (no-op on the same value,
    /// `Session::set_minimum_contrast`).
    pub(crate) fn set_minimum_contrast(&self, ratio: f64) {
        if let Some(session) = self.ivars().session.get() {
            session.set_minimum_contrast(ratio);
        }
    }

    /// Terminal options changed — to the session, **in full**.
    pub(crate) fn set_terminal_options(&self, settings: &Settings) {
        if let Some(session) = self.ivars().session.get() {
            session.set_terminal_options(settings.terminal());
        }
    }

    /// Swaps the theme into the session (no-op on the same theme,
    /// `Session::set_theme`) and paints the search panel with it; if the panel
    /// is not born yet it is painted with the session's theme on the first ⌘F.
    /// In bateri the window paints the chrome and the tab bar around it
    /// (`TerminalWindow::set_theme`); a host paints its own.
    pub fn set_theme(&self, theme: Theme) {
        if let Some(session) = self.ivars().session.get() {
            session.set_theme(theme);
        }
        if let Some(host) = self.view_host() {
            host.paint(&theme);
        }
        if let Some(page) = self.ivars().page_up.borrow().as_ref() {
            page.fields.paint(&theme);
        }
        if let Some(bar) = self.ivars().search.get() {
            bar.paint(&theme, theme.is_dark());
        }
        if let Some(card) = self.ivars().upload_card.get() {
            card.paint(&theme);
        }
        paint_layer(&self.ivars().layer, &theme);
        self.ivars().dim.paint(&theme);
        self.ivars().wait_line.paint();
        self.ivars().link_veil.paint_with(&theme, LINK_VEIL_ALPHA);
        if let Some(wait) = self.ivars().program_wait.borrow().as_ref() {
            wait.paint(&theme);
        }
        self.paint_completion(&theme);
        self.ivars().card_frame.paint(&theme);
        self.ivars().link_label.0.paint(&theme);
        self.ivars().block_tip.paint(&theme);
        self.ivars().jump.paint(&theme);
    }

    /// Whether the pane shows the focus (its card's light, its footing).
    pub(crate) fn shows_focus(&self) -> bool {
        self.ivars().card_frame.focused()
    }

    /// What tells this pane's focus: the focused card stands nearer (its
    /// light and its footing, [`crate::card`]) and `veiled` shows the dim veil
    /// over an unfocused one (`[appearance] dim_unfocused_splits`); the line
    /// round the focused one is the container's (`SplitView::set_focus_frame`).
    /// The decision is the owner's (`TerminalTab::refresh_look`); it asks for
    /// no frame — both are AppKit's.
    pub(crate) fn set_focus_look(&self, focused: bool, veiled: bool) {
        self.ivars().card_frame.set_focused(focused);
        self.ivars().dim.setHidden(!veiled);
        // The program that opens files may have been installed since the page came.
        if focused && self.page_handle().is_some() {
            self.refresh_opens_files();
        }
    }

    /// The radii of the pane's bottom corners, in points: what the window's or the card's
    /// curve takes there ([`TerminalPane::set_corners`]).
    pub(crate) fn corners(&self) -> (f64, f64) {
        self.ivars().corners.get()
    }

    // ─── The connection of a terminal the server keeps ───────────────────
    //
    // A pane that shows a terminal kablo keeps on a server outlives the
    // connection to it: while the application's bridge is gone the pane shows
    // the terminal's last screen and waits. The word comes from the bridge's
    // state in the application (`hold_service`, `Backend::link_changed`) and
    // not from `ssh-hold`, which is never told — the holder lives on and the
    // pane's PTY with it.

    /// The bridge to the server of the terminal this pane shows went, or is
    /// back. A **passive** pane ([`PaneLink::is_passive`]) shows its last screen
    /// under a veil over the grid, with no caret, takes no keys but ⏎ and says
    /// in the dock's context row what is going on
    /// ([`bt_core::RemoteLink`]). All of it is CoreAnimation's or one change of
    /// the dock's text: the wait, the clock that tries again and the wake from
    /// sleep ask for no frame (zero frames while idle) — the change itself asks
    /// for one.
    pub fn set_connection(&self, link: PaneLink) {
        let before = self.ivars().connection.replace(link);
        if before == link {
            return;
        }
        if link.is_passive() && !before.is_passive() {
            self.owe_view();
        }
        self.ivars().link_veil.setHidden(!link.is_passive());
        self.place_link_veil();
        self.apply_connection();
        // The screen came back — from a picture or a replay — and not the stream that
        // drew it. Once per change, like everything above (`PaneLink::comes_back`): a
        // reconnection's failed attempts are no news.
        if before.comes_back(link) {
            // The server shell's mirror of its line is the one of the last event this
            // pane heard: the shell is asked to say it again. Not of a terminal another
            // computer had (it may have started a program in it since) and only when the
            // server itself says the shell is in front — what the session remembers of the
            // prompt is a picture from before the connection went, and the bytes are
            // keys to anything but a shell (bash and fish need nothing, their line is read
            // from the grid at every frame).
            if before != PaneLink::Taken
                && let Some(session) = self.session()
                && self
                    .host()
                    .kept_terminal(self.uuid())
                    .is_some_and(|shown| shown.shell_in_front())
            {
                session.refresh_dock();
            }
        }
        self.offer_owed_view();
    }

    /// The terminal is gone from under a view that is opening or open, or an offer that may not
    /// have reached its program: the messages are gone with it, and the program is owed its view
    /// when the terminal is back. The view stays up meanwhile, under the veil: a picture of a
    /// moment that has passed, like the grid.
    fn owe_view(&self) {
        let going = self
            .session()
            .and_then(|session| session.view_state())
            .is_some_and(|view| matches!(view, State::Opening | State::Open | State::Offered));
        if going && let Some(shown) = self.host().kept_terminal(self.uuid()) {
            self.ivars().view_owed.replace(Some(Resume {
                account: shown.account,
                terminal: shown.terminal.as_str().to_owned(),
            }));
        }
    }

    /// How the connection stands for this pane's terminal.
    pub(crate) fn connection(&self) -> PaneLink {
        self.ivars().connection.get()
    }

    /// Writes the connection's state where the dock and the caret read it. Also
    /// called when the remote state lands or changes
    /// ([`TerminalPane::remote_or_title_changed`]): the session drops the word
    /// with the remote session it belonged to, and a bridge's news may come
    /// before the probe that knows the session is remote.
    fn apply_connection(&self) {
        let Some(session) = self.session() else {
            return;
        };
        let link = self.ivars().connection.get();
        // A terminal that is not there is not written to, for a page and a module as it is
        // not for a key ([`TerminalPane::hold_input`]): their words are held at the lane
        // they take. The view is offered to the program again when the screen is back.
        session.set_view_held(link.is_passive());
        // Who took the terminal is the service's to say; the word and the name land together.
        let by = (link == PaneLink::Taken)
            .then(|| self.host().kept_terminal(self.uuid()))
            .flatten()
            .and_then(|shown| shown.taken_by);
        session.set_remote_link(
            match link {
                PaneLink::Reconnecting => Some(bt_core::RemoteLink::Reconnecting),
                PaneLink::NeedsLogin => Some(bt_core::RemoteLink::LoginNeeded),
                PaneLink::Taken => Some(bt_core::RemoteLink::Taken),
                PaneLink::Connecting | PaneLink::Live => None,
            },
            by.as_deref(),
        );
    }

    /// The veil's frame: the pane without the dock's context row, in the pane's own
    /// (unflipped) points. The row is the one thing that stays clear and keeps
    /// saying what is happening; everything above it is a picture of a moment that
    /// has passed — the grid and, on a server's terminal that has the dock, the line
    /// typed into its input row, which is why the frame stops at the context row
    /// ([`grid::veil_clear_rows`]) and not at the whole share the grid reserves for the
    /// dock ([`bt_gpu::dock_px`], what "Jump to latest" stands on).
    fn place_link_veil(&self) {
        let ivars = self.ivars();
        if ivars.link_veil.isHidden() {
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        let scale = window.backingScaleFactor();
        let dock = f64::from(bt_gpu::dock_px(
            grid::veil_clear_rows(ivars.dock_rows.get()),
            self.cell_metrics(scale),
        )) / scale;
        let bounds = self.bounds();
        let dock = dock.min(bounds.size.height);
        ivars.link_veil.setFrame(NSRect::new(
            NSPoint::new(bounds.origin.x, bounds.origin.y + dock),
            NSSize::new(bounds.size.width, bounds.size.height - dock),
        ));
    }

    /// A key, a paste or a press reached a pane: `true` when the pane takes it
    /// because its terminal is not there to be typed to. Nothing goes to the
    /// terminal (a line typed into the wait and sent when the connection comes
    /// back would run where nobody looks) and the system beeps — except ⏎, which
    /// is the one key the wait has: try now, or log in when the server wants a
    /// password nobody saved.
    pub(crate) fn hold_input(&self, enter: bool) -> bool {
        // The first connection's row holds the terminal too: it is the holder, waiting for the
        // row's answer (its keys are read before this, [`TerminalPane::setup_key`]).
        if self.setup_holds_input() {
            crate::sheets::beep();
            return true;
        }
        match on_wait(self.connection(), enter) {
            Wait::Pass => return false,
            Wait::LogIn => self.log_in_to_reconnect(),
            Wait::TryNow => self.host().retry_kept_terminal(self.uuid()),
            Wait::BringBack => self.host().bring_back_kept_terminal(self.uuid()),
            Wait::Beep => crate::sheets::beep(),
        }
        true
    }

    /// Makes the pane one of several cards, or the whole tab again: rounds and
    /// clips its layer and shows or hides the light on it ([`crate::card`]).
    /// The container calls it on every layout.
    pub(crate) fn set_card(&self, carded: bool) {
        let headed = self.ivars().headed.get();
        self.ivars().card_frame.set_carded(carded);
        // Under a header the card's light is the header's.
        if headed {
            self.ivars().card_frame.setAlphaValue(0.0);
        }
        self.round_corners();
    }

    /// The layer's corners as the card and the bottom corners say: a corner [`Self::place`] was
    /// given no radius stays square (where a split floating card's panes meet inside it).
    fn round_corners(&self) {
        let iv = self.ivars();
        let (left, right) = iv.corners.get();
        if let Some(layer) = self.layer() {
            card::round(
                &layer,
                iv.card_frame.carded(),
                iv.headed.get(),
                (left <= 0.0, right <= 0.0),
            );
        }
    }

    /// The grid's left and right margins, in points, as the pane's own metrics carry them
    /// (`CellMetrics::with_corners`): where its text starts and ends across. A header over the
    /// pane stands its mark on the first. `None` off a window.
    pub(crate) fn side_margins(&self) -> Option<(f64, f64)> {
        let scale = self.window()?.backingScaleFactor();
        let cell = self.cell_metrics(scale);
        Some((
            f64::from(cell.side_left_px()) / scale,
            f64::from(cell.side_right_px()) / scale,
        ))
    }

    /// The pane stands under a header or not: its top corners and its card's
    /// light go to the header. The container says so with every layout, before
    /// [`Self::set_card`].
    pub(crate) fn set_headed(&self, headed: bool) {
        self.ivars().headed.set(headed);
    }

    /// Tells the pane the radii, in points, of its bottom left and right
    /// corners — what the window's or the card's curve takes from the text:
    /// the grid, the dock and the pointer start further in beside a round
    /// corner (the rule is [`CellMetrics::with_corners`]'s). The container
    /// calls it on every layout, which the window repeats when full screen
    /// comes or goes; a value that is not a radius (NaN, negative, infinite)
    /// is a square corner and an absurdly large one is capped
    /// ([`CellMetrics::with_corners`]). The geometry is taken again when the
    /// value moves — and only then: a column count that moved would send the
    /// shell a `SIGWINCH`.
    pub fn set_corners(&self, left: f64, right: f64) {
        if self.take_corners(left, right) {
            self.refresh_geometry();
        }
    }

    /// Sets the corners and the frame together, for a container that moves a
    /// pane and rounds it in one layout: the frame's own notification takes
    /// the geometry once, with the new corners already in it, so the shell
    /// never gets the size of a pane that was never drawn (the old frame with
    /// the new corners). When the frame does not move there is no
    /// notification and the corners alone take the geometry again.
    pub(crate) fn place(&self, frame: NSRect, left: f64, right: f64) {
        let moved = self.take_corners(left, right);
        if moved {
            self.round_corners();
        }
        let same_frame = self.frame() == frame;
        self.setFrame(frame);
        if moved && same_frame {
            self.refresh_geometry();
        }
    }

    /// Stores the corners (a value that is not a radius is square) and says
    /// whether they moved; the geometry is the caller's to take.
    fn take_corners(&self, left: f64, right: f64) -> bool {
        let radius = |value: f64| {
            if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            }
        };
        let corners = (radius(left), radius(right));
        self.ivars().corners.replace(corners) != corners
    }

    /// The renderer's metrics at `scale` with this pane's corners applied:
    /// the **one** way the pane asks for them, so the grid's columns, the
    /// minimum size, the keyboard step and the jump button all read the same
    /// margins the drawing and the mouse do.
    fn cell_metrics(&self, scale: f64) -> CellMetrics {
        let (left, right) = self.ivars().corners.get();
        self.ivars()
            .renderer
            .cell_metrics(scale)
            .with_corners(left, right)
    }

    /// The pane size, in points, nearest to `size` at which the grid leaves
    /// nothing over ([`grid::fitted_size`], with the arithmetic's own inputs:
    /// this pane's cell, scroll bar form, top edge and dock) — what a window
    /// resizing a whole cell at a time asks of the pane that fills it. `None`
    /// off a window.
    pub(crate) fn fitted_size(&self, size: NSSize) -> Option<NSSize> {
        let scale = self.window()?.backingScaleFactor();
        let ivars = self.ivars();
        let cell = self.cell_metrics(scale);
        let reserve = ivars.scrollbar.get().reserve_px(cell);
        let top = bt_gpu::edge_reserve_px(ivars.content_edge.get(), cell);
        let (width, height) = grid::fitted_size(
            size.width * scale,
            size.height * scale,
            cell,
            self.reserved_dock_rows(),
            reserve,
            top,
        );
        Some(NSSize::new(width / scale, height / scale))
    }

    /// The dock rows the grid's arithmetic reserves: before
    /// [`TerminalPane::start`] the birth package's (the one `start` will
    /// set), so a size asked for before the shell exists is the size it will
    /// have — session restore checks the saved tree against the smallest
    /// pane, and a new window is fitted to its cells, before any shell starts.
    fn reserved_dock_rows(&self) -> u16 {
        self.ivars()
            .birth
            .borrow()
            .as_ref()
            .map_or(self.ivars().dock_rows.get(), birth_dock_rows)
    }

    /// The terminal of a pane that waits for its program ([`crate::program_wait`]) said
    /// something: when it has drawn anything the wait is over — a program that shows no view,
    /// or the line that says why the terminal could not be had. `true` when there is nothing to
    /// see yet and the next output is to ask again.
    fn probe_program_wait(&self) -> bool {
        // Not while the wait is for a view's first page: the page ends that one, and a terminal
        // that has drawn before the view (a shell's screen under it) says nothing about it.
        if self.ivars().program_wait.borrow().is_none() || self.ivars().page_wait.get() {
            return false;
        }
        if self.session().is_none_or(|session| session.shows_nothing()) {
            return true;
        }
        if self.end_program_wait() {
            // The terminal's own header from here on.
            self.host().program_changed(self.ivars().id);
        }
        false
    }

    /// There is something to see in a pane that waited for its program: the cover goes, and
    /// the header's words with it, which were the wait's. Once; a no-op in every other pane.
    /// `true` when the pane waited: its owner is to read the header again
    /// ([`PaneHost::program_changed`]) once what is there now has its own words, which a view
    /// that starts says itself.
    fn end_program_wait(&self) -> bool {
        let Some(wait) = self.ivars().program_wait.take() else {
            return false;
        };
        wait.end();
        self.ivars().wait_words.replace(None);
        self.ivars().page_wait.set(false);
        true
    }

    /// A view the pane draws itself has started and has no page yet: the pane waits for the
    /// first under the cover — the one it was born with, when it was opened for the program, or
    /// one put on now, in a pane the program was started in by hand or by a command. So what
    /// stands where the page will be is one sign, however the pane was opened, and never the
    /// kit's own line for a page that is starting. The header says the view's own words from
    /// here on, and the cover goes with the first page ([`TerminalPane::page_drew`]) or with
    /// the view ([`TerminalPane::view_gone`]).
    fn wait_for_page(&self) {
        let ivars = self.ivars();
        ivars.wait_words.replace(None);
        ivars.page_wait.set(true);
        if ivars.program_wait.borrow().is_some() {
            return;
        }
        let Some(session) = self.session() else {
            return;
        };
        let wait = ProgramWait::new(self.mtm(), &session.theme(), ivars.reduce_motion.get());
        wait.setFrame(self.bounds());
        self.addSubview_positioned_relativeTo(
            &wait,
            NSWindowOrderingMode::Below,
            Some(&ivars.link_veil),
        );
        ivars.program_wait.replace(Some(wait));
    }

    /// The page said something: when the pane waits for a view's first page and the module has
    /// handed it out, the wait is over.
    fn page_drew(&self) {
        if !self.ivars().page_wait.get() {
            return;
        }
        let handed = self
            .page_handle()
            .is_some_and(|handle| handle.page().root().is_some());
        if handed {
            self.end_program_wait();
        }
    }

    /// Whether the pane is a card now.
    pub(crate) fn is_card(&self) -> bool {
        self.ivars().card_frame.carded()
    }

    /// The card's frame, for the slide that fades it.
    pub(crate) fn frame_view(&self) -> &NSView {
        &self.ivars().card_frame
    }

    /// Shows the ⌘-hovered OSC 8 link's target in the bottom-left label, or
    /// hides it (`None`). The caller is `hyperlink`'s hover: only
    /// with ⌘ and only for an OSC 8 link — a plain-text link is its own target.
    /// The width is the text's, at most the pane's minus the margins; asks for
    /// no frame.
    /// The bottom-left label's text while it shows; `None` hidden.
    pub(crate) fn link_target_text(&self) -> Option<String> {
        let (label, text) = &self.ivars().link_label;
        (!label.isHidden()).then(|| text.stringValue().to_string())
    }

    pub(crate) fn set_link_target(&self, target: Option<&str>) {
        let (label, text) = &self.ivars().link_label;
        let Some(target) = target else {
            label.setHidden(true);
            return;
        };
        text.setStringValue(&NSString::from_str(target));
        let fit = text.fittingSize();
        let border = label.borderWidth();
        let room = self.bounds().size.width - 2.0 * (LINK_LABEL_MARGIN + LINK_LABEL_PAD_X + border);
        let width = fit.width.min(room).max(0.0);
        label.setFrameFromContentFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(width, fit.height),
        ));
        label.setFrameOrigin(NSPoint::new(LINK_LABEL_MARGIN, LINK_LABEL_MARGIN));
        label.setHidden(false);
    }

    /// The cursor's style and the dock's typing effects go to the link, not to
    /// the session: they change **how** we draw, not which frame we draw.
    /// The effects descend **raw**; the reduction for `snap` and Reduce Motion
    /// is in `bt-gpu` (`DisplayLink::set_glyph_fx`).
    pub(crate) fn set_cursor_motion(&self, settings: &Settings) {
        if let Some(link) = self.ivars().link.get() {
            link.set_cursor_motion(settings.cursor_motion);
            link.set_glyph_fx(settings.keypress, settings.erase);
            // A scene playing now is finished; the new kind plays at the next
            // shell's birth.
            link.set_dock_arrival(settings.dock_arrival);
        }
    }

    /// `[motion] scroll_bounce` changed: a page that is up is told how its boxes scroll now
    /// ([`TerminalPane::page_scrolling`]); one shown later reads it when it comes.
    pub(crate) fn set_scroll_bounce(&self, settings: &Settings) {
        let bounce = bounces(settings);
        if self.ivars().scroll_bounce.replace(bounce) == bounce {
            return;
        }
        if let Some(handle) = self.page_handle() {
            let scrolling = self.page_scrolling();
            handle.page().set_scrolling(scrolling);
            self.drain_page();
        }
    }

    /// A key was pressed in this pane: the dock's arrival, if it is still
    /// waiting or playing, ends at the dock's last state. Silent before the
    /// link is born.
    pub(crate) fn skip_arrival(&self) {
        if let Some(link) = self.link() {
            link.skip_arrival();
        }
    }

    /// Gives the link the cursor's values that descend from the settings.
    ///
    /// **Launch and save time go through the same code** and the reason is a
    /// class of defect: had the two lists been written
    /// separately they could drift — a key seeded only at launch would not
    /// apply at save time, a key only reloaded would stay at the default at
    /// launch. Both are silent: a key that descends halfway shows up in no
    /// gate.
    ///
    /// A single `Changes::caret` field, two calls: the destinations are
    /// separate (drawing numbers to `Frame`, the period to `bt_gpu::blink`)
    /// but both are the result of the same save — the precedent is the two
    /// keys of `Changes::motion`.
    ///
    /// It returns silently if there is no link: the launch call will give the
    /// same value anyway.
    pub(crate) fn apply_caret(&self, settings: &Settings) {
        let Some(link) = self.ivars().link.get() else {
            return;
        };
        link.set_caret_style(settings.caret);
        link.set_blink_interval(settings.blink_interval);
    }

    /// Gives the link Reduce Motion's **resolved** value
    /// (`AppDelegate::reduce_motion`). A no-op if the value did not change
    /// (`bt_gpu::DisplayLink::set_reduce_motion`); returns silently if there is no link.
    pub fn set_reduce_motion(&self, reduce: bool) {
        self.ivars().reduce_motion.set(reduce);
        self.ivars().wait_line.set_reduce_motion(reduce);
        if let Some(link) = self.ivars().link.get() {
            link.set_reduce_motion(reduce);
        }
        // A program's web view is told too: its `context` carries the person's setting.
        if let Some(session) = self.session() {
            session.set_view_reduce_motion(reduce);
        }
    }

    /// The person's language or time zone changed (`None` is not known): the program's view
    /// is told if it runs ([`bt_core::Session::set_view_locale`]; a value that did not change is
    /// nothing to tell). A pane opened later reads both when it opens
    /// ([`TerminalPane::view_options`]).
    pub(crate) fn set_locale(&self, locale: Option<String>, time_zone: Option<String>) {
        if let Some(session) = self.session() {
            session.set_view_locale(locale, time_zone);
        }
    }

    /// Gives the pane the scroll bar's **resolved** form
    /// (`AppDelegate::scrollbar_mode`). A no-op on the same form. A new one
    /// goes to the link, and when the always-up form comes or goes the grid
    /// is resized by the track through the one geometry path
    /// ([`TerminalPane::refresh_geometry`]: the PTY's size, the mouse's
    /// metrics and the link's, the dock's columns staying the window's).
    ///
    /// **The split's proportions are not touched**: no `equalize`, and the
    /// smallest pane's size ([`TerminalPane::min_size`]) does not grow by the
    /// track — a pane already at its narrowest gives the track's columns up
    /// from its text rather than having the user's layout reset when a mouse
    /// is plugged in.
    pub(crate) fn set_scrollbar_mode(&self, mode: ScrollbarMode) {
        let before = self.ivars().scrollbar.replace(mode);
        if before == mode {
            return;
        }
        if let Some(link) = self.ivars().link.get() {
            link.set_scrollbar_mode(mode);
        }
        // A page's bars are drawn as the pane's own is.
        if let Some(handle) = self.page_handle() {
            let scrolling = self.page_scrolling();
            handle.page().set_scrolling(scrolling);
            self.drain_page();
        }
        if before.reserves() != mode.reserves() {
            self.refresh_geometry();
        }
        self.refresh_marks_wanted();
    }

    /// Gives the pane what the content does at its top edge (`[appearance]
    /// content_edge`; `TerminalTab::set_content_edge` is the one caller).
    /// A no-op on the same mode. A new one goes to the link, and when the
    /// fade comes or goes ([`bt_gpu::edge_fades`]) the grid is resized
    /// through the one geometry path ([`TerminalPane::refresh_geometry`]) —
    /// **always**, not only when the row count changes: at a height where
    /// both modes give the same rows the PTY sees no new size, yet the grid
    /// moves by the fade and the caret must snap with it, which only the
    /// geometry refresh does. Between `line` and `cut` nothing moves here;
    /// the line is the container's (`SplitView::set_content_edge`).
    ///
    /// The split's proportions are not touched, for
    /// [`TerminalPane::set_scrollbar_mode`]'s reason: the smallest pane's
    /// size does not grow by the reserve ([`TerminalPane::min_size`]).
    pub(crate) fn set_content_edge(&self, edge: ContentEdge) {
        let before = self.ivars().content_edge.replace(edge);
        if before == edge {
            return;
        }
        if let Some(link) = self.ivars().link.get() {
            link.set_content_edge(edge);
        }
        if bt_gpu::edge_fades(before) != bt_gpu::edge_fades(edge) {
            self.refresh_geometry();
        }
    }

    /// Gives the view the scrolling's **resolved** mode
    /// (`AppDelegate::smooth_scroll`). To the view, not the link: the decision
    /// is made in the event's classification, in `scrollWheel:`, and the
    /// `false` arm is the very same as today's line path.
    pub(crate) fn set_smooth_scroll(&self, smooth: bool) {
        self.ivars().smooth_scroll.set(smooth);
        self.ivars().view.set_smooth_scroll(smooth);
    }

    /// The keyboard came to the terminal (`here`) or went to the search field
    /// — `BateriView`'s first-responder hooks supply it. The focus's
    /// second bit; the combination of the two bits is in `bt-gpu`
    /// (`DisplayLink::set_keyboard_in_terminal`). In a timed run it stays
    /// silent through [`TerminalPane::apply_focus`]'s gate.
    ///
    /// The keyboard's arrival also goes to the owner as a focus event
    /// ([`PaneHost::focused`]); its departure does not, because a keyboard
    /// moving to the search field stays in the same pane.
    pub(crate) fn keyboard_moved(&self, here: bool) {
        if self.ivars().run.is_some() {
            return;
        }
        if let Some(link) = self.ivars().link.get() {
            link.set_keyboard_in_terminal(here);
        }
        self.report_focus(self.is_active(), here);
        if here {
            self.note_keyboard_came();
            self.host().focused(self.ivars().id);
        }
        self.tell_page_active();
    }

    /// Tells the page up whether the keyboard is in it, in the person's window: an editor's caret
    /// is drawn, and blinks, only then. A frame shows it; the page is not drained here, since the
    /// keyboard moves while a reply of the page is being done ([`PageHost`]).
    fn tell_page_active(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        let active = self.is_active() && self.keyboard_here();
        handle.set_active(active);
        // The engine's focus follows the window's: a caret that blinks in a window that has no
        // keyboard is a lie.
        if let Some(browsers) = self.page_browsers() {
            browsers.set_active(active);
        }
        if handle.editors().focused().is_some()
            && let Some(link) = self.link()
        {
            link.poke_page();
        }
    }

    /// Tells the program in the terminal whether it has the keyboard
    /// ([`Session::set_focus`], heard only by one that asked): the pane's
    /// window is the user's (`window`) **and** the keyboard is in its terminal
    /// (`keyboard`) — the two bits the caret fills on, so a program hears focus
    /// exactly when the caret is solid. The keyboard in the search field is
    /// away from the program, as it is in another pane of the split.
    fn report_focus(&self, window: bool, keyboard: bool) {
        if let Some(session) = self.session() {
            session.set_focus(window && keyboard);
        }
    }

    /// The smallest pane's size, in points: a pane whose grid
    /// is exactly [`MIN_PANE_COLS`] × [`MIN_PANE_ROWS`] — the inverse of
    /// [`split_into_grid`] (left gutter + columns, dock reserve + rows)
    /// **without the scroll bar's always-up reserve**, on purpose: with it,
    /// a mouse plugged in would make saved and current split layouts not fit
    /// and reset the user's proportions, and the dividers at the limit would
    /// freeze. A pane at its narrowest gives the track's columns up from its
    /// text instead — splits too, in that form. The
    /// measure is this pane's cell and dock reserve: the point-size delta is
    /// per pane. The split's gate ([`TerminalPane::grid_fits`]) and the
    /// resizing's limit (`SplitView::resize`) come from here. `None` if not
    /// attached to a window.
    ///
    /// Before [`TerminalPane::start`] the dock reserve is the birth package's
    /// (the one `start` will set): session restore checks the saved tree
    /// against this limit before any shell starts.
    ///
    /// **Without the top edge's reserve** too ([`bt_gpu::edge_reserve_px`]),
    /// for the same reason as the scroll bar's: a larger limit would not fit
    /// split layouts saved before it and would reset them. Where the content
    /// fades at the top, the smallest pane can therefore have a row less than
    /// [`MIN_PANE_ROWS`]. **And without the grid's right side and foot**
    /// ([`CellMetrics::grid_inset`]), the same reason again: the smallest pane
    /// can have a column or two and a row less than the two constants.
    pub fn min_size(&self) -> Option<NSSize> {
        let scale = self.window()?.backingScaleFactor();
        let cell = self.cell_metrics(scale);
        let (cell_w, cell_h) = cell.cell_px();
        let dock_rows = self.reserved_dock_rows();
        let width =
            f64::from(cell.grid_inset().left) + f64::from(MIN_PANE_COLS) * f64::from(cell_w);
        let height = f64::from(bt_gpu::dock_px(dock_rows, cell))
            + f64::from(MIN_PANE_ROWS) * f64::from(cell_h);
        Some(NSSize::new(width / scale, height / scale))
    }

    /// A cell's size, in points — the step of keyboard resizing
    /// (`TerminalTab::resize_split`). `None` if not attached to a window.
    pub(crate) fn cell_size(&self) -> Option<NSSize> {
        let scale = self.window()?.backingScaleFactor();
        let (cell_w, cell_h) = self.cell_metrics(scale).cell_px();
        Some(NSSize::new(
            f64::from(cell_w) / scale,
            f64::from(cell_h) / scale,
        ))
    }

    /// Whether a pane of `size` (points) has a grid that passes the smallest
    /// pane limit — the split's gate. The new split inherits
    /// the cell and the dock reserve from this pane ([`TerminalPane::min_size`]).
    /// `false` if not attached to a window.
    pub(crate) fn grid_fits(&self, size: NSSize) -> bool {
        self.min_size()
            .is_some_and(|min| size.width >= min.width && size.height >= min.height)
    }

    /// The user is closing this pane: the terminal a server keeps for it ends
    /// with it ([`PaneHost::end_kept_terminal`]). Called by the paths that close
    /// a pane because the user asked to — and not by [`Self::begin_close`], which
    /// a quit uses too, where the terminals' fate is the quit table's.
    ///
    /// A pane the user chose to leave running ([`TerminalPane::leave_running`]) lets its
    /// terminal run on instead: this close is the one the choice was for, and spends it.
    pub(crate) fn end_kept_terminal(&self) {
        if self.ivars().leaving.take() {
            self.host().leave_kept_terminal(self.uuid());
        } else {
            self.host().end_kept_terminal(self.uuid());
        }
    }

    /// The user answered *Leave Running* to the question that closes this pane: the close
    /// that follows lets the terminal a server keeps for it run on. Only a pane that shows
    /// such a terminal takes the choice — a local shell closes as it does under *Close*.
    pub(crate) fn leave_running(&self) {
        self.ivars().leaving.set(self.shows_kept_terminal());
    }

    /// The job running in the foreground outside the shell.
    /// Idle if there is no session or the reader thread has finished: the
    /// shell is gone and `child_pid` may be stale, a stale pid is not asked.
    pub fn foreground(&self) -> Foreground {
        // A tool's process is bateri's own and holds no work: closing it asks nothing.
        if self.ivars().tool.is_some() {
            return Foreground::Idle;
        }
        // A pane that shows a terminal a server keeps: the job in front is the
        // server's, which the process table here cannot see (it shows the pipe).
        if let Some(kept) = self.host().kept_terminal(self.uuid()) {
            return kept_foreground(&kept);
        }
        let (Some(session), Some(&parent)) =
            (self.ivars().session.get(), self.ivars().shell_parent.get())
        else {
            return Foreground::Idle;
        };
        // No process yet: the terminal of the pane has not come.
        let Some(child) = session.child_pid() else {
            return Foreground::Idle;
        };
        if !session.reader_alive() {
            return Foreground::Idle;
        }
        jobs::foreground(parent, child, &SystemTable)
    }

    /// Whether the pane ends with its program: the terminal is the program's own, started in the
    /// shell's place with no shell before or after it, so that the pane goes whenever the program
    /// does — by its own quit (`:q`, ⌃C) as by a close. What the pane runs says so
    /// ([`ShellParent::NoShell`]: a click that opened a path here, `bateri split -- PROGRAM` here).
    ///
    /// Closing such a pane is quitting its program, the one thing the pane shows, so the close of
    /// that pane or its tab does not ask about it ([`crate::window::running_asks`]): the program is
    /// told that its terminal went away (`SIGHUP`), as any terminal program is when its window
    /// closes, and keeps its work its own way then (an editor's swap file or draft). A close of
    /// several tabs, and the quit, ask about it as about any program. A program with a shell
    /// behind it (`--keep-open`) is a job in front of that shell and is asked about.
    ///
    /// A pane that shows a terminal a server keeps is not read so, whatever runs there: a request
    /// that places it does not say whether its terminal runs a shell or a program, and a restored
    /// pane no longer knows the program it was opened for, so the same pane would ask or not by
    /// how it came. Its close asks while the server says a program is in front, and offers to
    /// leave it running.
    pub(crate) fn ends_with_its_program(&self) -> bool {
        self.ivars()
            .shell_parent
            .get()
            .is_some_and(|parent| !parent.has_shell())
    }

    /// The remote-session probe: takes the running command's
    /// generation, probes the foreground group and reports to the session if
    /// it found ssh/mosh. The return is two bits ([`RemoteProbeOutcome`]):
    /// **whether undecided** — if so the arm stays set and the next output
    /// probes again ([`RemoteProbe`]) — and whether the remote state changed
    /// (so the window title refreshes).
    ///
    /// The generation **before** the probe: `Session::set_remote` rejects the
    /// answer of a command that ended in between. No probe if the reader has
    /// finished ([`Self::foreground`]'s rule: a stale pid is not asked).
    pub(crate) fn probe_remote(&self) -> RemoteProbeOutcome {
        let settled = RemoteProbeOutcome::default();
        let (Some(session), Some(&parent)) =
            (self.ivars().session.get(), self.ivars().shell_parent.get())
        else {
            return settled;
        };
        if !session.reader_alive() {
            return settled;
        }
        let Some(command) = session.running_command() else {
            return settled;
        };
        let Some(child) = session.child_pid() else {
            return settled;
        };
        match jobs::remote(parent, child, &SystemTable) {
            Probe::Undecided => RemoteProbeOutcome {
                undecided: true,
                changed: false,
            },
            Probe::Local => settled,
            Probe::Remote(target) => {
                // A call bateri wrapped carries its nonce: kept for
                // the bootstrap's `up`, which may already be here.
                if let Some(nonce) = &target.nonce {
                    self.ivars().wrap_proof.borrow_mut().wrapped =
                        Some((command, nonce.clone(), target.argv.clone()));
                }
                let wrapped = target.nonce.is_some();
                // The line is per argument, with readable quoting;
                // `bt-core` does not write the rule a second time, it stores the string.
                let line = quote::command_line(&target.argv);
                let target = RemoteTarget {
                    host: target.host,
                    port: target.port,
                    kind: target.kind,
                    argv: target.argv,
                    line,
                };
                let changed = session.set_remote(command, Some(&target));
                if wrapped {
                    self.check_remote_up();
                }
                RemoteProbeOutcome {
                    undecided: false,
                    changed,
                }
            }
        }
    }

    /// Which program the pane runs now, as its tab's icon draws it: what the program said of
    /// itself (`app=` of `OSC 7501`), else — in a pane that shows a terminal a server keeps —
    /// what the server says is in front of it ([`Self::server_kind`]), else what the process
    /// table named, else what the command's line said — the shell when no command runs, the server
    /// in a remote session none of them knows ([`identity::decide`]). Read live from the
    /// sources, so a program that speaks up later is heard on the tab's next refresh; the
    /// readings that cost a screen walk or a syscall are the probe's ([`Self::probe_identity`])
    /// and kept. Remembers what it saw while a command runs, for [`Self::ended_kind`]. A leaf
    /// lock or two; no `Term`.
    pub(crate) fn program_kind(&self) -> Kind {
        self.decided(self.server_kind(), true)
    }

    /// What the pane runs **here**: [`Self::program_kind`] without the server's word. What a
    /// program on a server cannot do is what this Mac has — the clipboard ⌘V pastes an image
    /// from.
    pub(crate) fn local_program_kind(&self) -> Kind {
        // What the pane ran is [`Self::program_kind`]'s to remember: where the server has a
        // word the local reading is another kind than the pane's, and two writers would have
        // [`Self::ended_kind`] say one or the other by who looked last.
        self.decided(None, self.server_kind().is_none())
    }

    /// The icon of the program in front of the terminal a server keeps for this pane, by the
    /// name the server gave it ([`Shown::kind`]). `None` in a pane that is not a server pane
    /// (a plain `ssh` has no such word, and a pane that is not in a remote session does not
    /// listen to one: the gate is [`Self::server_target`]'s), while the server has not said,
    /// and for a name nothing here knows — the pane keeps the server's icon.
    fn server_kind(&self) -> Option<Kind> {
        self.server_target()?;
        self.host().kept_terminal(self.uuid())?.kind()
    }

    /// The program in front of the terminal the pane shows is another one as far as the icon
    /// tells (`Backend::program_changed`): the tab reads the pane's kind again. The server's
    /// word is the news, so there is no probe to run.
    pub fn server_program_changed(&self) {
        self.sync_server_shell();
        self.host().program_changed(self.ivars().id);
        self.offer_owed_view();
        self.check_view_hold();
    }

    /// What the relay of the terminal the pane shows kept of the program's status records when the
    /// pane began to show it (`Backend::records_kept`): the session takes them when it has read no
    /// report of its own, and the tab's ring and the side column's line read them from there.
    pub fn seed_program_status(&self, records: &[StatusRecord], now: u64) {
        if self
            .session()
            .is_some_and(|session| session.seed_program_status(records, now))
        {
            self.host().activity_changed(self.ivars().id);
        }
    }

    /// Tells the session the shell at the server's prompt, which its title says (`zsh rasp`): the
    /// server's word about what is in front of the terminal it keeps for this pane. A program
    /// there names itself and a plain `ssh` has no such word: the title is the server's name alone.
    fn sync_server_shell(&self) {
        let Some(session) = self.session() else {
            return;
        };
        let shell = self
            .server_target()
            .and_then(|_| self.host().kept_terminal(self.uuid()))
            .and_then(|shown| shown.program)
            .filter(|name| program::is_shell_name(name))
            .map(|name| name.trim_start_matches('-').to_owned());
        if session.set_server_shell(shell) {
            self.host().title_changed(self.ivars().id);
        }
    }

    /// The decision over the sources with `server` as the server's word; `remember` writes it to
    /// the memo of what ran ([`Self::ended_kind`]).
    fn decided(&self, server: Option<Kind>, remember: bool) -> Kind {
        let Some(session) = self.session() else {
            return Kind::Shell;
        };
        let Some(running) = session.running_command() else {
            return Kind::Shell;
        };
        let memo = self.ivars().program_memo.get();
        let app = session
            .program_app()
            .as_deref()
            .and_then(identity::from_app);
        let command = session
            .last_command()
            .filter(|command| command.phase == CommandPhase::Running)
            .map(|command| command.id);
        let line = command
            .and_then(|id| memo.line.filter(|(seen, _)| *seen == id))
            .and_then(|(_, kind)| kind);
        let group = memo
            .group
            .filter(|(generation, _)| *generation == running)
            .map(|(_, kind)| kind);
        let remote = session.remote_line().is_some();
        let kind = identity::decide(app, server, group, line, remote);
        if remember
            && let Some(id) = command
            && memo.ran != Some((id, kind))
        {
            self.ivars().program_memo.set(ProgramMemo {
                ran: Some((id, kind)),
                ..memo
            });
        }
        kind
    }

    /// The program of the command that just ended, for the tab to keep showing: by the time the
    /// end is noticed the pane is at its prompt and [`Self::program_kind`] says shell. What
    /// [`Self::program_kind`] last saw while a command ran, if that was during the newest command
    /// (the one that ended); the shell for one that came and went before anyone looked.
    pub(crate) fn ended_kind(&self) -> Kind {
        let Some(session) = self.session() else {
            return Kind::Shell;
        };
        let newest = session.last_command().map(|command| command.id);
        kind_of_end(self.ivars().program_memo.get().ran, newest)
    }

    /// The identity probe: reads what [`Self::program_kind`] cannot cheaply — the newest command's
    /// line, off the screen, once per command, and the foreground group's processes — and keeps
    /// it. `undecided` while nothing names the program (the shell itself still holds the
    /// terminal, the command has not executed, the group is a helper nobody knows) and the line
    /// has not either: the next burst of output looks again; `changed` when the kind is another.
    /// A remote session has no table to read (the process table shows only the local `ssh`) and
    /// is settled by the line alone. Main thread, syscalls only.
    pub(crate) fn probe_identity(&self) -> RemoteProbeOutcome {
        let settled = RemoteProbeOutcome::default();
        let (Some(session), Some(&parent)) =
            (self.ivars().session.get(), self.ivars().shell_parent.get())
        else {
            return settled;
        };
        if !session.reader_alive() {
            return settled;
        }
        let Some(running) = session.running_command() else {
            return settled;
        };
        // A terminal whose pid is still to come (one found again, before its relay or the list
        // says it) is looked at again with the next output; one that will have none is not.
        let Some(child) = session.child_pid() else {
            return RemoteProbeOutcome {
                undecided: !session.child_settled(),
                changed: false,
            };
        };
        let before = self.program_kind();
        let mut memo = self.ivars().program_memo.get();
        if let Some(command) = session
            .last_command()
            .filter(|command| command.phase == CommandPhase::Running)
            && memo.line.map(|(id, _)| id) != Some(command.id)
        {
            let kind = session
                .command_line(command.id)
                .as_deref()
                .and_then(identity::from_line);
            memo.line = Some((command.id, kind));
        }
        let mut undecided = false;
        if session.remote_line().is_none()
            && memo.group.map(|(generation, _)| generation) != Some(running)
        {
            let named = memo.line.and_then(|(_, kind)| kind);
            let (group, wait) = after_table(identity::find(parent, child, &SystemTable), named);
            memo.group = group.map(|kind| (running, kind)).or(memo.group);
            let looks = memo
                .looks
                .filter(|(generation, _)| *generation == running)
                .map_or(0, |(_, looks)| looks)
                .saturating_add(1);
            memo.looks = Some((running, looks));
            undecided = keep_looking(wait, looks);
        }
        self.ivars().program_memo.set(memo);
        RemoteProbeOutcome {
            undecided,
            changed: self.program_kind() != before,
        }
    }

    /// The program probe: whether the running command's program reads the
    /// keyboard itself — `true` while there is no answer yet (the arm stays
    /// set, the next output edge looks again). Asked only while a job outside
    /// the shell's own group holds the terminal
    /// ([`jobs::job_in_foreground`]): the shell's own raw moments (ZLE, a
    /// builtin `read -k`, `exec fish`) are not a program. Raw modes mark the
    /// generation ([`bt_core::Session::note_raw`]) and settle the arm; no
    /// command, or a reader that has finished, settles it too — the next `C`
    /// arms again. Main thread, syscalls only: the group, `tcgetattr` and
    /// the group's process table ([`program::find`]).
    ///
    /// **Not on sudo's modes** ([`program::Found`]): while sudo holds the
    /// terminal its raw modes are its own — its password prompt with
    /// `pwfeedback`, its relay of the terminal it opened for the command
    /// with `use_pty` — and marking would keep the band down for a whole
    /// `sudo make install`. The command it runs answers instead: none yet is
    /// no answer (the prompt — at most an ask per keystroke), one no bar
    /// knows settles the arm **unmarked**, so the build's output asks
    /// nothing more.
    ///
    /// **Not on the alternate screen**: a full-screen program (vim from `git
    /// rebase -i`, `less`) is raw too, but the dock is already lifted for it,
    /// and marking would keep the band hidden for the rest of the command
    /// after it exits — over a build's output. No answer there; the arm
    /// stays and the next output after the program looks again.
    ///
    /// **Cheapest first**: an output-heavy command that never goes raw (a
    /// build, `tail -f`) is asked once per delay while it prints, so the
    /// atomic read and the one `tcgetattr` come before the process table.
    ///
    /// **The program is known before the mark** ([`Self::show_program`]): the
    /// arm drops with the mark, so a bar is written once per command.
    pub(crate) fn probe_program(&self) -> bool {
        let (Some(session), Some(&parent)) =
            (self.ivars().session.get(), self.ivars().shell_parent.get())
        else {
            return false;
        };
        // A terminal whose pid is still to come (one found again, before its relay or the list
        // says it) is looked at again with the next output; one that will have none is not.
        let Some(child) = session.child_pid() else {
            return !session.child_settled();
        };
        if !session.reader_alive() || session.running_command().is_none() {
            return false;
        }
        if session.alt_screen()
            || !session
                .tty_modes(jobs::tty_modes)
                .is_some_and(TtyModes::raw)
            || !jobs::job_in_foreground(parent, child, &SystemTable)
        {
            return true;
        }
        let home = crate::child::home();
        let program = match program::find(parent, child, &SystemTable, home.as_deref()) {
            program::Found::Waiting => return true,
            program::Found::Elevated => return false,
            program::Found::Unknown => None,
            program::Found::Program(program) => Some(*program),
        };
        let Some(command) = session.note_raw(jobs::tty_modes) else {
            return true;
        };
        if let Some(program) = program {
            self.show_program(session, command, program);
        }
        false
    }

    /// The marked program's guide bar ([`program::find`]): written at once
    /// with what the process table says (main thread, system calls only —
    /// the group's members and their exec records in the probe, the
    /// program's start time here), then by a background job on a thread of
    /// its own: completed with the interpreter's `--version` (killed past
    /// its timeout), a
    /// venv's `pyvenv.cfg` and a kubectl session's context from its
    /// kubeconfig ([`program::details`]), and taken away when the
    /// program exits ([`program::wait_for_exit`]) — the command can go on
    /// without it (`python3; make`). Each answer comes back on the main
    /// queue, finds the pane by its id and is written for the **same
    /// generation**: a command that ended in between rejects it
    /// ([`bt_core::Session::set_program`]). Only a recognized program gets
    /// here; an unrecognized one writes nothing — no band. A timed run never
    /// gets here: its probe is never armed ([`ShellWake::command_started`]'s
    /// gate).
    fn show_program(&self, session: &Session, command: u64, found: program::Program) {
        session.set_program(command, Some(&found.bar(None)));
        let start = jobs::start_time(found.pid);
        let (id, lookup) = (self.ivars().id, self.ivars().lookup);
        let post = move |bar: Option<ProgramBar>| {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id)
                    && let Some(session) = pane.session()
                {
                    session.set_program(command, bar.as_ref());
                }
            });
        };
        // No thread, no details: the bar stays with what was known.
        let _ = std::thread::Builder::new()
            .name("program details".into())
            .spawn(move || {
                let details = program::details(&found);
                post(Some(found.bar(Some(&details))));
                program::wait_for_exit(found.pid, start);
                post(None);
            });
    }

    /// The bootstrap's proof. **First**, whatever the probe says,
    /// the `up`'s nonce is marked seen ([`bt_shell_common::ssh_wrap::mark_up`],
    /// a file created on a thread of its own, no `ssh -G`): the local `ssh`
    /// function's fallback asks for its own nonce before anything else, so a
    /// session that ends at once or a slow `ssh -G` cannot have a server with
    /// a shell branded `plain`. A forged `up`
    /// (a remote program printing one) can only name a nonce it cannot know —
    /// at worst a fallback that does not happen, the safe direction.
    ///
    /// Then, when the session's last `up`
    /// ([`bt_core::Session::remote_up`]) and the wrapped `ssh` the probe found
    /// ([`WrapProof`]) are of the same command generation and carry the same
    /// nonce, the server is recorded as `posix` — once per generation, on a
    /// thread of its own: `ssh -G` (the server's key, `ssh_wrap::record_posix`) and
    /// the state file's lock must not hold the main thread. Called from both
    /// ends ([`Wake::remote_up`], [`Self::probe_remote`]); a mismatch, a call
    /// bateri did not wrap or a timed run records nothing.
    pub(crate) fn check_remote_up(&self) {
        if self.ivars().run.is_some() {
            return;
        }
        let Some((generation, seen)) = self.session().and_then(|session| session.remote_up())
        else {
            return;
        };
        self.mark_up(generation, &seen);
        let argv = {
            let mut proof = self.ivars().wrap_proof.borrow_mut();
            let Some((command, nonce, argv)) = proof.wrapped.as_ref() else {
                return;
            };
            if *command != generation || *nonce != seen {
                return;
            }
            if proof.recorded == Some(generation) {
                return;
            }
            let argv = argv.clone();
            proof.recorded = Some(generation);
            argv
        };
        // A write that fails (the state file's lock past its patience, a
        // full disk) is tried again a few times on the thread: nothing else
        // asks again for this generation, and a missing `posix` row is the
        // wrong direction for the plain-ssh fallback.
        let spawned = std::thread::Builder::new()
            .name("remote posix".into())
            .spawn(move || {
                let Some(home) = crate::child::home() else {
                    return;
                };
                let path = crate::remote_hosts_path(&home);
                for _ in 0..POSIX_ATTEMPTS {
                    if bt_shell_common::ssh_wrap::record_posix(
                        &crate::ssh_route::SystemSsh,
                        &argv,
                        &path,
                    )
                    .is_ok()
                    {
                        return;
                    }
                }
            });
        // No thread, no write: the next `up` or probe of this generation may try.
        if spawned.is_err() {
            self.ivars().wrap_proof.borrow_mut().recorded = None;
        }
    }

    /// The user typed into the remote session after its login
    /// ([`Wake::remote_typed`]): when the session is the wrapped `ssh` the probe
    /// found ([`WrapProof`], same generation), its attempt is marked used
    /// ([`bt_shell_common::ssh_wrap::mark_used`], a file on a thread of its
    /// own) — the local `ssh` function's fallback then reruns nothing and
    /// brands nothing `plain`: a session the user worked in (a `ForceCommand`
    /// CLI that ignored our command) was theirs, and its `exit` must not
    /// connect them again. Once per generation; a timed run marks nothing.
    pub(crate) fn check_remote_typed(&self) {
        if self.ivars().run.is_some() {
            return;
        }
        let Some(generation) = self.session().and_then(|session| session.remote_typed()) else {
            return;
        };
        let nonce = {
            let mut proof = self.ivars().wrap_proof.borrow_mut();
            let Some((command, nonce, _)) = proof.wrapped.as_ref() else {
                return;
            };
            if *command != generation || proof.used == Some(generation) {
                return;
            }
            let nonce = nonce.clone();
            proof.used = Some(generation);
            nonce
        };
        let spawned = std::thread::Builder::new()
            .name("remote used".into())
            .spawn(move || {
                if let Some(home) = crate::child::home() {
                    let path = crate::remote_hosts_path(&home);
                    for _ in 0..POSIX_ATTEMPTS {
                        if bt_shell_common::ssh_wrap::mark_used(&path, &nonce).is_ok() {
                            return;
                        }
                    }
                }
            });
        if spawned.is_err() {
            self.ivars().wrap_proof.borrow_mut().used = None;
        }
    }

    /// [`Self::check_remote_up`]'s first half: marks `seen` once per arrival.
    fn mark_up(&self, generation: u64, seen: &str) {
        let arrival = Some((generation, seen.to_owned()));
        {
            let mut proof = self.ivars().wrap_proof.borrow_mut();
            if proof.marked == arrival {
                return;
            }
            proof.marked.clone_from(&arrival);
        }
        let nonce = seen.to_owned();
        let spawned = std::thread::Builder::new()
            .name("remote up".into())
            .spawn(move || {
                if let Some(home) = crate::child::home() {
                    let path = crate::remote_hosts_path(&home);
                    for _ in 0..POSIX_ATTEMPTS {
                        if bt_shell_common::ssh_wrap::mark_up(&path, &nonce).is_ok() {
                            return;
                        }
                    }
                }
            });
        if spawned.is_err() {
            self.ivars().wrap_proof.borrow_mut().marked = None;
        }
    }

    /// The pane leaves the screen (its tab is not the one shown): focus off,
    /// and what floats over it or follows the pointer goes, since nothing
    /// would close it while hidden — the popovers, the ⌘-hovered link, the
    /// scroll bar's hover and the upload buttons' hover. The tab's whole
    /// leaving ([`crate::tab::TerminalTab::leave_screen`]) and a pane that
    /// moves into a tab that is not shown both come here.
    pub fn leave_screen(&self) {
        self.apply_focus(false);
        self.drop_completion();
        self.close_server_card();
        self.close_upload_list();
        self.unhover_footer();
        self.view().clear_link();
        self.view().release_scrollbar_hover();
    }

    /// The focus changed — forwards it to `bt-gpu` and to the program in the
    /// terminal ([`Self::report_focus`]).
    ///
    /// **Never called in a hermetic run** and the gate is here, not in
    /// `bt-gpu`'s default: `DisplayLink`'s `focused` is born `true` anyway but
    /// that alone is not enough — a Spotlight opening during `make smoke`
    /// produces `windowDidResignKey:`, which asks for a frame, and the gate
    /// would be green on one machine and red on another. The precedent is
    /// `app::resolve_reduce_motion` looking at `Inputs`.
    ///
    /// It returns silently if there is no link: the key event can also fire
    /// before `start_session` and in that state the default (`true`) is
    /// already right.
    pub(crate) fn apply_focus(&self, focused: bool) {
        // The gate looks at the `run` **flag**, not `inputs()`: `inputs()`
        // resolves `child::home()` as an argument (may go as far as the passwd
        // record) and focus changes on every application switch. The flag's
        // copy is therefore in the pane itself: no need to reach the
        // application delegate either.
        if self.ivars().run.is_some() {
            return;
        }
        if focused {
            self.keep_keyboard_in_view();
        }
        if let Some(link) = self.ivars().link.get() {
            link.set_focused(focused);
        }
        self.report_focus(focused, self.keyboard_here());
        self.tell_page_active();
    }

    /// The keyboard is in the terminal that a program's view covers: it goes to the view. The
    /// terminal under a view is nobody's to type in, and something other than [`Self::focus`]
    /// left it there — the window gave it to the pane's terminal before its view started (a
    /// restored window's first responder, a tab shown again) — which is what a view started again
    /// after a restart found: a pane that is the user's and has its keyboard in the covered
    /// terminal has it in the view from the moment it is the user's.
    fn keep_keyboard_in_view(&self) {
        if self.shows_view() && self.view().is_first_responder() {
            self.focus();
        }
    }

    /// The pane's share of the closing sequence — **starts, does not wait**.
    /// Its callers are the tab's `begin_close` — the window's closing
    /// (`windowWillClose:`, the handle drops) and the application's closing
    /// (`AppDelegate::shutdown`, all handles waited on until a single
    /// deadline) — and a single pane's closing (`TerminalTab::close_pane`,
    /// the handle drops; if the split could not be born, `add_pane`'s rollback).
    ///
    /// The order is required: the upload queue is released first
    /// (processes are killed and the half file is deleted; there is no dock
    /// left to show the result), **then** the rhythm, the `Waker` and
    /// `SIGHUP` — in the reverse order the cancellation would go after the
    /// shell's `SIGHUP`.
    ///
    /// 0. Count the pane as closed ([`PaneIvars::closed`]) and remove the frame
    ///    observer: while its tab or window closes AppKit can re-lay-out the content
    ///    and if the observer stayed the dying session would receive a resize
    ///    (and a `Msg::Resize` that cannot be written to a dropped reader).
    /// 1. Cut the rhythm (`DisplayLink::stop`): the link stops, leaves the
    ///    run loop and the wake gate closes. No new frame is asked after this.
    /// 2. **Detach** the `Waker` from `ShellWake` and drop it here, on the
    ///    main thread ([`ShellWake::detach`]): `ShellWake`'s last copy can
    ///    drop on the reader or the `"PTY teardown"` thread and must not carry a `Waker` there.
    /// 3. Start the session's closing (`Session::begin_shutdown`: `SIGHUP` +
    ///    the reader thread's finish in the background).
    ///
    /// `DisplayLink` is now **droppable** and drops on the main thread with
    /// the pane object: after detaching, the last `Waker` copy is either in
    /// this object or in Metal's completion block; the second throws a
    /// synchronous job at the main queue but the main thread is not waiting
    /// at that time — the window's closing does not wait, and ⌘Q keeps the
    /// windows in the list until the wait ends.
    ///
    /// Idempotent: the second call returns [`Closing::AlreadyDone`] (`stop` is
    /// latched, `detach` is `take`, `begin_shutdown` is an `Option`, removing
    /// the observer is a no-op if unregistered). `None` if the session was
    /// never born — there is nothing to close.
    /// The pane closes: its shell is told to end and nothing waits for it —
    /// what a host does with a pane it no longer shows.
    pub fn close(&self) {
        drop(self.begin_close());
    }

    pub(crate) fn begin_close(&self) -> Option<Closing> {
        self.quiesce();
        let session = self.ivars().session.get()?;
        Some(match session.begin_shutdown() {
            Some(handle) => Closing::Started(handle),
            None => Closing::AlreadyDone,
        })
    }

    /// The pane's side of closing, the session aside; it tells the ssh registry this
    /// pane's remote session ended. Idempotent.
    fn quiesce(&self) {
        // First: a job's thread waiting at the password sheet holds the helper's
        // worker too — dropping the sender answers it, then `close` is served.
        self.close_password();
        // The list goes while the shell can still be told.
        self.drop_completion();
        // The view goes with the pane: what it vibrates and plays ends.
        self.end_feel();
        // The questions a background tab parked go the way an open sheet
        // goes: answered `Cancel`, each asker clearing its own gate — while
        // the pane can still be found by its blocks.
        crate::sheets::answer_parked(self);
        self.abandon_uploads();
        // Finder's pending promises fail now (cancelled), not with the last reference.
        self.finder_abandon();
        // The helper's ssh goes now, not when the last reference drops.
        self.remote_helper().borrow_mut().close();
        // A remote session closing with the pane is one less session to the
        // host: our master ends with the last one.
        if self.ivars().ssh_session.take().is_some()
            && let Some(masters) = self.ivars().masters.as_deref()
        {
            masters.session_ended(self.id());
        }
        // The server card and its Esc monitor go with the pane (the upload
        // list's goes in `abandon_uploads`).
        self.close_server_card();
        self.set_corner_card(None);
        self.host().view_notice_forgotten(self.id());
        self.stop_stats();
        // A forward tunnel of ours goes with the pane.
        self.end_remote_ports();
        // A program's view goes with the pane (no teardown to ask: its program
        // is hung up on next, or left running, and meets a pane with no view).
        self.drop_view();
        // An inspector no longer looks at what it did, and the ones that look at this pane
        // go with it.
        let looked_at = self.inspected();
        if let Some(mut inspecting) = self.ivars().inspector.take() {
            // The page it looked at is let go of, and no box is left over it.
            inspecting.responder.end();
        }
        crate::inspector::unwatch(self.id());
        if let Some(looked_at) = looked_at.and_then(|id| crate::embed::pane(self.mtm(), id)) {
            looked_at.sync_frame_watch();
        }
        crate::inspector::target_closing(self.mtm(), self.id());
        self.ivars().closed.set(true);
        // SAFETY: the observer is this object, registered in `observe_frame`;
        // a no-op if it is not registered.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self) };
        if let Some(link) = self.ivars().link.get() {
            link.stop();
        }
        drop(self.ivars().wake.detach());
    }

    /// Pane geometry or font moved: match the layer, update the grid, ask for
    /// a frame. A font change that lands on the same grid is redrawn too:
    /// `DisplayLink::resize` asks for the frame unconditionally and asking for
    /// a frame also sets the damage flag.
    ///
    /// The mouse inputs are refreshed here too: the view sits in
    /// `PaneIvars.view` as a `Retained<BateriView>` and goes with the pane
    /// object. If the pane is not attached to a window there is no scale and
    /// nothing is done ([`TerminalPane::sync_geometry`]).
    ///
    /// **A page of the kit is asked for a frame when the surface changed size**, the pacer's,
    /// as the terminal's is. It is not drawn here, inside the resize: a frame presented with the
    /// layer's new bounds is seen before AppKit has put the page's fields in their new place,
    /// and after a jump in size (a split, full screen) they stood off their boxes. The layer
    /// keeps the old picture pinned to its top-left corner meanwhile ([`pin_picture`]).
    pub(crate) fn refresh_geometry(&self) {
        // The view's container is the pane, not the grid: told on its own.
        self.sync_view_size();
        let before = self.ivars().surface.size();
        let Some(grid) = self.sync_geometry() else {
            return;
        };
        let resized = self.ivars().surface.size() != before;
        self.ivars()
            .view
            .set_metrics(grid, self.ivars().dock_rows.get());
        if let Some(link) = self.ivars().link.get() {
            link.resize(
                grid.cols,
                grid.rows,
                grid.cell,
                self.ivars().dock_rows.get(),
                grid.dock_cols,
                grid.context,
            );
            if resized && link.shows_page() {
                link.poke_page();
            }
        }
        // The page's fields stand where its last outline says, in the pane's new height (one
        // the resize did not change is not told again).
        let fields = self
            .ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| Rc::clone(&page.fields));
        if let Some(fields) = fields {
            fields.place_again();
        }
        // "Jump to latest" stands on the reserves that just moved.
        self.refresh_jump();
        // An open list stands by a line that moved with them.
        self.completion_moved();
        // So does the veil over a grid that waits for its connection.
        self.place_link_veil();
        // The cursor's bar is as thick as the font's rule is at this scale: the page is told it.
        self.refresh_terminal_look();
    }

    /// Matches the layer's drawable size to the view's backing geometry **and**
    /// returns the grid size — the name says both because the caller needs
    /// both and deriving the size without writing the dimensions would give a
    /// wrong result. The scale is read from a single source and the pixel size
    /// is multiplied from it; if `drawableSize` and `contentsScale` diverge
    /// there is blur.
    ///
    /// **The scale's two gates** (`Surface::set_size`, `Renderer::cell_metrics`;
    /// a long-standing debt) are not merged: this function is the only caller of the
    /// two, the scale is read once here and goes to both from the same local;
    /// the font setting does not touch the scale.
    ///
    /// The font slot is written here too, at the end: the only path that
    /// (re)builds the atlas is `cell_metrics` and the font notice is current
    /// only after it. Even if a screen change rebuilds the atlas the family is
    /// the same, the slot does not move.
    ///
    /// The scale is from the pane's **window** (`NSView::window`); `None` if the
    /// pane is not attached to a window — an invented scale would build the atlas wrong.
    fn sync_geometry(&self) -> Option<Grid> {
        let scale = self.window()?.backingScaleFactor();
        // The terminal view, not the pane: the two are the same size today but
        // the surface drawn is this view's layer and the size must be its.
        let view = &self.ivars().view;
        let bounds = view.bounds().size;
        let (width_px, height_px) = (bounds.width * scale, bounds.height * scale);
        // The scale is the layer owner's; the pixel size is the surface's
        // configuration.
        self.ivars().layer.setContentsScale(scale);
        // Before the new bounds are committed: how the picture of the old size is fitted into
        // them, by whether a page is up; in a window now, so which way is up on screen is known
        // ([`pin_picture`]).
        pin_picture(&self.ivars().layer, self.page_is_up());
        self.ivars().surface.set_size(width_px, height_px);

        // The cell size comes from `bt-atlas`'s font metrics through `bt-gpu`
        // and the multiplication by the scale is there too. There is **no**
        // second rounding rule here: the old `.round()` block was deleted on
        // purpose. Had two rules sat side by side, which one wins would depend
        // on call order and the symptom, a one-pixel cell shift, would be silent.
        let renderer = &self.ivars().renderer;
        let cell = self.cell_metrics(scale);
        self.host().post_notices(
            self.ivars().id,
            Source::Font,
            font_messages(renderer.font_notices()),
        );
        // The scroll bar's reserve: a function of its form alone
        // ([`ScrollbarMode::reserve_px`]), so neither the alternate screen
        // nor the history moves the grid.
        let reserve = self.ivars().scrollbar.get().reserve_px(cell);
        // The top edge's reserve, the same kind of function: of the mode and
        // the cell alone. The mode is the one the link draws with
        // ([`TerminalPane::set_content_edge`] gives both), so the rows cut
        // here and the fade drawn over them agree.
        let top = bt_gpu::edge_reserve_px(self.ivars().content_edge.get(), cell);
        Some(split_into_grid(
            width_px,
            height_px,
            cell,
            self.ivars().dock_rows.get(),
            reserve,
            top,
        ))
    }
}

/// A program's view in the pane: the web view over the terminal, and what the pane
/// does while it is there.
///
/// The conversation with the program is in the session (`bt_core::pencere`, read
/// from the stream); what it asks of the window arrives as news
/// ([`ShellWake::view_changed`]) and is taken here on the main queue. While a view
/// is shown the terminal's frames stop, as in a background tab — the session and the
/// renderer stay, and what the screen holds is what comes back (§6.5). The
/// keyboard goes to the view if the terminal had it, and comes back to the terminal
/// if the view had it.
impl TerminalPane {
    /// What the session is opened with to host views: the application's name and
    /// version, the process's shelf of bundle files, the font family and the
    /// person's language and time zone, the pane's area in the unit a view is told it in
    /// (points: `0 × 0` where the pane has no layout yet), and how the shell is found
    /// from the child (`shell_parent`, recorded where the command was chosen: `login(1)`
    /// forks the shell on macOS, and the terminal's foreground group is the shell's, not
    /// the child's). A pane whose child is a program started in the shell's place
    /// ([`ShellParent::NoShell`]) has no group that is a shell's ([`ShellGroup::no_shell`]).
    /// `None` in a timed run, whose program is the gate's own script.
    fn view_options(&self, shell_parent: ShellParent) -> Option<ViewOptions> {
        let ivars = self.ivars();
        if ivars.run.is_some() {
            return None;
        }
        let mut options = ViewOptions::new(
            ivars.identity.app_name.clone(),
            bt_core::TERM_PROGRAM_VERSION,
        );
        options.store = pencere_view::shelf();
        options.font_mono = font_stack(
            ivars.font.borrow().family.as_deref(),
            bt_gpu::app_default_family(),
        );
        options.locale = pencere_view::locale_tag();
        options.time_zone = pencere_view::time_zone_name();
        options.reduce_motion = ivars.reduce_motion.get();
        options.drop_shown = self.host().shown_dropper(self.uuid());
        // The program's first `hello` is answered with the folder of the machine it runs on.
        let stage = self.stage_offer();
        options.stage = stage.as_ref().map(|offered| offered.dir.clone());
        self.ivars().stage.replace(stage);
        options.size = pencere_view::content_size(self.bounds());
        // A program may open a view that is a script: it is run in the sandbox and drawn as a
        // page of the kit, up to the size the sandbox takes.
        options.native_entry_limit =
            Some(bt_shell_common::native_view::ModuleLimits::default().component as u64);
        options.shell_group = Some(if shell_parent.has_shell() {
            ShellGroup::new(move |child| jobs::shell_group(shell_parent, child, &SystemTable))
        } else {
            ShellGroup::no_shell()
        });
        Some(options)
    }

    /// The program's view, if one is over the terminal: a second hold on it, so
    /// nothing of the slot stays borrowed while AppKit runs (it calls back into the
    /// pane for the keyboard and the focus).
    fn view_host(&self) -> Option<ViewHost> {
        self.ivars().pencere.borrow().clone()
    }

    /// The web view the pane shows, for an agent's `bateri view` on it.
    pub(crate) fn web_host(&self) -> Option<ViewHost> {
        self.view_host()
    }

    /// An agent's request on the web view this pane shows, begun: `None` when the pane shows none,
    /// the refusal when the action is not one a web view has. The app carries its requests out
    /// through the same ([`crate::pencere_view::agent::WebRun`]); this is the way in for what is
    /// not the app, an embedding test of the whole chain.
    pub fn web_run(
        &self,
        view: &bt_shell_common::agent::view::View,
        name: &str,
        program: Option<&str>,
    ) -> Option<Result<crate::pencere_view::agent::WebRun, bt_shell_common::agent::message::Failure>>
    {
        let host = self.web_host()?;
        Some(crate::pencere_view::agent::WebRun::begin(
            host,
            self.agent_session(),
            view,
            name,
            program,
        ))
    }

    /// Whether a page of the kit's own — the view a program opened as a module, or a debug
    /// build's gauge page and demos — is over the terminal.
    pub(crate) fn shows_page(&self) -> bool {
        self.page_is_up()
    }

    /// Whether `item` is a view's while one is the pane's content: Edit, scrolling and the text
    /// size are the view's while it is shown (the shortcut table's mark), so the item is grey and
    /// a key the view did not handle does not run it here. Asked by the pane and by the terminal
    /// view, which is the first responder over a page — a Paste it ran would write the
    /// pasteboard to the program between its view's frames.
    pub(crate) fn view_owns_item(&self, item: &NSMenuItem) -> bool {
        (self.shows_view() || self.shows_page()) && pencere_view::is_content_item(item)
    }

    /// Whether a page of the kit is over the terminal (the link paints it in place of the grid).
    pub(crate) fn page_is_up(&self) -> bool {
        self.link().is_some_and(DisplayLink::shows_page)
    }

    /// Whose the page that is up is, if one is of the owners that keep state here (the debug
    /// gauge page has none).
    fn page_owner(&self) -> Option<crate::native_page::Owner> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| page.owner)
    }

    /// Whether the page that is up is the view a program opened.
    fn program_page_up(&self) -> bool {
        self.page_owner() == Some(crate::native_page::Owner::Program)
    }

    /// Debug ▸ Show UI Sample Page: puts the gauge page over the terminal, or
    /// takes it down. Its frames are the link's ([`DisplayLink::set_page`]);
    /// the terminal's come back with the page's end, drawn again with whatever
    /// it printed meanwhile.
    #[cfg(debug_assertions)]
    pub(crate) fn toggle_sample_page(&self) {
        let Some(link) = self.link() else {
            return;
        };
        if link.shows_page() {
            self.take_page_down();
            return;
        }
        if self.shows_view() {
            return;
        }
        let font = self.ivars().font.borrow();
        link.set_page(Some(Box::new(crate::sample_page::SamplePage::new(
            font.family.clone(),
            font.size,
        ))));
    }

    /// Debug ▸ Show Container List Demo: the engine's container-list page over the
    /// terminal, the header's words over it as a program's view has them (its button closing
    /// the page), or off again. The page is used: the pointer, the wheel and the
    /// keys go to it ([`TerminalPane::page_input`], [`TerminalPane::page_key`]), its filter is
    /// a text field of AppKit's and its row menu an `NSMenu`.
    #[cfg(debug_assertions)]
    pub(crate) fn toggle_container_demo(&self) {
        let Some(link) = self.link() else {
            return;
        };
        if link.shows_page() {
            self.take_page_down();
            return;
        }
        if self.shows_view() {
            return;
        }
        let Some(session) = self.session() else {
            return;
        };
        let theme = session.theme();
        let ivars = self.ivars();
        ivars
            .page_words
            .replace(Some(crate::native_page::demo_words()));
        let family = ivars.font.borrow().family.clone();
        // The engine's own page: no program opened it, so none holds it to anything.
        let opening = self.page_opening(family.clone(), None);
        let (page, handle) =
            bt_shell_common::native_view::containers_demo(opening, self.page_wake());
        let fields = self.page_fields(&handle, &theme, family, None);
        let area = crate::native_page::pointer_area(self.view());
        ivars.page_up.replace(Some(crate::native_page::Page {
            owner: crate::native_page::Owner::Demo,
            handle,
            fields,
            area,
            files: None,
            browsers: None,
        }));
        link.set_page(Some(page));
        // The header says the demo's words.
        self.host().program_changed(ivars.id);
        self.page_changed();
    }

    /// Takes the page down, whichever it is: its header's words and field with it, and the
    /// terminal's frames come back.
    fn take_page_down(&self) {
        let had_page = self.ivars().page_up.borrow().is_some();
        if had_page {
            self.end_feel();
        }
        if let Some(link) = self.link() {
            link.set_page(None);
        }
        if self.ivars().page_words.take().is_some() {
            // The header says the terminal's words again.
            self.host().program_changed(self.ivars().id);
        }
        self.ivars().page_text_size.set(0);
        if let Some(page) = self.ivars().page_up.take() {
            // The keyboard was in a field: it goes back to the terminal.
            let typing = page.fields.typing();
            self.view().removeTrackingArea(&page.area);
            self.view().forget_page_pointer();
            page.fields.clear();
            if typing && let Some(window) = self.window() {
                window.makeFirstResponder(Some(self.view()));
            }
            // The pane is no element of the accessibility tree now and the page's elements are
            // gone: a screen reader reads what the window holds again.
            if let Some(window) = self.window() {
                // SAFETY: the window is an element of the accessibility tree, and the name is
                // one of AppKit's own.
                unsafe {
                    objc2_app_kit::NSAccessibilityPostNotification(
                        &window,
                        objc2_app_kit::NSAccessibilityLayoutChangedNotification,
                    );
                }
            }
        }
        if had_page {
            self.page_changed();
        }
    }

    /// The pane's page came up or went down: the inspectors that look at it read it again.
    fn page_changed(&self) {
        crate::inspector::target_changed(self.mtm(), self.id());
        // A view came up or went down: `bateri ls` says so, and so does `bateri events`.
        self.host().scene_moved();
    }

    /// What View ▸ Inspect Page is asked of this pane, as the key or the menu asks it.
    fn inspect_asked(&self, by_key: bool) -> bt_shell_common::native_view::Asked {
        bt_shell_common::native_view::Asked {
            page: self.page_is_up(),
            by_key,
            browser: self
                .page_browsers()
                .is_some_and(|browsers| browsers.has_tools(self)),
            tool: self.is_tool(),
            open: !crate::inspector::inspectors_of(self.id()).is_empty(),
        }
    }

    /// Whether the pane is one of bateri's own tools.
    pub(crate) fn is_tool(&self) -> bool {
        self.ivars().tool.is_some()
    }

    /// Whether the page that is up is an inspector's.
    pub(crate) fn inspector_up(&self) -> bool {
        self.page_owner() == Some(crate::native_page::Owner::Inspector)
    }

    /// The pane this one inspects, when it is an inspector.
    pub(crate) fn inspected(&self) -> Option<u64> {
        self.ivars()
            .tool
            .map(|crate::launch::Tool::Inspector { target }| target)
    }

    /// The inspector's page, over the pane: it asks what it shows of the responder
    /// ([`crate::inspector`]) and looks at the pane `target`. The pane waits under its cover for
    /// the page's first frame, as a program's page does.
    fn start_inspector(&self, target: u64) {
        let Some(link) = self.link() else {
            return;
        };
        let Some(session) = self.session() else {
            return;
        };
        let theme = session.theme();
        let ivars = self.ivars();
        ivars.page_words.replace(Some(crate::inspector::words()));
        let family = ivars.font.borrow().family.clone();
        // No program opened it: nothing holds it to a flow.
        let opening = self.page_opening(family.clone(), None);
        let (page, handle) =
            bt_shell_common::native_view::inspector_page(opening, self.page_wake());
        let fields = self.page_fields(&handle, &theme, family, None);
        let area = crate::native_page::pointer_area(self.view());
        self.wait_for_page();
        ivars
            .inspector
            .replace(Some(crate::inspector::Inspecting::new(self.mtm(), target)));
        ivars.page_up.replace(Some(crate::native_page::Page {
            owner: crate::native_page::Owner::Inspector,
            handle,
            fields,
            area,
            files: None,
            browsers: None,
        }));
        crate::inspector::watch(self.id(), target);
        link.set_page(Some(page));
        self.host().program_changed(ivars.id);
        // The pane it looks at tells it of its frames from now on.
        if let Some(looked_at) = crate::embed::pane(self.mtm(), target) {
            looked_at.sync_frame_watch();
        }
    }

    /// What the inspector's page said, answered: what the responder says back is told to the page,
    /// and where the page asked to close, the pane does.
    fn inspector_heard(&self, message: &str) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        let (replies, closing) = {
            let mut inspecting = self.ivars().inspector.borrow_mut();
            let Some(inspecting) = inspecting.as_mut() else {
                return;
            };
            (
                inspecting.responder.hear(message),
                inspecting.responder.closing(),
            )
        };
        bt_shell_common::native_view::tell(&handle, &replies);
        if closing {
            self.end_tool();
        }
        self.schedule_inspector();
    }

    /// The pane the inspector looks at changed what it shows: the page is told if what it says of
    /// it is not what it was told.
    pub(crate) fn refresh_inspector(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        let replies = {
            let Ok(mut inspecting) = self.ivars().inspector.try_borrow_mut() else {
                return;
            };
            match inspecting.as_mut() {
                Some(inspecting) => inspecting.responder.refresh(),
                None => return,
            }
        };
        bt_shell_common::native_view::tell(&handle, &replies);
        self.schedule_inspector();
    }

    /// The pane the inspector looks at drew a frame: the page is told, if its time is, and what
    /// the box over the pane shows is where the element is now.
    pub(crate) fn inspector_drew(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        let now = frames_clock();
        let replies = {
            let Ok(mut inspecting) = self.ivars().inspector.try_borrow_mut() else {
                return;
            };
            match inspecting.as_mut() {
                Some(inspecting) => inspecting.responder.drew(now),
                None => return,
            }
        };
        bt_shell_common::native_view::tell(&handle, &replies);
        self.schedule_inspector();
    }

    /// The wait the responder asked for ran out: what it kept back is told or answered, and the
    /// next wait armed.
    fn inspector_due(&self, number: u64) {
        if self.ivars().inspector_clock.get() != number {
            return;
        }
        let Some(handle) = self.page_handle() else {
            return;
        };
        let now = frames_clock();
        let replies = {
            let Ok(mut inspecting) = self.ivars().inspector.try_borrow_mut() else {
                return;
            };
            match inspecting.as_mut() {
                Some(inspecting) => inspecting.responder.tick(now),
                None => return,
            }
        };
        bt_shell_common::native_view::tell(&handle, &replies);
        self.schedule_inspector();
    }

    /// One wait, for the soonest thing the responder holds back: the frames the page is not yet
    /// told of, and what it asked while the target's page was in use. None while it holds nothing
    /// back: an inspector over a target that is idle costs no wake.
    fn schedule_inspector(&self) {
        let (due, waiting) = {
            let Ok(inspecting) = self.ivars().inspector.try_borrow() else {
                return;
            };
            let Some(inspecting) = inspecting.as_ref() else {
                return;
            };
            (inspecting.responder.due(), inspecting.responder.waiting())
        };
        let now = frames_clock();
        let retry = now + INSPECTOR_RETRY;
        let at = match (due, waiting) {
            (Some(due), true) => due.min(retry),
            (Some(due), false) => due,
            (None, true) => retry,
            (None, false) => return,
        };
        let number = self.ivars().inspector_clock.get().wrapping_add(1);
        self.ivars().inspector_clock.set(number);
        let delay = Duration::try_from_secs_f64((at - now).max(0.0)).unwrap_or_default();
        self.after_on_main(number, delay, Self::inspector_due);
    }

    /// The pane's page tells the inspectors that look at it of its frames while there are any, and
    /// nobody otherwise: the frame's own path has one empty slot to look at.
    pub(crate) fn sync_frame_watch(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        if crate::inspector::inspectors_of(self.id()).is_empty() {
            handle.watch_frames(None);
        } else {
            let id = self.id();
            handle.watch_frames(Some(Box::new(move || crate::inspector::target_drew(id))));
        }
    }

    /// Shows a box over the pane where `rect` is, in the page's points, or none: the element an
    /// inspector chose. The pane's picture and its tab's card are the renderer's, and this is
    /// a view over them, so it is in neither.
    pub(crate) fn set_spotlight(&self, rect: Option<bt_shell_common::native_view::Rect>) {
        let Some(rect) = rect else {
            if let Some(spot) = self.ivars().spotlight.borrow().as_ref() {
                spot.setHidden(true);
            }
            return;
        };
        let spot = {
            let mut slot = self.ivars().spotlight.borrow_mut();
            Retained::clone(slot.get_or_insert_with(|| {
                let spot = DimOverlay::new(self.mtm());
                let accent = NSColor::controlAccentColor();
                spot.setBorderColor(&accent);
                spot.setBorderWidth(2.0);
                spot.setCornerRadius(2.0);
                spot.setFillColor(&accent.colorWithAlphaComponent(0.12));
                self.addSubview(&spot);
                spot
            }))
        };
        spot.setFrame(crate::native_page::rect_in_pane(self, rect));
        spot.setHidden(false);
    }

    /// The tool's pane ends, as a pane does when its program is gone: the owner closes it, from
    /// the main queue — this is asked from inside the page's own turn, which the pane's closing
    /// takes the page out from under.
    pub(crate) fn end_tool(&self) {
        let (id, lookup) = (self.id(), self.ivars().lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.host().shell_exited(id);
            }
        });
    }

    /// What a page of the kit is opened with in this pane: the terminal's face, no room kept over
    /// it (the header is the owner's, outside the pane), the flow of the program that opened it (`None` for a debug build's demo), the
    /// frames' clock and the renderer the frames are drawn with.
    fn page_opening(&self, terminal: Option<String>, flow: Option<bt_core::Flow>) -> Opening {
        // The width of the cursor's bar is no setting: the page is opened with it as it is now.
        self.refresh_terminal_look();
        self.refresh_opens_files();
        Opening {
            terminal,
            // The header over the page is the owner's, outside the pane: the page has all of it.
            inset: 0.0,
            flow,
            clock: frames_clock,
            renderer: Rc::clone(&self.ivars().renderer),
            look: self.ivars().look.clone(),
            opens_files: Arc::clone(&self.ivars().opens_files),
        }
    }

    /// The settings changed, or the pane was born with them: how the terminal draws its cursor and
    /// its selection, from the person's settings, is told to the page that is up if it is not
    /// what it was ([`TerminalPane::refresh_terminal_look`]). Nothing is applied to the page's
    /// editors here or anywhere else in the pane: the look is a record the page reads.
    pub(crate) fn set_terminal_look(&self, settings: &Settings) {
        self.ivars().look_base.set(terminal_look(settings));
        self.refresh_terminal_look();
        if self.page_handle().is_some() {
            self.refresh_opens_files();
        }
    }

    /// The look to say now: the settings' part and the thickness of the cursor's bar and line,
    /// which is no setting but the font's underline metric at this display's scale and over how
    /// much larger than its own size the page is drawn here, so it follows the font, Bigger and
    /// Smaller, and the display the window is on. The slot changes at once (the module reads it
    /// from its own thread); the page that is up is told **if the look is not what it was**,
    /// from the main queue and not from here, since this is called from the geometry's refresh
    /// and from inside the settings' apply, where the page may be borrowed.
    pub(crate) fn refresh_terminal_look(&self) {
        let mut look = self.ivars().look_base.get();
        if let Some(window) = self.window() {
            let scale = window.backingScaleFactor();
            let cell = self.cell_metrics(scale);
            look.caret.width =
                caret_width_pt(cell.cell_px(), cell.rule_px(), scale, self.page_zoom());
        } else {
            // A pane off a window has no scale to measure by: the width the slot has stays (the
            // page is not told a look without it, and again when the window is back).
            look.caret.width = self.ivars().look.get().caret.width;
        }
        if self.ivars().look.set(look) && self.page_handle().is_some() {
            let id = self.id();
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = crate::embed::pane(mtm, id) {
                    pane.page_look_changed();
                }
            });
        }
    }

    /// The page is told how the terminal draws its cursor and its selection is not what it was
    /// (the kit's `terminal-look` event), on the pane's thread, as the kit asks, and what it said
    /// in answer is drained as after any other event.
    fn page_look_changed(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        handle.page().terminal_look_changed();
        self.drain_page();
    }

    /// The browsers of the page that is up, if it has any.
    pub(crate) fn page_browsers(&self) -> Option<Rc<crate::native_browser::PageBrowsers>> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .and_then(|page| page.browsers.clone())
    }

    /// What the helper's threads call when they have put something out for the page's browsers
    /// (an event, a frame): it hops to the main queue and drains them there, once for however
    /// many came meanwhile. It never lays out or draws itself.
    fn browser_wake(&self) -> Arc<dyn Fn() + Send + Sync> {
        let id = self.id();
        let queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
        Arc::new(move || {
            if queued.swap(true, std::sync::atomic::Ordering::AcqRel) {
                return;
            }
            let queued = Arc::clone(&queued);
            DispatchQueue::main().exec_async(move || {
                queued.store(false, std::sync::atomic::Ordering::Release);
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = crate::embed::pane(mtm, id)
                    && let Some(browsers) = pane.page_browsers()
                {
                    browsers.drain(&pane);
                }
            });
        })
    }

    /// The way a browser's requests would go to the program's machine, to be shown before it is
    /// used ([`bt_shell_common::browser::route::prove`]), and the machine's name it would reach (what
    /// the profiles of its browsers are kept under): a program of a kablo terminal is reached by the
    /// connection kept to its server, any other by this Mac's own network (and a program behind
    /// a plain `ssh` is not shown to be reached by it: its proof fails).
    pub(crate) fn browser_way(
        &self,
    ) -> Result<(String, Arc<dyn bt_shell_common::browser::route::Dialer>), String> {
        use bt_shell_common::browser::route::{Direct, Through, no_way};
        let Some((_, target, _)) = self.server_target() else {
            return Ok(("mac".to_owned(), Arc::new(Direct)));
        };
        let Some(shown) = self.host().kept_terminal(self.uuid()) else {
            return Err(no_way("bateri keeps no connection to the program's server"));
        };
        let machine = format!("server:{}", shown.server(target.port).key);
        Ok((machine, Arc::new(Through(self.served(&target)))))
    }

    /// Where the profiles of the pane's browsers are kept besides this Mac, if they are: the home
    /// a program's server keeps for them, over the connection bateri keeps to it. A program that
    /// runs on this Mac (or whose server is not one bateri keeps a connection to) has none.
    pub(crate) fn browser_depot(&self) -> Option<Arc<dyn bt_shell_common::browser::depot::Depot>> {
        use bt_shell_common::browser::depot::ServedDepot;
        let (_, target, _) = self.server_target()?;
        self.host().kept_terminal(self.uuid())?;
        // The person's switch for the server, by the host as typed (the key of its mark and its
        // shell integration too): a server that is switched off keeps no profile of its own.
        let keep = self.host().keeps_profiles(&target.host);
        Some(Arc::new(ServedDepot {
            served: self.served(&target),
            keep,
            host: target.host.clone(),
        }))
    }

    /// The application's name for a file it quarantines.
    pub(crate) fn app_name(&self) -> String {
        self.ivars().identity.app_name.clone()
    }

    /// How many device pixels a point is on the display the pane is on (1, 2 or 3: f32 holds it).
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn display_scale(&self) -> f32 {
        self.window()
            .map_or(1.0, |window| window.backingScaleFactor() as f32)
    }

    /// What a page's module, and its images, call when they have put something out: it hops to
    /// the main queue, where the pane is found by its id if it is still open, and drains the page.
    /// It never lays out or draws itself: the images' decoder may call it from inside a build.
    fn page_wake(&self) -> impl Fn() + Send + Sync + 'static {
        let id = self.id();
        move || {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = crate::embed::pane(mtm, id) {
                    pane.drain_page();
                }
            });
        }
    }

    /// The files of the program's view that is up, if one is.
    pub(crate) fn view_files(&self) -> Option<Arc<bt_shell_common::native_view::ViewFiles>> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .and_then(|page| page.files.clone())
    }

    /// The files of a program's view that is about to be shown: what they tell the session, and
    /// the mark the platform puts on a file the program saved.
    fn view_files_for(
        &self,
        session: &Arc<Session>,
    ) -> Arc<bt_shell_common::native_view::ViewFiles> {
        let agent = self.ivars().identity.app_name.clone();
        let files = bt_shell_common::native_view::ViewFiles::new(
            Arc::new(Arc::downgrade(session)),
            Arc::new(move |path: &std::path::Path| crate::uploader::quarantine(path, &agent)),
        );
        // The folder the program was offered is the one its transfers are carried out in.
        Arc::new(match self.ivars().stage.borrow().as_ref() {
            Some(offered) => files.with_way(offered.way.clone()),
            None => files,
        })
    }

    /// What an agent holds of this pane's page ([`AgentSession`]).
    pub(crate) fn agent_session(&self) -> AgentSession {
        Rc::clone(&self.ivars().agent)
    }

    /// Whether an agent's request that drives the pane's page is carried out now.
    pub(crate) fn agent_active(&self) -> bool {
        self.ivars().agent.borrow().active
    }

    /// The keyboard came to this pane: it is the latest of the app's panes to have it. A number
    /// that only grows, not a time: `bateri ls` tells the order and nothing of when.
    fn note_keyboard_came(&self) {
        let next = KEYBOARD_ORDER.fetch_add(1, Ordering::Relaxed) + 1;
        self.ivars().keyboard_order.set(next);
        self.host().scene_moved();
    }

    /// Where the keyboard has been in this pane, among the app's panes: the number it had the
    /// last time it came here; the larger, the later. `None` while it has not come since the app
    /// began.
    pub(crate) fn keyboard_order(&self) -> Option<u64> {
        Some(self.ivars().keyboard_order.get()).filter(|order| *order > 0)
    }

    /// The view the pane shows over its terminal, for `bateri ls`: a page of the kit a program
    /// drew, or a web view; `None` for a pane that shows its terminal.
    pub(crate) fn view_kind(&self) -> Option<bt_shell_common::agent::listing::ViewKind> {
        use bt_shell_common::agent::listing::ViewKind;
        if self.shows_web_view() {
            Some(ViewKind::Web)
        } else if self.program_page_up() {
            Some(ViewKind::Native)
        } else {
            None
        }
    }

    /// What this pane shows an agent that reads its view ([`ViewShown`]): the page of the kit a
    /// program drew with what `bateri view` needs to lay it out when no frame is built for it, a
    /// web view, the terminal, or a view that has not been shown yet.
    pub(crate) fn view_shown(&self) -> ViewShown {
        if self.shows_web_view() {
            return ViewShown::Web;
        }
        if self.program_page_up()
            && let Some(handle) = self.page_handle()
        {
            let ivars = self.ivars();
            return ViewShown::Page {
                handle,
                seen: ivars.seen.get(),
                size: ivars.surface.size(),
                scale: ivars.layer.contentsScale(),
                reduce_motion: ivars.reduce_motion.get(),
                now: frames_clock(),
            };
        }
        if self.ivars().page_wait.get() {
            ViewShown::NotUp
        } else {
            ViewShown::Terminal
        }
    }

    /// The fields the page up has put on the screen, for what a reading needs of them (their texts,
    /// where the keyboard is).
    pub(crate) fn page_fields_up(&self) -> Option<Rc<crate::native_page::PageFields>> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| Rc::clone(&page.fields))
    }

    /// The handle the page up is driven by, if a page is up.
    pub(crate) fn page_handle(&self) -> Option<PageHandle> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| page.handle.clone())
    }

    /// A key while a page of the kit's is up: ⌃C closes a demo and goes to the program of a
    /// program's view (which ends, and the view with it — the same rule as a web view's, the
    /// header's Quit ⌃C), as do ⌃\ and ⌃Z (the tty's other signal characters, the program's
    /// whatever its view shows), Esc closes the gauge page, and the page reads the rest (⌘ keys are
    /// the menu's: its content items are grey, so a key that reaches here is nobody's and is
    /// swallowed). Nothing reaches the hidden terminal. `true` when a page is up and took the
    /// key.
    pub(crate) fn page_key(&self, event: &NSEvent) -> bool {
        if !self.page_is_up() {
            return false;
        }
        if self.page_signal(event) {
            return true;
        }
        if let Some(browsers) = self.page_browsers()
            && browsers.key_down(self, event)
        {
            return true;
        }
        if self.page_editor_key(event) {
            return true;
        }
        match self.page_handle() {
            None => {
                let characters = event.characters().map(|text| text.to_string());
                if matches!(characters.as_deref(), Some("\u{1b}")) {
                    self.take_page_down();
                }
            }
            Some(handle) => {
                if let Some(press) = crate::native_page::event_key_of(event) {
                    handle.input(Input::key(press), press.mods);
                    self.drain_page();
                }
            }
        }
        true
    }

    /// ⌃C, ⌃\ and ⌃Z while a page of the kit's is up, wherever the keyboard is on it (the page, or
    /// one of its fields): the tty's signal characters, the program's whatever its view shows. ⌃C
    /// goes to the program of a program's view (which ends, and the view with it: the same rule as
    /// a web view's, the header's Quit ⌃C) and closes a demo, which has no program; the other two go
    /// to the program, and are nobody's under a demo. `true` when the key was one of them.
    fn page_signal(&self, event: &NSEvent) -> bool {
        let characters = event.characters().map(|text| text.to_string());
        match pencere_view::signal_of(event.modifierFlags(), characters.as_deref()) {
            Some(pencere_view::INTERRUPT) => {
                if self.program_page_up() {
                    self.interrupt_program();
                } else if self.inspector_up() {
                    // The inspector is all its pane has: ⌃C closes the pane.
                    self.end_tool();
                } else {
                    self.take_page_down();
                }
                true
            }
            Some(character) if self.program_page_up() => {
                self.signal_program(character);
                true
            }
            _ => false,
        }
    }

    /// The editors of the page up: what a screen reader reads of them.
    pub(crate) fn page_editors(&self) -> Option<PageEditors> {
        Some(self.page_handle()?.editors())
    }

    /// The page's editors while one of them has the keyboard: the terminal's view hands that one
    /// its keys, its system's handling of text and the pasteboard.
    pub(crate) fn page_editing(&self) -> Option<PageEditors> {
        self.page_editors()
            .filter(|editors| editors.focused().is_some())
    }

    /// A key while an editor of the page has the keyboard: the page's command for it first, then
    /// the editor's own, then the text ([`PageEditors::key`]), and the pane's part of where it went
    /// done here — the text to the system's handling of it (`interpretKeyEvents:`, an input method
    /// and the dead keys, which come back through the view's text input to the editor), a copy or
    /// a cut to the pasteboard, the pasteboard to a paste. A dead key's first stroke is told as the
    /// key it is alone (⌥E is `e` with ⌥), which the editor sends to the text as it does any
    /// character with ⌥; a key that makes no press (it types nothing and has nothing alone) is the
    /// system's text too. `false` when no editor has the keyboard.
    fn page_editor_key(&self, event: &NSEvent) -> bool {
        let Some(editors) = self.page_editing() else {
            return false;
        };
        let key = crate::native_page::event_key_of(event);
        let route = match key {
            Some(press) => editors.key(press),
            None => Route::Type,
        };
        match route {
            Route::NotEditor => return false,
            Route::Type => self.view().type_into_editor(event),
            route => self.page_editor_route(&editors, route, key),
        }
        self.page_edited();
        true
    }

    /// The pane's part of where a key went in an editor: the pasteboard's. `key` is the key that
    /// went there. A copy or a cut writes the pasteboard under `[clipboard] osc52` as a page's
    /// copy does ([`editor_key_may_copy`]): a key the page chose for one (`keymap = { a = "copy" }`)
    /// is the page's word and not the person's, and `"off"` keeps it from the pasteboard.
    fn page_editor_route(&self, editors: &PageEditors, route: Route, key: Option<PagePress>) {
        match route {
            Route::Copy(text) | Route::Cut(text) => {
                let mode = self.session().map_or(Osc52::Off, |session| session.osc52());
                if editor_key_may_copy(mode, key) {
                    clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
                }
            }
            Route::Paste => {
                if let Some(text) = clipboard::read(&NSPasteboard::generalPasteboard()) {
                    editors.paste(&text);
                }
            }
            Route::NotEditor | Route::Command(_) | Route::Page | Route::Done | Route::Type => {}
        }
    }

    /// A command the system's handling of text names for a key it did not take (an arrow after
    /// the Korean syllable it committed, ⏎ after a dead key): the key is the editor's, as if it
    /// came now that nothing is composed. One that is text again is not typed twice; while the
    /// input method still composes, the key was its own.
    pub(crate) fn page_editor_command(&self) {
        let Some(editors) = self.page_editing() else {
            return;
        };
        if editors.marked().is_some() {
            return;
        }
        let Some(event) = NSApplication::sharedApplication(self.mtm()).currentEvent() else {
            return;
        };
        if event.r#type() != NSEventType::KeyDown {
            return;
        }
        let Some(press) = crate::native_page::event_key_of(&event) else {
            return;
        };
        let route = editors.key(press);
        self.page_editor_route(&editors, route, Some(press));
        self.page_edited();
    }

    /// Edit ▸ Cut, Copy, Paste and Select All while an editor of the page has the keyboard: the
    /// editor's, as their keys (⌘X, ⌘C, ⌘V, ⌘A) are. `true` when one had it.
    pub(crate) fn page_editor_menu(&self, key: char) -> bool {
        // The Edit menu with the keyboard in a browser: the command is the engine's, which runs
        // it on what has the focus and reads and writes the system's pasteboard itself (a paste
        // is the engine's own, with its `paste` event). Nothing of the pasteboard is read here.
        if let Some(browsers) = self.page_browsers()
            && browsers.has_keyboard()
        {
            browsers.edit_menu(self, key);
            return true;
        }
        let Some(editors) = self.page_editing() else {
            return false;
        };
        let command = PageMods {
            command: true,
            ..PageMods::default()
        };
        // The key of a menu item, as the item names it: no keyboard says what else it types.
        let press = PagePress::new(PageKey::Character(key), command);
        let route = editors.key(press);
        self.page_editor_route(&editors, route, Some(press));
        self.page_edited();
        true
    }

    /// Something was done to the editor with the keyboard (a key, the input method, the
    /// pasteboard): the input method's window follows its caret, a screen reader is told of its
    /// text and selection, and a frame shows it. The page was told at once; what it answers wakes
    /// the pane as any answer does. Nothing is drained here: the input method also speaks while a
    /// reply of the page moves the keyboard ([`PageHost`]).
    pub(crate) fn page_edited(&self) {
        if let Some(focused) = self.page_editing().and_then(|editors| editors.focused()) {
            if let Some(context) = self.view().inputContext() {
                context.invalidateCharacterCoordinates();
            }
            if let Some(page) = self.ivars().page_up.borrow().as_ref() {
                page.fields.editor_changed(focused);
            }
        }
        if let Some(link) = self.link() {
            link.poke_page();
        }
    }

    /// A box of the page's (the pane's points from its top) on the screen: where an input method
    /// opens its window by an editor's caret. `None` out of a window.
    pub(crate) fn page_rect_on_screen(&self, rect: PageRect) -> Option<NSRect> {
        let window = self.window()?;
        let bounds = self.bounds();
        // The pane's own coordinates grow upward, the page's downward.
        let in_pane = NSRect::new(
            NSPoint::new(
                bounds.origin.x + f64::from(rect.x),
                bounds.origin.y + bounds.size.height - f64::from(rect.y + rect.h),
            ),
            NSSize::new(f64::from(rect.w), f64::from(rect.h)),
        );
        Some(window.convertRectToScreen(self.convertRect_toView(in_pane, None)))
    }

    /// Whether a browser of the page has the keyboard: Edit's items are its.
    pub(crate) fn browser_has_keyboard(&self) -> bool {
        self.page_browsers()
            .is_some_and(|browsers| browsers.has_keyboard())
    }

    /// Edit ▸ Undo with the keyboard in a browser: the browser's. `false` where none has it.
    pub(crate) fn browser_undo(&self) -> bool {
        self.page_browsers()
            .is_some_and(|browsers| browsers.edit_menu(self, 'z'))
    }

    /// Where an input method puts its window for a browser that has the keyboard: a line's height
    /// below where the person last pressed in it (the protocol says no more of the caret).
    pub(crate) fn browser_caret_on_screen(&self) -> Option<NSRect> {
        let browsers = self
            .page_browsers()
            .filter(|browsers| browsers.has_keyboard())?;
        let at = browsers.caret();
        self.page_rect_on_screen(PageRect::new(at.x, at.y, 1.0, 18.0))
    }

    /// A point of the screen as the page's (the pane's points from its top). `None` out of a
    /// window.
    pub(crate) fn page_point_from_screen(&self, at: NSPoint) -> Option<PagePoint> {
        let window = self.window()?;
        let in_pane = self.convertPoint_fromView(window.convertPointFromScreen(at), None);
        let bounds = self.bounds();
        // A point of a pane is a few thousand points at most: f32 holds it to a fraction of one.
        #[allow(clippy::cast_possible_truncation)]
        Some(PagePoint::new(
            (in_pane.x - bounds.origin.x) as f32,
            (bounds.origin.y + bounds.size.height - in_pane.y) as f32,
        ))
    }

    /// Whether a press of the main button at `at` (the view's points) is on what the page up carries
    /// ([`PageHandle::carries_at`]): held and moved, it may become the system's drag out of the
    /// view. Asked before the press is told, by the view, of a press in a window that is not the
    /// person's and of every press it holds.
    pub(crate) fn page_carries_at(&self, at: PagePoint) -> bool {
        self.page_is_up()
            && self
                .page_handle()
                .is_some_and(|handle| handle.carries_at(at))
    }

    /// The pointer or the wheel over a page of the kit's, in the view's points. `true` when a
    /// page is up: nothing of it is the grid's.
    pub(crate) fn page_input(&self, input: Input) -> bool {
        if !self.page_is_up() {
            return false;
        }
        // A browser's room takes the pointer over it (what the page drew over the room is the
        // page's): the page is told nothing of it.
        if let Some(browsers) = self.page_browsers()
            && browsers.pointer(self, &input)
        {
            return true;
        }
        // A press ends what an input method composes in an editor, as it does in a text view:
        // what it composed stays, and the system forgets it, before the press moves the caret or
        // the keyboard (what the system says of the composition is the editor's that composed it).
        if matches!(input, Input::Press { .. }) {
            self.end_composition();
        }
        // A click on the page took the keyboard out of a field: the page hears it first.
        let left = matches!(input, Input::Press { .. })
            && self
                .ivars()
                .page_up
                .borrow()
                .as_ref()
                .is_some_and(|page| page.fields.left_of_itself());
        if left {
            self.page_field_focused(None);
        }
        if let Some(handle) = self.page_handle() {
            // Told the modifiers the system holds first, if the page does not know them
            // ([`PageHandle::input`]): a ⌘ pressed while another window had the keyboard.
            handle.input(input, crate::native_page::held_mods());
            self.drain_page();
        }
        true
    }

    /// What an input method composes in the editor with the keyboard ends: the editor keeps it as
    /// typed, and then the system forgets it (a text view unmarks, then has its input context
    /// discard: the same order). Nothing composing, nothing done.
    fn end_composition(&self) {
        if let Some(editors) = self.page_editing()
            && editors.marked().is_some()
        {
            editors.unmark();
            if let Some(context) = self.view().inputContext() {
                context.discardMarkedText();
            }
        }
    }

    /// The wheel or the trackpad over a page of the kit's, in the view's points, with the part of
    /// the gesture AppKit says it is: the pane scrolls the page's box under the pointer
    /// (`pencere_drive::Page::wheel`). `true` when a page is up.
    pub(crate) fn page_wheel(
        &self,
        at: PagePoint,
        dx: f32,
        dy: f32,
        phase: Phase,
        precise: bool,
        mods: PageMods,
    ) -> bool {
        if let Some(browsers) = self.page_browsers()
            && self.page_is_up()
            && browsers.wheel(
                self,
                at,
                crate::native_browser::Wheel {
                    dx,
                    dy,
                    phase,
                    precise,
                },
                mods,
            )
        {
            return true;
        }
        self.page_touch(|page| page.wheel(at, dx, dy, phase, precise, mods))
    }

    /// A side button of the mouse over a room of a browser: `true` where a room took it, and the
    /// page is not told.
    pub(crate) fn page_side_button(
        &self,
        at: PagePoint,
        number: isize,
        down: bool,
        mods: PageMods,
    ) -> bool {
        self.page_is_up()
            && self
                .page_browsers()
                .is_some_and(|browsers| browsers.side_button(self, at, number, down, mods))
    }

    /// Reduce Motion, resolved (the setting, and the system's where the setting leaves it to it).
    pub(crate) fn reduces_motion(&self) -> bool {
        self.ivars().reduce_motion.get()
    }

    /// A pinch over a room of a browser: `true` where a room took it, and the page is not told.
    pub(crate) fn page_pinch_in_room(&self, at: PagePoint, by: f32, phase: GesturePhase) -> bool {
        self.page_is_up()
            && self
                .page_browsers()
                .is_some_and(|browsers| browsers.magnify(self, at, by, phase))
    }

    /// What a trackpad's fingers did over a page of the kit's (a pinch, a rotation, a double tap,
    /// a swipe, the force of a press): `tell` says it to the page, and what the page answered is
    /// done. `true` when a page is up: nothing of it is the grid's.
    pub(crate) fn page_touch(&self, tell: impl FnOnce(&PageHandle)) -> bool {
        if !self.page_is_up() {
            return false;
        }
        if let Some(handle) = self.page_handle() {
            tell(&handle);
            self.drain_page();
        }
        true
    }

    /// The page asks for the system's drag of what an element carries (`Host::carry`), in the event
    /// that moved the pointer: the drag is begun with it ([`crate::carry::begin`]), and the pane's
    /// view hears nothing of the mouse until it ends (the system has the pointer: the press the
    /// view knew of is let go of). Where it cannot be begun the page is told the drag is not done,
    /// or it would wait for an end that never comes.
    fn begin_carry(&self, out: &CarryOut) {
        let look = self.session().map(|session| {
            let theme = session.theme();
            crate::carry::Look {
                ground: theme.background,
                ink: theme.foreground,
            }
        });
        let began = look.is_some_and(|look| crate::carry::begin(self, out, look));
        if began {
            self.view().forget_page_pointer();
        } else {
            self.carry_ended(false);
        }
    }

    /// The system's drag of a carry is over, `done` where something took it: the page is told,
    /// and hears the pointer again.
    pub(crate) fn carry_ended(&self, done: bool) {
        self.page_touch(|page| page.page().carried(done));
    }

    /// Whether a drop of bateri's own carry is taken here: the terminal's, as a paste. A pane that
    /// has a page of the kit or a program's web view over it is not a terminal to enter words in,
    /// and one with no session has none to enter them in.
    pub(crate) fn takes_carry(&self) -> bool {
        self.session().is_some() && !self.page_is_up() && !self.shows_web_view()
    }

    /// How a page's boxes scroll here: their bars as the pane's own scroll bar is (the setting, or
    /// the system's overlay or legacy scrollers), pulled past their ends as AppKit's views are only
    /// when `[motion] scroll_bounce` asks for it (otherwise they stop at their ends as the
    /// terminal's history does), and a click in a bar's track doing what the system's "Click in
    /// the scroll bar to" says.
    fn page_scrolling(&self) -> Scrolling {
        let bars = match self.ivars().scrollbar.get() {
            ScrollbarMode::Auto => Bars::Overlay,
            ScrollbarMode::Always => Bars::Always,
            ScrollbarMode::Never => Bars::Hidden,
        };
        let track_jumps = NSUserDefaults::standardUserDefaults()
            .boolForKey(ns_string!("AppleScrollerPagingBehavior"));
        Scrolling {
            bars,
            elastic: self.ivars().scroll_bounce.get(),
            track_jumps,
        }
    }

    /// Takes what the page has said since the last time and does it ([`PageHost`], in the order
    /// the drive hands it over): right after the person's input, and when the module's thread
    /// wakes the main queue. A page that is new to show gets its frame; a module that is gone takes
    /// the page down with it (the terminal is the pane's again).
    pub(crate) fn drain_page(&self) {
        let Some(handle) = self.page_handle() else {
            return;
        };
        // In the page's error boundary: what the page said is done here, with AppKit's help, and
        // what goes wrong in it is the page's failure and no more.
        handle.guard("what the page said", || {
            // Taken first, the page let go of: what is done with it calls back into the pane,
            // which may tell the page more (a menu picked from, the keyboard put in a field).
            let drained = handle.page().drain();
            // While an agent's request is carried out, the page's replies are told through `Held`:
            // a copy is not written to the pasteboard, a link is not opened, a panel is not shown,
            // a menu is not popped up (it would hold the main thread until somebody picks) and the
            // system's keyboard is not moved. Told to the pane's own host in every other case.
            if self.agent_active() {
                let session = self.agent_session();
                let mut host = PageHost(self);
                drained.deliver(&mut Held::new(&mut host, &session, &handle));
            } else {
                drained.deliver(&mut PageHost(self));
            }
            // A pane that waited for this view's first page has it now, if the module handed it
            // out.
            self.page_drew();
            self.wake_unseen_page();
            self.wake_for_sounds();
        });
    }

    /// A page that asked for a sound of a file that is not decoded yet is told when it is, and
    /// gives up on what takes too long at a time of its own saying: the pane drains it then, one
    /// delayed block on the main queue for the time the page names now (and none while it
    /// waits for no sound). Anything the decoder finishes wakes the pane before that.
    fn wake_for_sounds(&self) {
        if self.is_closed() {
            return;
        }
        let Some(at) = self
            .page_handle()
            .and_then(|handle| handle.page().sounds_deadline())
        else {
            return;
        };
        let (number, armed) = self.ivars().sounds_wake.get();
        if armed == Some(at) {
            return;
        }
        let number = number.wrapping_add(1);
        self.ivars().sounds_wake.set((number, Some(at)));
        // The page drops a sound once the deadline is past, not at it: a millisecond more keeps
        // a clock that fires at the instant from being armed again at once.
        let delay = at
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        self.after_on_main(number, delay, Self::sounds_wake_due);
    }

    /// The clock [`TerminalPane::wake_for_sounds`] armed ran out: if it is still the one, the page
    /// is drained, which arms the next where it still waits for a sound.
    fn sounds_wake_due(&self, number: u64) {
        let (armed, _) = self.ivars().sounds_wake.get();
        if armed != number {
            return;
        }
        self.ivars().sounds_wake.set((number, None));
        self.drain_page();
    }

    /// What the page up asks of the trackpad is played where the person is: in the window they
    /// work in and the pane the keyboard is in or the pointer is over ([`crate::feel::is_felt`]).
    fn page_haptic(&self, ask: &bt_shell_common::native_view::haptic::Haptic) {
        if let Some(feel) = self.host().feel() {
            let felt = crate::feel::is_felt(
                self.is_active(),
                self.holds_keyboard(),
                self.view().page_pointer_is_over(),
            );
            feel.haptic(self.id(), ask, felt);
        }
    }

    /// What the page up asks of the speaker: played as the system's volume says, wherever the
    /// person is (a sound is no touch: it is heard from a window behind the one they work in).
    fn page_sound(&self, ask: &bt_shell_common::native_view::sound::Ask) {
        if let Some(feel) = self.host().feel() {
            feel.sound(self.id(), ask);
        }
    }

    /// The vibration and the sounds of the view that goes end with it.
    fn end_feel(&self) {
        if let Some(feel) = self.host().feel() {
            feel.view_ended(self.id());
        }
    }

    /// A pane that is not seen draws no frames, so the page up is woken from here instead: at the
    /// time it asked to be woken at, a second after its last wake at the soonest, and by the frames
    /// again once the pane is seen (the kit's specification, §4: held, never dropped). One delayed
    /// block on the main queue, for the time the page names now, and none while it waits for no
    /// wake: a covered page that asks nothing costs nothing.
    fn wake_unseen_page(&self) {
        if self.ivars().seen.get() || self.is_closed() {
            return;
        }
        let Some(handle) = self.page_handle() else {
            return;
        };
        // The frames' clock: the base of the link's tick stamps, and the page's own.
        let now = frames_clock();
        let Some(at) = handle.page().wake_unseen(now) else {
            return;
        };
        let (number, armed) = self.ivars().unseen_wake.get();
        if armed == Some(at) {
            return;
        }
        let Ok(delay) = Duration::try_from_secs_f64((at - now).max(0.0)) else {
            return;
        };
        let number = number.wrapping_add(1);
        self.ivars().unseen_wake.set((number, Some(at)));
        self.after_on_main(number, delay, Self::unseen_wake_due);
    }

    /// The clock [`TerminalPane::wake_unseen_page`] armed ran out: if it is still the one, what the
    /// page said meanwhile is taken and the page woken if its time has come — and the next armed,
    /// where it waits for one.
    fn unseen_wake_due(&self, number: u64) {
        let (armed, _) = self.ivars().unseen_wake.get();
        if armed != number {
            return;
        }
        self.ivars().unseen_wake.set((number, None));
        self.drain_page();
    }

    /// The person picked entry `index` of the menu the page asked for.
    pub(crate) fn page_menu_pick(&self, index: usize) {
        // Read against the menu that was shown, not the last the page asked for; the pasteboard
        // is read only for a Paste of that menu, which the person picked.
        if let Some(handle) = self.page_handle()
            && let Some(shown) = self.view().shown_page_menu()
        {
            handle.pick(&shown, index, &mut || {
                clipboard::read(&NSPasteboard::generalPasteboard())
            });
            self.drain_page();
        }
    }

    /// What the page up can be told to do now, the nearest the keyboard first: View ▸ Page
    /// Commands ▸ lists them, and the palette with it. Empty with no page up.
    pub(crate) fn page_commands(&self) -> Vec<bt_shell_common::native_view::Command> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| page.fields.commands())
            .unwrap_or_default()
    }

    /// The person asked for the `index`th of the page's commands ([`TerminalPane::page_commands`])
    /// from the menu or the palette: the page is told it, if it can be done now.
    fn do_page_command(&self, index: usize) {
        let Some(command) = self.page_commands().into_iter().nth(index) else {
            return;
        };
        if !command.enabled {
            return;
        }
        if let Some(handle) = self.page_handle() {
            handle.page().command(command.id);
            self.drain_page();
        }
    }

    /// A key went up while a page of the kit's is up and has the keyboard (not one of its
    /// fields): the page is told, as it is told the key that went down. `true` when a page took
    /// it.
    pub(crate) fn page_key_up(&self, event: &NSEvent) -> bool {
        if !self.page_is_up() {
            return false;
        }
        if let Some(browsers) = self.page_browsers()
            && browsers.key_up(event)
        {
            return true;
        }
        // An editor with the keyboard took the keys that went down: the page heard none of
        // them go down, and the drive tells it none going up.
        if let (Some(handle), Some(press)) =
            (self.page_handle(), crate::native_page::event_key_of(event))
        {
            handle.key_up(press);
            self.drain_page();
        }
        true
    }

    /// A web address let go on the page up, at `at` in the view's points: the page is told it
    /// (`link_dropped`), as the text of the address; the session has no say, and nothing is
    /// written to the program's line. `true` when a page took it.
    pub(crate) fn page_link_dropped(
        &self,
        at: bt_shell_common::native_view::Point,
        url: String,
    ) -> bool {
        if !self.page_is_up() {
            return false;
        }
        if let Some(handle) = self.page_handle() {
            handle.page().link_dropped(at, url);
            self.drain_page();
        }
        true
    }

    /// Files dropped on the page up, at `at` in the view's points: the page is told their paths,
    /// and nothing is written to the program's line or uploaded. `true` when a page took them.
    pub(crate) fn page_files(
        &self,
        at: bt_shell_common::native_view::Point,
        paths: Vec<String>,
    ) -> bool {
        if !self.page_is_up() {
            return false;
        }
        if let Some(handle) = self.page_handle() {
            handle.page().files(at, paths);
            self.drain_page();
        }
        true
    }

    /// Whether the pointer is in the room of a field the page shows (not one it covers).
    pub(crate) fn pointer_in_a_field_room(&self) -> bool {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .is_some_and(|page| page.fields.pointer_in_a_room())
    }

    /// The name and the kind of the page's field `control` is, if it is one.
    fn page_field_of(
        &self,
        control: &AnyObject,
    ) -> Option<(
        bt_shell_common::native_view::Id,
        bt_shell_common::native_view::FieldKind,
    )> {
        self.ivars()
            .page_up
            .borrow()
            .as_ref()
            .and_then(|page| page.fields.of(control))
    }

    /// A command of AppKit's text (⏎, Tab, Esc, an arrow) in the page's field `control` when it is
    /// the text view of a field of lines, which has no delegate to ask: whether the page took it
    /// (`page_field_command`), `None` where `control` is no field of the page's.
    pub(crate) fn page_field_do_command(
        &self,
        control: &AnyObject,
        text_view: &AnyObject,
        command: Sel,
    ) -> Option<bool> {
        self.note_interaction();
        self.page_field_of(control)
            .map(|(id, kind)| self.page_field_command(id, kind, text_view, command))
    }

    /// A key of a page's field that is the page's and not the field's, by the kit's rule of the keys a
    /// field keeps (`FieldState::takes`, the kit's specification, §2.1 and §4): the field keeps
    /// what changes its text or its selection where its caret is, and the rest is the page's — Esc,
    /// Tab and the function keys; in a line ⏎ and the keys that go up and down; a chord that is not
    /// the field's own (⌘K over a filter); ⌫, ← and Home at the start of the text, → and End at its end
    /// (⌫ of an empty field). ([`crate::native_page::field_command_key`] says which key a command
    /// of AppKit's text stands for.) A Mac's own chords of a field (⌃A, ⌃E, ⌃K…) stay the field's, as
    /// the rule allows. In lines ⏎ breaks the line, unless it is a chord. The page reads the key and
    /// says in its reply where the keyboard goes; the field keeps it until then.
    fn page_field_command(
        &self,
        field: bt_shell_common::native_view::Id,
        kind: bt_shell_common::native_view::FieldKind,
        text_view: &AnyObject,
        command: Sel,
    ) -> bool {
        let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
        // ⌃C in a field ends the program as it does on the page: the field has no use for it, and
        // AppKit names it `noop:` here rather than giving it to the terminal's `keyDown:`.
        if event.as_ref().is_some_and(|event| self.page_signal(event)) {
            return true;
        }
        // The key of the event, when a key made the command (a menu's key equivalent or a click
        // may have, and is no key of the field).
        let pressed = event
            .as_ref()
            .filter(|event| event.r#type() == NSEventType::KeyDown)
            .and_then(|event| crate::native_page::event_key_of(event));
        let Some(press) =
            crate::native_page::field_command_key(command.name().to_str().unwrap_or(""), pressed)
        else {
            return false;
        };
        // Where the caret is in the field the keyboard is in.
        let state = self
            .ivars()
            .page_up
            .borrow()
            .as_ref()
            .and_then(|page| page.fields.field(field))
            .and_then(|field| field.state(kind));
        let Some(state) = state else {
            return false;
        };
        if state.takes(press.key, press.mods) {
            if kind == bt_shell_common::native_view::FieldKind::Lines
                && command == sel!(insertNewline:)
            {
                // SAFETY: the field editor is an `NSTextView`, which answers this with the newline
                // it would put in a text view that is not a field's.
                let _: () = unsafe {
                    msg_send![text_view, insertNewlineIgnoringFieldEditor: None::<&AnyObject>]
                };
                return true;
            }
            return false;
        }
        if let Some(handle) = self.page_handle() {
            handle.input(Input::key(press), press.mods);
            self.drain_page();
        }
        true
    }

    /// The text of a page's field `control` changed (a text field says it to its delegate, a field of
    /// lines to itself): the page is told which field and what it holds.
    pub(crate) fn page_field_changed(&self, control: &AnyObject) {
        let Some((id, _)) = self.page_field_of(control) else {
            return;
        };
        let Some(handle) = self.page_handle() else {
            return;
        };
        let text = self
            .ivars()
            .page_up
            .borrow()
            .as_ref()
            .and_then(|page| page.fields.field(id))
            .map(|field| field.text())
            .unwrap_or_default();
        handle.guard("a field's text", || handle.page().text(id, &text));
        self.drain_page();
    }

    /// Whether a program's view is over the terminal: its web view, or the module it sent,
    /// drawn as a page of the kit.
    pub(crate) fn shows_view(&self) -> bool {
        self.shows_web_view() || self.program_page_up()
    }

    /// Whether a program's web view is over the terminal. The terminal's frames stop under it;
    /// under a program's module they go on, for they draw the module's page.
    pub(crate) fn shows_web_view(&self) -> bool {
        self.ivars().pencere.borrow().is_some()
    }

    /// The icon of the program whose view is over the terminal, for the pane's theme's ground,
    /// when it gave one the application can draw: what the tab's tile wears instead of the mark
    /// of the process that runs the program (`node` under a program that calls itself Docker).
    pub(crate) fn view_face(&self) -> Option<crate::pencere_view::face::FaceId> {
        self.view_head()?.face
    }

    /// What the header over the pane says of the view that covers it, while one does — a
    /// program's web view, the page a program's module draws, a debug build's demo page —, for
    /// the pane's theme's ground: the owner shows it over the pane for as long as the view is up
    /// ([`pencere_view::ViewHead`]), and is told when it comes and goes
    /// ([`PaneHost::program_changed`]). `None` over the terminal. A pane opened for a program
    /// says the same of the program that is on its way ([`crate::program_wait`]): its name and
    /// what it opens, with no icon yet, and the same way out — ⌃C ends the wait as it ends the
    /// program.
    pub fn view_head(&self) -> Option<pencere_view::ViewHead> {
        let session = self.session()?;
        let dark = session.theme().is_dark();
        // A program's view goes on saying what it shows (`Session::view_title`); a page no program
        // holds is what it was opened as.
        let now = |mut head: pencere_view::ViewHead| {
            if let Some(title) = session.view_title() {
                head.words = view_strip::retitled(&head.words, title.as_deref());
            }
            head
        };
        if let Some(host) = self.view_host() {
            return Some(now(host.head(dark)));
        }
        if let Some(words) = self.ivars().page_words.borrow().as_ref() {
            return Some(now(words.head(dark)));
        }
        // No view yet, in a pane opened for a program: what is on its way.
        self.ivars()
            .wait_words
            .borrow()
            .as_ref()
            .map(|words| words.head(dark))
    }

    /// Whether the keyboard is in the pane: in the terminal, or in the view that
    /// covers it.
    fn keyboard_here(&self) -> bool {
        match self.view_host() {
            Some(host) => host.holds_keyboard(),
            None => self.view().is_first_responder(),
        }
    }

    /// Takes what the program's view has for the pane and does it, in order; then
    /// sets the deadline the conversation's state calls for. Main queue.
    ///
    /// **A question for the person and a link to open are asked** ([`pencere_view::ask`]),
    /// each on the pane's seat in the sheet gate, and the answer goes back to the
    /// conversation: what the person allowed is what the view starts with, and a link
    /// opens only if they agree.
    pub(crate) fn drain_views(&self) {
        if self.is_closed() {
            return;
        }
        let Some(session) = self.session().cloned() else {
            return;
        };
        // A module that was told its program had no room and may say again.
        if session.take_room()
            && self.program_page_up()
            && let Some(handle) = self.page_handle()
        {
            handle.guard("the room", || handle.page().room());
        }
        // Whose view it is, read before the actions that end it forget: the line an end leaves
        // says whose it was.
        let program = self.view_program_name();
        for action in session.take_view_actions() {
            match action {
                Action::StartView(start) => self.start_view(&session, &start),
                Action::ToView(message) => {
                    if self.program_page_up() {
                        if let Some(handle) = self.page_handle() {
                            handle.guard("a message", || handle.page().message(&message));
                        }
                    } else {
                        if let Some(host) = self.view_host() {
                            host.deliver(&message);
                        }
                        // No module takes it, so the program is not made to wait for one.
                        session.flow().taken(bt_core::Flow::size(&message));
                    }
                }
                Action::DestroyView => self.end_view(),
                Action::Ended(ending) => {
                    // An open that ended before a view ran has no view to name it: whose it
                    // was is what the ledger kept of the view the program had.
                    let whose = program.clone().or_else(|| {
                        no_view_came(&ending)
                            .then(|| self.host().view_mark(self.uuid()))
                            .flatten()
                            .and_then(|mark| mark.program)
                    });
                    self.note_view_end(&ending, whose.as_deref());
                    self.forget_view_that_did_not_open(&ending);
                }
                // The program's listener that shows where a way ends (the browsers' route).
                Action::ProbeConnect { probe, port, token } => {
                    if let Some(browsers) = self.page_browsers() {
                        browsers.probed(self, probe, Ok((port, token)));
                    }
                }
                Action::ProbeFailed { probe, code } => {
                    if let Some(browsers) = self.page_browsers() {
                        browsers.probed(self, probe, Err(code));
                    }
                }
                Action::Consent(consent) => {
                    let app = self.ivars().identity.app_name.clone();
                    let origin = self.view_origin();
                    pencere_view::ask::consent(self, &session, consent, &origin, &app);
                }
                Action::WithdrawConsent(id) => pencere_view::ask::withdraw(self, id),
                // The person's own act in the page (a press, a key): no question.
                Action::Open { target, outside } => self.open_for_page(target, outside),
                Action::OpenLink { link, url, outside } => {
                    let origin = self.view_origin();
                    pencere_view::ask::link(self, &session, link, &url, outside, &origin);
                }
                // The files beside the view's bundle: the session asks, the pane's files do it
                // off the main queue and tell the session what came of it.
                // A file another pane carried is the pane that carried it to write: the read
                // waits until it is whole (`pane_carry`).
                Action::ReadFile {
                    read,
                    handle,
                    offset,
                    length,
                    carried: true,
                } => self.carried_read(read, &handle, offset, length),
                Action::ReadFile {
                    read,
                    handle,
                    offset,
                    length,
                    carried: false,
                } => match self.view_files() {
                    Some(files) => files.read(read, &handle, offset, length),
                    None => session.file_read(read, Err(bt_core::pencere::FileError::Io)),
                },
                // The program of this pane says where a file it carried to another pane is
                // (§8.13): that pane's drop is given the path when it has them all.
                Action::Lent { handle, path, mark } => self.lend_arrived(&handle, path, mark),
                Action::WriteFile {
                    write,
                    handle,
                    offset,
                    bytes,
                    end,
                } => match self.view_files() {
                    Some(files) => files.write(write, &handle, offset, bytes, end),
                    None => session.file_written(write, Err(bt_core::pencere::FileError::Io)),
                },
                Action::AbortWrite { handle } => {
                    if let Some(files) = self.view_files() {
                        files.abort(&handle);
                    }
                }
                // A folder the program builds for an application that asked for it (§8.12): the
                // entries are made, the folder is named and thrown away by the pane's files, off
                // the main queue, and each is answered once, whatever happens to the files.
                Action::MakeEntry {
                    make,
                    folder,
                    parts,
                    entry,
                } => match self.view_files() {
                    Some(files) => files.make_entry(make, &folder, parts, entry),
                    None => session.entry_made(make, Err(bt_core::pencere::EntryError::Io)),
                },
                // The entries the source did not send (`left`) are told to the pane that reads the
                // folder as it is built, with the end of its listing; a folder built for an
                // application has none to tell.
                Action::FinishFolder {
                    finish,
                    folder,
                    left,
                } => match self.view_files() {
                    Some(files) => files.finish_folder(finish, &folder, left),
                    None => session.folder_finished(finish, Err(bt_core::pencere::FileError::Io)),
                },
                // A folder the person gave the view (§8.14): a page of its entries and the files in
                // it are the pane's files' to read, off the main queue, and answered once.
                Action::ListFolder {
                    list,
                    folder,
                    budget,
                } => {
                    // A folder another pane carried is asked of it when this is the first thing the
                    // program asks of it, and is listed as it is built (`pane_carry`).
                    self.carried_folder_listed(&folder);
                    match self.view_files() {
                        Some(files) => files.list_folder(list, &folder, budget),
                        None => session.folder_listed(list, Err(bt_core::pencere::ReadError::Io)),
                    }
                }
                Action::OpenInFolder {
                    open,
                    folder,
                    parts,
                    file,
                } => match self.view_files() {
                    Some(files) => files.open_in_folder(open, &folder, parts, &file),
                    None => session.folder_opened(open, Err(bt_core::pencere::ReadError::Io)),
                },
                Action::LetGo { handles } => {
                    // A file of another pane that was given and is let go of is no longer fetched.
                    self.carried_let_go(&handles);
                    if let Some(files) = self.view_files() {
                        files.let_go(&handles);
                    }
                }
                Action::AbortFolder { folder } => {
                    if let Some(files) = self.view_files() {
                        files.abort_folder(&folder);
                    }
                }
                // The bytes of a file through the folder the pane's host keeps beside the
                // program, each transfer on a thread of its own that tells the session what
                // came of it.
                Action::StageFile {
                    stage,
                    handle,
                    offset,
                    pipe,
                    carried: true,
                } => self.carried_stage(stage, &handle, offset, &pipe),
                Action::StageFile {
                    stage,
                    handle,
                    offset,
                    pipe,
                    carried: false,
                } => match self.view_files() {
                    Some(files) => files.stage(stage, &handle, offset, &pipe),
                    None => session.staged(stage, Err(bt_core::pencere::StageError::Io)),
                },
                Action::FetchFile {
                    fetch,
                    handle,
                    offset,
                    size,
                    pipe,
                } => match self.view_files() {
                    Some(files) => files.fetch(fetch, &handle, offset, size, &pipe),
                    None => session.fetched(fetch, Err(bt_core::pencere::FetchError::Io)),
                },
                Action::Unstage { transfer } => {
                    if let Some(files) = self.view_files() {
                        files.unstage(transfer);
                    }
                }
                Action::ForgetFiles(names) => {
                    if let Some(handle) = self.page_handle()
                        && let Some(images) = handle.page().images()
                    {
                        images.forget(&names);
                    }
                }
                // The panels the page asked for, on the pane's seat; the person's choice goes to
                // the page and then to the session, which may be asked for another.
                Action::Pick { panel, multiple } => self.show_pick(panel, multiple),
                Action::Save { panel, name, .. } => self.show_save(panel, &name),
                _ => {}
            }
        }
        self.wait_for_view(&session);
    }

    /// The questions of the program's view that are up.
    pub(crate) fn view_asking(&self) -> &pencere_view::ask::Asking {
        &self.ivars().view_asking
    }

    /// Who a program's view is asking for: where its program runs and what it is called
    /// ([`TerminalPane::view_whereabouts`]), and what it calls itself once its view is up. The
    /// view's own title is the question's ([`bt_core::pencere::Consent::title`]), not read here.
    fn view_origin(&self) -> bt_shell_common::view_ask::Origin {
        let (place, program) = self.view_whereabouts();
        bt_shell_common::view_ask::Origin {
            place,
            program,
            identity: self.view_identity(),
            path: self.view_path(),
            said: self
                .view_host()
                .and_then(|host| host.program().map(str::to_owned)),
        }
    }

    /// Puts a view that is a Lua script over the terminal: the script the program sent (its
    /// entry, held in the session's store), run in the sandbox by the interpreter that is a
    /// module of the sandbox's and drawn by the link as a page of the kit in place of the grid,
    /// the header's words over it — the ones a web view has, whose button sends ⌃C to the
    /// program. The page is used like a web view is: the pointer, the wheel and the keys go to
    /// it, its filter is a text field of AppKit's and its row menu an `NSMenu`; ⌃C goes to the
    /// program, which ends and takes the view with it. What the script says goes to the program
    /// through the session, and only while the view is open; what the program says reaches the
    /// script as `Action::ToView`.
    ///
    /// A script that cannot be started (its entry is not there) fails the view: the program is
    /// told, and the terminal stays.
    fn start_native_view(&self, session: &Arc<Session>, start: &bt_core::pencere::ViewStart) {
        // A view that opens is not one that waits (the card was answered, or another program's).
        self.drop_view_hold();
        // The crate has one view at a time; a stale one goes first.
        self.end_view();
        let Some(link) = self.link() else {
            session.view_failed("the pane cannot draw a view");
            return;
        };
        let Some((entry, bytes)) = session.view_entry().and_then(|entry| {
            let (_, bytes) = session.serve_view_file(&entry)?;
            Some((entry, bytes))
        }) else {
            eprintln!("bateri: the program's view has nothing to run; the terminal stays");
            session.view_failed("the view's file is not there to run");
            return;
        };
        let ivars = self.ivars();
        let theme = session.theme();
        ivars.page_words.replace(Some(pencere_view::Words::new(
            self.view_strip(start),
            pencere_view::view_icons(start),
            pencere_view::Exit::Quit,
        )));
        let family = ivars.font.borrow().family.clone();
        // Held to the program that opened it: what it says is what the program has the room
        // for, and what it takes of the program's words lets the program say more.
        let limits = bt_shell_common::native_view::ModuleLimits::default();
        let opening = self.page_opening(family.clone(), Some(session.flow()));
        // The images of the page are files of the bundle the program sent, read from the session
        // that keeps them. The `wake` is the one the module has: it only hops to the main queue,
        // so the images' decoder may call it from inside a build.
        // A view whose kind has files (every script bateri opens) is given the person's files
        // and the places they save in; the rule is the host's, and a page has none.
        let files = bt_core::pencere::has_files(start.kind).then(|| self.view_files_for(session));
        let attached = bt_shell_common::native_view::BundleAssets::new(session);
        let assets: Arc<dyn bt_shell_common::native_view::Assets> = Arc::new(match &files {
            Some(files) => attached.with_files(Arc::clone(files)),
            None => attached,
        });
        let (page, handle) = bt_shell_common::native_view::script_page(
            bt_shell_common::native_view::Script {
                path: entry,
                source: bytes.to_vec(),
                bundle: Some(assets),
            },
            limits,
            opening,
            self.page_wake(),
        );
        // The browsers of the page: where the engine is to be had, the page is told it shows them
        // and the frames are drawn where the list says.
        let browsers = crate::browser_install::manager().map(|manager| {
            let browsers = crate::native_browser::PageBrowsers::new(
                manager,
                &ivars.renderer,
                self.browser_wake(),
            );
            handle.page().set_browsers(true);
            handle.set_surfaces(browsers.pictures());
            crate::native_browser::update_in_background();
            browsers
        });
        let fields = self.page_fields(&handle, &theme, family, browsers.clone());
        let area = crate::native_page::pointer_area(self.view());
        ivars.page_up.replace(Some(crate::native_page::Page {
            owner: crate::native_page::Owner::Program,
            handle,
            fields,
            area,
            files,
            browsers,
        }));
        link.set_page(Some(page));
        // The mark of what runs in the pane (the tab's tile).
        self.host().program_changed(ivars.id);
        self.page_changed();
        // And the terminal that carries the pane's bytes remembers it, as for a web view: a
        // bateri that finds the terminal again offers the program a restart of its view.
        self.ivars().view_program.replace(start.program.clone());
        self.host()
            .view_changed(self.uuid(), true, start.program.as_deref());
        crate::dev_fault::view_opened(start.program.as_deref());
    }

    /// Puts the view over the whole terminal — the header over the pane says what it is
    /// ([`TerminalPane::view_head`]): over the terminal's small surfaces (the link label, the
    /// block tip, the jump button) and under the veils, so a pane that is not the keyboard's
    /// dims over its view as it does over its terminal.
    fn start_view(&self, session: &Arc<Session>, start: &bt_core::pencere::ViewStart) {
        if start.kind.is_native() {
            self.start_native_view(session, start);
            if self.program_page_up() {
                // The page is not drawn yet: the pane waits for its first under the cover.
                self.wait_for_page();
            } else if self.end_program_wait() {
                // It could not be started: the terminal's own header again.
                self.host().program_changed(self.ivars().id);
            }
            return;
        }
        // A web view covers the pane from its start: the program the pane was opened for is
        // here, and the header is read again below, with the view's own words in it, or here
        // when the view could not be started.
        let waited = self.end_program_wait();
        // A view that opens is not one that waits (the card was answered, or another program's).
        self.drop_view_hold();
        // The crate has one view at a time; a stale one goes first.
        self.end_view();
        self.sync_view_size();
        let ivars = self.ivars();
        let theme = session.theme();
        let text = self.view_strip(start);
        let Some(host) = ViewHost::start(self.mtm(), session, start, self.bounds(), &theme, &text)
        else {
            session.close_view();
            if waited {
                self.host().program_changed(ivars.id);
            }
            return;
        };
        self.addSubview_positioned_relativeTo(
            host.web(),
            NSWindowOrderingMode::Below,
            Some(&ivars.link_veil),
        );
        // The terminal's frames stop while the view covers it: nothing of them
        // could be seen, and a program that streams under a view would draw them
        // all the same.
        if let Some(link) = ivars.link.get() {
            link.set_visible(false);
        }
        let keyboard = ivars.view.is_first_responder();
        ivars.pencere.replace(Some(host));
        if keyboard {
            self.focus();
        }
        // The tab's tile wears the program's icon now (`view_face`).
        self.host().program_changed(ivars.id);
        // And the terminal that carries the pane's bytes remembers it: a bateri that finds the
        // terminal again offers the program a restart of its view.
        self.ivars().view_program.replace(start.program.clone());
        self.host()
            .view_changed(self.uuid(), true, start.program.as_deref());
        crate::dev_fault::view_opened(start.program.as_deref());
    }

    /// Takes the view down: the keyboard goes back to the terminal if the view
    /// had it (a first responder that leaves the window leaves the window with no
    /// keyboard), and the terminal's frames come back — it is drawn again, with
    /// the screen the program left.
    fn end_view(&self) {
        // A view that waits has no page to take down (the answer to its card takes the hold first,
        // so what ends the view then is the restart's own): its conversation ending, the program
        // closing it or the command ending, is its program gone.
        if self.ivars().view_hold.borrow().is_some() {
            self.end_view_hold();
        }
        self.ivars().view_program.replace(None);
        // A restart waits for the terminal, so a view that ends while it is not there was ended
        // by the person or by the program's own last word: nothing is owed.
        if self.connection().is_passive() {
            self.ivars().view_owed.replace(None);
        }
        if self.program_page_up() {
            // A module's page: down with its header's words and field (the tab hears it), and
            // the terminal's frames come back. What the view had out goes with it, as a web
            // view's does.
            self.view_gone();
            self.take_page_down();
            self.host().view_changed(self.uuid(), false, None);
            return;
        }
        let Some(host) = self.ivars().pencere.take() else {
            return;
        };
        self.view_gone();
        if host.holds_keyboard()
            && let Some(window) = self.window()
        {
            window.makeFirstResponder(Some(self.view()));
        }
        host.close();
        if !self.is_closed()
            && let Some(link) = self.ivars().link.get()
        {
            link.set_visible(self.ivars().seen.get());
        }
        // And the mark of what runs in the pane again.
        self.host().program_changed(self.ivars().id);
        self.host().view_changed(self.uuid(), false, None);
    }

    /// The program's view goes with the pane, whatever it was doing: no
    /// teardown is asked of the view and no frame comes back.
    fn drop_view(&self) {
        if self.program_page_up() {
            self.view_gone();
            self.take_page_down();
        }
        if let Some(host) = self.ivars().pencere.take() {
            self.view_gone();
            host.close();
        }
    }

    /// What was the view's goes with it: the question it asked about a link is taken down — its
    /// answer would open a link for a view that is not there and shut the next view's out.
    fn view_gone(&self) {
        // A view that goes before its first page takes the wait for it along: the terminal is
        // what there is to see.
        if self.ivars().page_wait.get() {
            self.end_program_wait();
        }
        pencere_view::ask::view_ended(self);
        // And the bytes it had in a pipe: the transfers stop and take their pipes and parts.
        if let Some(files) = self.view_files() {
            files.end_transfers();
            // And the files it had promised to the applications a drag of its was let go on.
            files.end_places();
        }
    }

    /// Sets the deadline the conversation's state calls for: one delayed block on
    /// the main queue, which asks for no frame ([`pencere_view`]'s `wait`).
    fn wait_for_view(&self, session: &Arc<Session>) {
        // While the person is asked about access the open waits for them, however
        // long: no deadline of ours runs, and one that was set is cancelled.
        let state = self
            .ivars()
            .view_asking
            .deadline_state(session.view_state());
        let plan = self.ivars().view_waits.borrow_mut().observe(state);
        if let Some((number, delay)) = plan {
            self.after_on_main(number, delay, Self::view_wait_ended);
        }
    }

    /// One delayed block on the main queue, for the wait `number`: it finds the pane again by its
    /// id (the pane may be gone) and calls `ended` with the number, which says whether it is
    /// still the wait that is set.
    fn after_on_main(&self, number: u64, delay: Duration, ended: fn(&TerminalPane, u64)) {
        let Ok(when) = DispatchTime::try_from(delay) else {
            return;
        };
        let (id, lookup) = (self.id(), self.ivars().lookup);
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                ended(&pane, number);
            }
        });
    }

    /// A deadline ran out: if it is still the one that is set, the conversation is
    /// told the time is up and what follows is taken at once.
    fn view_wait_ended(&self, number: u64) {
        let Some(session) = self.session().cloned() else {
            return;
        };
        if !self.ivars().view_waits.borrow_mut().expired(number) {
            return;
        }
        session.view_wait_over();
        self.drain_views();
    }

    /// The program is offered a restart by `restart` (the terminal is shown again by a new bateri;
    /// the connection to it came back): what the screen restored, the messages a view lives on did
    /// not. The offer is a token the program was handed unasked, so it has a time to be taken up
    /// ([`pencere_view`]'s `wait`), and this is the one way to offer it — a call that does not
    /// set the time leaves the token valid for as long as the pane lives.
    fn restart_view_offered(&self, session: &Arc<Session>, restart: fn(&Session)) {
        // A view that waits for the person is not offered a restart: its program is there (this
        // is the place every restart comes to), and the card asks.
        if let Some(hold) = self.ivars().view_hold.borrow_mut().as_mut() {
            hold.held_back = true;
            self.want_view_card(hold);
            return;
        }
        restart(session);
        self.ivars().view_waits.borrow_mut().restart_offered();
        self.wait_for_view(session);
    }

    /// The pane's view waits for the person ([`Self::view_hold`]): written beside the terminal of
    /// this Mac that carries the pane's bytes, where it stays until the card is answered. The card
    /// is up once the program is known to be there ([`Self::restart_view_offered`]).
    fn hold_view(&self, program: Option<String>, why: Why, to_program: bool) {
        self.ivars().view_hold.replace(Some(ViewHold {
            program,
            why,
            to_program,
            held_back: false,
        }));
        self.host().view_waits(self.uuid(), Some(wait_of(why)));
    }

    fn want_view_card(&self, hold: &ViewHold) {
        self.host().view_notice_wanted(
            self.id(),
            NoticeCard::for_waiting_view(hold.program.as_deref(), hold.why),
        );
    }

    /// The person answered the card: the program is offered its view's restart, by the way the
    /// offer was held back.
    pub(crate) fn reopen_view(&self) {
        let Some(hold) = self.ivars().view_hold.take() else {
            return;
        };
        // The ledger stops saying the view waits: if the program takes the offer, its view opens and
        // says what is open; if there is none to take it, nothing would say the card back.
        self.host().view_waits(self.uuid(), None);
        let Some(session) = self.session().cloned() else {
            return;
        };
        if hold.to_program {
            self.restart_view_offered(&session, Session::restart_view_to_program);
        } else {
            self.restart_view_offered(&session, Session::restart_view);
        }
    }

    /// A waiting view's program is gone while its card is up: a shell is in front of the terminal
    /// again, as the news of it says ([`Self::server_program_changed`]: the server's word, or
    /// kablo's of this Mac's terminal). Only the news: what kablo last said of this Mac's terminal
    /// is not known to be newer than the view's own start (a program that has just started is
    /// still "zsh" for a moment), and a card that went because of a stale word leaves a view
    /// nobody opens again.
    fn check_view_hold(&self) {
        if !self
            .ivars()
            .view_hold
            .borrow()
            .as_ref()
            .is_some_and(|hold| hold.held_back)
        {
            return;
        }
        let gone = match self.host().kept_terminal(self.uuid()) {
            Some(shown) => {
                shown.program_fresh && shown.program.as_deref().is_some_and(program::is_shell_name)
            }
            None => self
                .host()
                .local_program(self.uuid())
                .is_some_and(|name| program::is_shell_name(&name)),
        };
        if gone {
            self.end_view_hold();
        }
    }

    /// What the program that opened the view up calls itself.
    /// A view ended, or its open did: one line in the log with why, and whose (the pane and the
    /// program), so that a view that went is found by when whatever ended it, and not only when
    /// its page failed. That failure has said its line already, with the words it failed with
    /// ([`PageHost::ended`]), and is not said twice.
    fn note_view_end(&self, ending: &bt_core::pencere::Ending, program: Option<&str>) {
        self.carried_ended();
        self.copied_ended();
        let said = self.ivars().view_end_said.replace(false);
        if said
            && matches!(
                ending.why,
                bt_core::pencere::Ended::Failed { code: "view", .. }
            )
        {
            return;
        }
        eprintln!(
            "{}",
            view_ended_line(
                &bt_shell_common::clock::stamp(),
                ending,
                self.uuid().as_str(),
                program,
            )
        );
    }

    pub(crate) fn view_program_name(&self) -> Option<String> {
        self.ivars().view_program.borrow().clone()
    }

    /// The page that is up failed ([`PageHandle::guard`]: a panic, or an Objective-C exception, in
    /// the page's code or in what runs for it). Said from where it was caught, the
    /// page's code and its borrows and AppKit's own frames on the stack: nothing is taken down
    /// here, on that stack. The page goes on a later turn of the main queue.
    fn page_failed(&self, words: &str) {
        if self.ivars().page_failure.replace(true) {
            return;
        }
        eprintln!(
            "bateri: the view of {:?} stopped: {words}",
            self.view_program_name()
        );
        let (id, lookup) = (self.ivars().id, self.ivars().lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.take_failed_page_down();
            }
        });
    }

    /// The page that failed is taken down, nothing of it on the stack now: its AppKit views are
    /// let go of — never used again, whatever state a caught exception left them in — and the
    /// terminal is the pane's again. A program's view is the program's still: it was not told
    /// anything (no `closed`), the ledger still says its view is open, and the pane holds it
    /// behind the card that says it stopped, as it holds one after an unexpected quit
    /// ([`TerminalPane::reopen_view`] opens it again). What the program says to the view meanwhile
    /// is taken and not answered ([`TerminalPane::drain_views`]).
    fn take_failed_page_down(&self) {
        self.ivars().page_failure.set(false);
        // Only a page that failed: the one that did may be gone already (its view ended and
        // another began before this turn), and the one that is up is whole.
        if self.is_closed() || !self.page_handle().is_some_and(|handle| handle.failed()) {
            return;
        }
        let program = self.program_page_up();
        let name = self.view_program_name();
        // Taking down is AppKit's work on views that failed once: it is guarded too, and what it
        // cannot let go of is let go of without being used, not given to the process to die of.
        let down = bt_shell_common::native_view::contained(|| {
            if program {
                self.view_gone();
            }
            self.take_page_down();
        });
        if let Err(words) = down {
            eprintln!("bateri: the page that failed could not be taken down whole: {words}");
            let _ = bt_shell_common::native_view::contained(|| {
                drop(self.ivars().page_up.take());
            });
        }
        // A field that held the keyboard may have taken it with it, before it was a field in
        // editing: nothing holds the keyboard then, and the card's ⌃C goes to the terminal.
        if let Some(window) = self.window()
            && window.firstResponder().is_none_or(|responder| {
                std::ptr::eq(
                    Retained::as_ptr(&responder).cast::<()>(),
                    Retained::as_ptr(&window).cast::<()>(),
                )
            })
        {
            window.makeFirstResponder(Some(self.view()));
        }
        if !program {
            return;
        }
        self.hold_view(name, Why::Stopped, false);
        if let Some(hold) = self.ivars().view_hold.borrow_mut().as_mut() {
            hold.held_back = true;
        }
        if let Some(hold) = self.ivars().view_hold.borrow().as_ref() {
            self.want_view_card(hold);
        }
        self.host().program_changed(self.ivars().id);
    }

    /// No view came of an open or of a restart's offer ([`no_view_came`]: the terminal refused
    /// the open, its files were late, it failed; the program let the offer pass): the program has
    /// no view, whatever the ledger kept of one from before the terminal was shown again. The
    /// ledger forgets it, so the program is not offered its view again at the next launch, where
    /// what is in front of the terminal by then may be another program (the editor a program fell
    /// back to), which would read the offer as keys. A program that opens again writes it again.
    ///
    /// Not while something of a view is up or waits behind its card: that end is another open's,
    /// and the view the ledger knows goes on. Nor while the terminal is away or its program is owed
    /// a restart ([`Self::owe_view`]): an offer that runs out then was not let pass, and is made
    /// again when the terminal is back.
    fn forget_view_that_did_not_open(&self, ending: &bt_core::pencere::Ending) {
        if !no_view_came(ending)
            || self.program_page_up()
            || self.view_host().is_some()
            || self.ivars().view_hold.borrow().is_some()
            || self.ivars().view_owed.borrow().is_some()
            || self.connection().is_passive()
        {
            return;
        }
        self.host().view_changed(self.uuid(), false, None);
    }

    /// A view opens: nothing waits any more, and the card goes. The ledger is told by the opening
    /// itself ([`PaneHost::view_changed`]).
    fn drop_view_hold(&self) {
        if self.ivars().view_hold.take().is_some() {
            self.host().view_notice_dropped(self.id());
        }
    }

    /// What waited is over: the program ended (or another program's view opened), so the card goes
    /// and the ledger forgets the view. Whether there was anything to forget.
    fn end_view_hold(&self) -> bool {
        if self.ivars().view_hold.take().is_none() {
            return false;
        }
        self.host().view_notice_dropped(self.id());
        self.host().view_changed(self.uuid(), false, None);
        true
    }

    /// The restart owed to the program of a terminal a server keeps (`view_owed`), decided by
    /// [`owed_offer`] when the server's word can have come: the connection's edge, the terminal's
    /// and its program's. The server says what is in front of a terminal right after it is
    /// attached and before any of its output, so the word is the one thing about the terminal
    /// that is not from before the break. It is paid once: an offer that goes nowhere is owed
    /// again when the connection is found gone ([`Self::owe_view`]). What cannot be told is a
    /// program that exits in the moment the offer is on its way: the offer is then typed at the
    /// shell, unrun, as any word to a program can be (§6.2).
    fn offer_owed_view(&self) {
        let Some(owed) = self.ivars().view_owed.borrow().clone() else {
            return;
        };
        let Some(shown) = self.host().kept_terminal(self.uuid()) else {
            return;
        };
        // What is told on the way to the pane is not there for it yet: its edge asks again.
        if self.connection().is_passive() {
            return;
        }
        let session = self.session().cloned();
        let view = session.as_ref().and_then(|session| session.view_state());
        let decided = owed_offer(&owed, &shown, view);
        if decided != Owed::Wait {
            self.ivars().view_owed.replace(None);
        }
        let Some(session) = session else {
            return;
        };
        match decided {
            Owed::Offer => self.restart_view_offered(&session, Session::restart_view_to_program),
            Owed::ProgramGone => {
                session.view_program_gone();
                self.end_view_hold();
            }
            Owed::Forget => {
                self.end_view_hold();
            }
            Owed::Wait => {}
        }
    }

    /// Tells the conversation how big the view's container is: the whole pane, in CSS pixels,
    /// which are points. The same size is not told twice.
    fn sync_view_size(&self) {
        let Some(session) = self.session() else {
            return;
        };
        if !session.hosts_views() {
            return;
        }
        // The view's area is the whole pane.
        let size = pencere_view::content_size(self.bounds());
        let size_pair = (size.width, size.height);
        if size.width == 0 || size.height == 0 || size_pair == self.ivars().view_size.get() {
            return;
        }
        self.ivars().view_size.set(size_pair);
        session.set_view_size(size);
    }

    /// What the header over the view of `start` says: where the program runs
    /// ([`TerminalPane::view_whereabouts`]) and what it is called — what the program calls
    /// itself, else what the pane read —, with the view's title: what the program calls the
    /// view (`view_strip::strip`). Both words are the crate's, cleaned.
    fn view_strip(&self, start: &bt_core::pencere::ViewStart) -> view_strip::Strip {
        let (place, program) = self.view_whereabouts();
        view_strip::strip(
            start.title.as_deref(),
            place.as_deref(),
            view_strip::program_name(pencere_view::said_program(start), program.as_deref()),
        )
    }

    /// What tells the program in front of this pane from another that is run the same way, for
    /// the answers the person gives about it (`bt_shell_common::view_ask::Origin::identity`):
    /// the process table's name for it, and for `node` and `python` the script — never what the
    /// program says of itself. `None` where it is not known: a pane that shows a terminal a
    /// server keeps or a plain `ssh` (the process table there is `ssh`'s), and a program that
    /// is an interpreter running no script. An answer is then not kept.
    fn view_identity(&self) -> Option<String> {
        let (parent, child) = self.view_program()?;
        identity::kept_name(parent, child, &SystemTable)
    }

    /// Where that program was run from, as full paths from the process table (the file it
    /// executed; for `node` and `python` the script): what an answer is kept by with its name
    /// ([`TerminalPane::view_identity`]), because a name is not who a program is — two
    /// `node index.js` in two directories, or a `containers` earlier in `PATH`, share one.
    /// `None` where the name is not known, and where the table gives no full path.
    fn view_path(&self) -> Option<String> {
        let (parent, child) = self.view_program()?;
        identity::kept_path(parent, child, &SystemTable)
    }

    /// The pane's shell and child, where the process table is the program's: not a pane that
    /// shows a terminal a server keeps or a plain `ssh` (the table there is `ssh`'s).
    fn view_program(&self) -> Option<(ShellParent, u32)> {
        if self.host().kept_terminal(self.uuid()).is_some()
            || self.session()?.remote_target().is_some()
        {
            return None;
        }
        Some((
            *self.ivars().shell_parent.get()?,
            self.session()?.child_pid()?,
        ))
    }

    /// Where the program that showed the view runs (the server's name; `None` on this Mac)
    /// and what it is called (`None` when nothing here knows). A pane that shows a terminal
    /// a server keeps has both from the server's own word; a plain `ssh` knows the place
    /// and not the program (the process table shows `ssh`); a local pane's program is the
    /// first of the jobs in front of its shell.
    /// The server of the terminal the pane shows, in the word the header over a program's
    /// view names it by ([`TerminalPane::view_whereabouts`]): what a pane opened from this one
    /// for a program on the same server says of it before the program does, so the two
    /// headers say the place the same way. `None` in a pane that shows no terminal a server
    /// keeps.
    pub(crate) fn kept_host(&self) -> Option<String> {
        self.host().kept_terminal(self.uuid()).map(|kept| kept.host)
    }

    fn view_whereabouts(&self) -> (Option<String>, Option<String>) {
        if let Some(kept) = self.host().kept_terminal(self.uuid()) {
            let program = kept
                .program
                .clone()
                .filter(|name| !name.is_empty() && !program::is_shell_name(name));
            return (Some(kept.host), program);
        }
        if let Some((_, target, _)) = self.session().and_then(|session| session.remote_target()) {
            return (Some(target.label().into_owned()), None);
        }
        match self.foreground() {
            Foreground::Running(names) => (None, names.into_iter().next()),
            Foreground::Idle => (None, None),
        }
    }

    /// ⌃C in the view: the interrupt reaches the program (the header's "Quit ⌃C" is this).
    pub(crate) fn interrupt_program(&self) {
        self.signal_program(pencere_view::INTERRUPT);
    }

    /// A signal character of the tty (⌃C, ⌃\, ⌃Z) in the view: it reaches the program under
    /// the same rule as the terminal's keys ([`TerminalPane::hold_input`]: a pane waiting for
    /// its connection holds it). The session writes it ahead of the view's words and drops the
    /// ones that wait, as the protocol asks (§4.8).
    pub(crate) fn signal_program(&self, character: u8) {
        if self.hold_input(false) {
            return;
        }
        if let Some(session) = self.session() {
            session.write(&[character]);
            // The person asked the program to quit, whichever way: ⌃C, ⌃\, ⌃Z, the header's Quit
            // (`interrupt_program`). With the end of its command said in the stream, the program
            // is gone and the view ends; a stream cannot end it alone (§10.3, §14).
            session.ask_program_to_quit();
        }
    }

    /// Whether the keyboard is in this pane: in its terminal, in one of the fields of its page, or
    /// in the web view of its program. What a program asks of the keyboard (a page's `keyboard`,
    /// `bateri split --focus`) is let through only where the person already is: a program that
    /// asks from a pane they are not in would otherwise take the keyboard, and what they type,
    /// from the pane they are in.
    pub(crate) fn holds_keyboard(&self) -> bool {
        self.view().is_first_responder()
            || self
                .ivars()
                .page_up
                .borrow()
                .as_ref()
                .is_some_and(|page| page.fields.typing())
            || self
                .ivars()
                .pencere
                .borrow()
                .as_ref()
                .is_some_and(|host| host.holds_keyboard())
    }
}

/// Pane-level actions and scrollback search — the menu
/// selectors and the search panel's controls land here.
impl TerminalPane {
    /// Remote state or title changed: first the upload queue's connection edge
    /// ([`TerminalPane::check_upload_connection`]; if ssh closed the waiting
    /// ones are cancelled), then the owner
    /// re-reads the title and the tab's label ([`PaneHost::title_changed`]).
    pub(crate) fn remote_or_title_changed(&self) {
        self.remote_edge();
        self.apply_connection();
        // The remote edge moves the alternate screen's share too (a remote vim
        // keeps the status bar); a no-op unless the answer changed.
        self.alt_screen_did_change();
        self.host().title_changed(self.ivars().id);
    }

    /// The remote state's edge, from both of its paths — the probe
    /// ([`TerminalPane::remote_or_title_changed`]) and the title news that
    /// carries `C`/`D`/`A`'s deletion: the upload queue's connection, then the
    /// load indicator's generation.
    pub(crate) fn remote_edge(&self) {
        self.check_upload_connection();
        self.sync_server_shell();
        self.sync_server_door();
        self.sync_ssh_session();
        self.sync_stats_generation();
        // The server session ended, or the pane is not a server pane any more: its
        // helper ssh is not held open until idle.
        if self.server_target().is_none() {
            self.remote_helper().borrow_mut().close();
        }
        self.refresh_stage();
        self.offer_owed_view();
        self.warm_removal_key();
    }

    /// The folder the pane's programs are offered, for the bytes of a file to cross through: the
    /// account's, when the pane shows a terminal a server keeps (and its folder is made); none
    /// when an `ssh` of the user's own is in front, whose machine bateri keeps no folder on and
    /// runs nothing on; this Mac's otherwise. **The one place that decides it**, and it asks
    /// [`TerminalPane::server_target`] before it asks what the host has: a folder offered for a
    /// machine that is not the program's is a pipe made where the program is not.
    fn stage_offer(&self) -> Option<bt_shell_common::stage::Offered> {
        if let Some((_, target, _)) = self.server_target() {
            let shown = self.host().kept_terminal(self.uuid())?;
            let folder = self.host().stage_account(&shown.account)?;
            let reach = Arc::new(bt_shell_common::stage::Through::new(
                self.served(&target),
                target,
            ));
            return bt_shell_common::stage::Offered::server(&folder, reach);
        }
        // A terminal a server keeps whose connection the pane has not found yet (a restarted
        // bateri's first `hello` comes before the probe has): not this Mac's folder, and not yet
        // the server's. The edge offers it when the probe has found it.
        if self.host().kept_terminal(self.uuid()).is_some() {
            return None;
        }
        // Only a plain `ssh` is a machine other than this Mac's with no folder of bateri's.
        if self
            .session()
            .is_some_and(|session| session.remote_target().is_some())
        {
            return None;
        }
        self.host().stage_folder(self.uuid())
    }

    /// The folder the pane's programs were offered, which a program's proof of its machine is read
    /// against ([`crate::pane_carry`]): none where the pane's machine has no folder of bateri's.
    pub(crate) fn stage_dir(&self) -> Option<bt_core::pencere::StageDir> {
        self.ivars()
            .stage
            .borrow()
            .as_ref()
            .map(|offered| offered.dir.clone())
    }

    /// Offers the programs the folder they are due now ([`TerminalPane::stage_offer`]) if it is
    /// not the one they were offered: a program that starts after this finds it in its
    /// `welcome`, and a view that is open keeps the way it began with.
    pub(crate) fn refresh_stage(&self) {
        let offered = self.stage_offer();
        if *self.ivars().stage.borrow() == offered {
            return;
        }
        self.ivars().stage.replace(offered.clone());
        if let Some(session) = self.session() {
            session.offer_stage(offered.map(|offered| offered.dir));
        }
    }

    /// The remote edge's half for the dock: `rasp` is the door to the server's card exactly
    /// while the pane is a server pane ([`Self::server_target`]) — written both ways, so a
    /// terminal that goes (the holder was refused after it was admitted and the pane runs the
    /// plain `ssh`, whose process-table target is the same) closes it again. The ssh's
    /// generation is only the session's own gate for the write, which is why this asks the
    /// session for its target: the *rule* is `server_target`'s.
    fn sync_server_door(&self) {
        let Some(session) = self.session() else {
            return;
        };
        let Some((command, ..)) = session.remote_target() else {
            return;
        };
        session.set_server(command, self.server_target().is_some());
    }

    /// The remote edge's half for the masters: an ended
    /// remote session is reported to the registry — our master to the host
    /// ends with the last pane's session — and a new one is registered and,
    /// while the user's ssh still asks (a host key, a password), the login
    /// probe is armed.
    fn sync_ssh_session(&self) {
        let current = self.server_target();
        let previous = self.ivars().ssh_session.get();
        if previous == current.as_ref().map(|(command, ..)| *command) {
            return;
        }
        let masters = self.ivars().masters.as_ref();
        if previous.is_some()
            && let Some(masters) = masters
        {
            masters.session_ended(self.id());
        }
        self.ivars()
            .ssh_session
            .set(current.as_ref().map(|(command, ..)| *command));
        let Some((_, target, _)) = current else {
            return;
        };
        if let Some(masters) = masters {
            masters.session_started(self.id(), &target);
        }
        match self
            .session()
            .and_then(|session| jobs::remote_login(session))
        {
            Some(command) => self.note_login(command),
            None => self.ivars().wake.login_probe.rearm(),
        }
    }

    /// The login probe's check: `true` while the user's ssh has not
    /// logged in — the probe re-arms. Logged in: the background jobs may
    /// connect now, the load indicator starts. Not remote any more: done.
    pub(crate) fn login_check(&self) -> bool {
        let Some(session) = self.session() else {
            return false;
        };
        let Some((command, ..)) = self.server_target() else {
            return false;
        };
        if jobs::remote_login(session) == Some(command) {
            self.sync_stats_generation();
            self.note_login(command);
            return false;
        }
        true
    }

    /// The remote session `command` got past its login: when it is
    /// the wrapped `ssh` the probe found ([`WrapProof`]), its attempt is marked
    /// logged in ([`bt_shell_common::ssh_wrap::mark_login`], a file on a
    /// thread of its own) — the fallback then reads a 255 as an endpoint that
    /// refused our command, not as ssh's own error. Once per generation; a timed run marks nothing.
    fn note_login(&self, command: u64) {
        if self.ivars().run.is_some() {
            return;
        }
        let nonce = {
            let mut proof = self.ivars().wrap_proof.borrow_mut();
            let Some((wrapped, nonce, _)) = proof.wrapped.as_ref() else {
                return;
            };
            if *wrapped != command || proof.login == Some(command) {
                return;
            }
            let nonce = nonce.clone();
            proof.login = Some(command);
            nonce
        };
        let spawned = std::thread::Builder::new()
            .name("remote login".into())
            .spawn(move || {
                if let Some(home) = crate::child::home() {
                    let path = crate::remote_hosts_path(&home);
                    for _ in 0..POSIX_ATTEMPTS {
                        if bt_shell_common::ssh_wrap::mark_login(&path, &nonce).is_ok() {
                            return;
                        }
                    }
                }
            });
        if spawned.is_err() {
            self.ivars().wrap_proof.borrow_mut().login = None;
        }
    }

    /// Edit ▸ Find ▸ Find… (⌘F): opens the panel, focuses the field and selects
    /// its text; if the panel is open, only focus and selection.
    /// If the pane has no query the field fills with the find pasteboard's text.
    pub(crate) fn find(&self) {
        self.open_search(true);
    }

    /// Opens the panel with `text` as the query ("Find … in This Pane" in the command palette):
    /// the field is focused with the text selected, and the matches are shown.
    pub(crate) fn find_text(&self, text: &str) {
        self.search_bar().set_text(text);
        self.open_search(true);
    }

    /// Edit ▸ Find ▸ Find Next (⌘G): the previous, **older** match.
    pub(crate) fn find_next(&self) {
        self.search_step(SearchDirection::Older);
    }

    /// Edit ▸ Find ▸ Find Previous (⇧⌘G): the newer match.
    pub(crate) fn find_previous(&self) {
        self.search_step(SearchDirection::Newer);
    }

    /// Edit ▸ Clear to Start (⌘K): deletes the screen and the
    /// scrollback, the current block stays — `Session::clear_to_start`. No
    /// byte goes to the shell; on the alternate screen the item is grey and
    /// the call is a no-op anyway.
    pub(crate) fn clear_to_start(&self) {
        if let Some(session) = self.session()
            && session.clear_to_start()
        {
            // The terminals behind the pane forget theirs too: a bateri that finds them again
            // does not give back the lines that were cleared.
            self.host().forget_past(self.uuid());
        }
    }

    /// Edit ▸ Clear Scrollback (⌥⌘K): scrollback only —
    /// `Session::clear_scrollback`.
    pub(crate) fn clear_scrollback(&self) {
        if let Some(session) = self.session()
            && session.clear_scrollback()
        {
            self.host().forget_past(self.uuid());
        }
    }

    /// View ▸ Scroll to Top (⌘Home): the start of the scrollback. There is no
    /// new scroll API in `bt-core`: `scroll_page`'s
    /// `saturating_mul` clamps `i32::MAX` pages to the end of the scrollback.
    pub(crate) fn scroll_to_top(&self) {
        self.scroll_pages(i32::MAX);
    }

    /// View ▸ Scroll to Bottom (⌘End): the bottom — `scroll_locked` goes down
    /// to the bottom by the fill-band rule.
    pub(crate) fn scroll_to_bottom(&self) {
        self.scroll_pages(-i32::MAX);
    }

    /// View ▸ Page Up (⌘PgUp): Shift+PgUp's path.
    pub(crate) fn page_up(&self) {
        self.scroll_pages(1);
    }

    /// View ▸ Page Down (⌘PgDn): Shift+PgDn's path.
    pub(crate) fn page_down(&self) {
        self.scroll_pages(-1);
    }

    /// Shell ▸ Cancel Upload (⌘.): this pane's whole upload queue, asking first
    /// if the flowing item has run long ([`TerminalPane::request_stop`]).
    pub(crate) fn cancel_uploads(&self) {
        self.request_stop(true);
    }

    /// View ▸'s four scrolls: `Session::scroll_page`'s path (the very same as
    /// Shift+PgUp/PgDn) — the fraction is reset, the glide generation goes up,
    /// the fill-band rule is in `scroll_locked`. `None` on the alternate screen
    /// and the items are grey anyway; the answer only gates the scroll bar's
    /// poke — a page scroll shows the bar, at either end too.
    fn scroll_pages(&self, pages: i32) {
        if let Some(session) = self.session()
            && session.scroll_page(pages).is_some()
        {
            self.poke_scrollbar();
        }
    }

    /// Shows the transfer line on the card a pane with no dock has ([`UploadCard`]), or takes
    /// the card down (`None`, or the pane has a dock: its row says it). The card is born on the
    /// first line it shows, painted with the session's theme.
    pub(crate) fn show_upload_card(&self, line: Option<&Transfer>) {
        let reduce = self.ivars().reduce_motion.get();
        let line = line.filter(|_| !self.has_dock());
        if line.is_none() {
            if let Some(card) = self.ivars().upload_card.get() {
                card.show(None, reduce);
            }
            return;
        }
        let card = self.ivars().upload_card.get_or_init(|| {
            // Inside the pane, right above the view that carries the Metal layer, as the find
            // panel is: under the veils, which dim it with the pane. Its button's target is the
            // pane (`cancelUpload:`), held weakly; the pane holds the card.
            let card = UploadCard::new(self.mtm(), self, self.view(), self);
            if let Some(session) = self.session() {
                card.paint(&session.theme());
            }
            card
        });
        card.show(line, reduce);
    }

    /// The transfer ended `finish`'s way: the card's fill plays its end, as the tab's does.
    pub(crate) fn end_upload_card(&self, finish: crate::tabs::Finish) {
        if let Some(card) = self.ivars().upload_card.get() {
            card.end(finish, self.ivars().reduce_motion.get());
        }
    }

    /// The search panel — built on the first call, painted with the theme.
    fn search_bar(&self) -> &SearchBar {
        self.ivars().search.get_or_init(|| {
            // The panel is inside the pane, a sibling of the view that carries
            // the Metal layer (the pane is that very container). The field's
            // delegate and the controls' target are
            // the pane — both weak, the pane holds the panel.
            let bar = SearchBar::new(
                self.mtm(),
                self,
                self.view(),
                self,
                ProtocolObject::from_ref(self),
            );
            if let Some(session) = self.session() {
                let theme = session.theme();
                bar.paint(&theme, theme.is_dark());
            }
            bar
        })
    }

    /// Opens the panel (leaves it in place if open) and applies the query; if
    /// `focus`, focuses the field and selects its text (⌘F).
    /// `true` if the query was given to the session in this call ([`TerminalPane::apply_search`]).
    fn open_search(&self, focus: bool) -> bool {
        let bar = self.search_bar();
        if bar.query().text.is_empty()
            && let Some(text) = find_pasteboard_text()
        {
            bar.set_text(&text);
        }
        bar.show(!self.ivars().reduce_motion.get());
        // A card in the corner steps down under the panel.
        self.corner_card_moved();
        if focus && let Some(window) = self.window() {
            window.makeFirstResponder(Some(bar.field()));
            // SAFETY: the sender is optional; the field's own action.
            unsafe { bar.field().selectText(None) };
        }
        self.apply_search()
    }

    /// If the query of the field and switches changed, gives it to the
    /// session, reveals the current match and writes the label; `true` if it
    /// gave. The same query is a no-op.
    fn apply_search(&self) -> bool {
        let (Some(bar), Some(session)) = (self.ivars().search.get(), self.session()) else {
            return false;
        };
        if !bar.is_shown() {
            return false;
        }
        let query = bar.query();
        if !bar.take_change(&query) {
            return false;
        }
        let status = session.set_search(&query);
        self.ivars().search_status.set(status);
        let report = if status == SearchStatus::Ready {
            let report =
                session.search_reveal(self.search_cover(), self.ivars().smooth_scroll.get());
            // An applied query is search navigation: the bar shows where the
            // current match sits in the history, whether or not the reveal had
            // to move the window to reach it.
            self.poke_scrollbar();
            report
        } else {
            SearchReport::default()
        };
        bar.set_count(status, report);
        self.kick_search();
        true
    }

    /// Sets up the indexes' driver: one chunk on the next turn of the main
    /// queue. A no-op if already set up, or if neither index has work — the
    /// panel is closed or its query is not a pattern to count, and the block
    /// marks are not wanted.
    ///
    /// Its callers: a query change, navigation (a new match whose order is
    /// unknown may want another pass) and the scrollback news
    /// ([`Wake::search_changed`]) — the last one in a background tab too.
    ///
    /// **One latch, two indexes**: the same driver steps the scroll bar's
    /// block index while its marks are wanted
    /// ([`TerminalPane::refresh_marks_wanted`]) — its callers are the marks
    /// becoming wanted and the frame's news (`Wake::blocks_changed`). Each
    /// index says when it is done; the latch drops when both are.
    pub(crate) fn kick_search(&self) {
        if !(self.search_wants_steps() || self.ivars().marks_wanted.get())
            || self.ivars().driving.replace(true)
        {
            return;
        }
        self.schedule_chunk();
    }

    /// Whether the search's count has steps to take: the panel is shown and
    /// its query is a pattern to count.
    fn search_wants_steps(&self) -> bool {
        self.ivars().search.get().is_some_and(SearchBar::is_shown)
            && self.ivars().search_status.get() == SearchStatus::Ready
    }

    /// One turn of the driver onto the main queue: the pane is found by id
    /// (`ShellWake`'s pattern), the job drops for a pane that closed.
    fn schedule_chunk(&self) {
        let (id, lookup) = (self.ivars().id, self.ivars().lookup);
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.drive_chunk();
            }
        });
    }

    /// One turn of the driver: a chunk of each index that has work, then
    /// set up again for the next turn while either has more — key events
    /// slip in between turns. The next turn comes at once, but for an
    /// unfinished block index while output streams: then a display frame
    /// later ([`BLOCK_PACE`]), a step a frame.
    fn drive_chunk(&self) {
        let search_done = self.search_chunk();
        let (blocks_done, streaming) = self.blocks_chunk();
        if search_done && blocks_done {
            self.ivars().driving.set(false);
        } else if search_done && streaming {
            self.schedule_chunk_paced();
        } else {
            self.schedule_chunk();
        }
    }

    /// [`TerminalPane::schedule_chunk`] a display frame later; at once if the
    /// delay cannot be told.
    fn schedule_chunk_paced(&self) {
        let Ok(when) = DispatchTime::try_from(BLOCK_PACE) else {
            self.schedule_chunk();
            return;
        };
        let (id, lookup) = (self.ivars().id, self.ivars().lookup);
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.drive_chunk();
            }
        });
    }

    /// A chunk of the count and the label; `true` → done. The stop
    /// condition is the core's `complete` (the pass is done **and** no
    /// pending scrollback news), the panel closing or the search being dropped.
    fn search_chunk(&self) -> bool {
        if !self.search_wants_steps() {
            return true;
        }
        let (Some(bar), Some(session)) = (self.ivars().search.get(), self.session()) else {
            return true;
        };
        let Some(report) = session.search_step() else {
            return true;
        };
        // A pass reached the top with other rows: the scroll bar's marks of
        // the whole history changed, and the step itself asks for no frame.
        if report.marks_changed
            && let Some(link) = self.link()
        {
            link.marks_changed();
        }
        bar.set_count(self.ivars().search_status.get(), report);
        report.complete
    }

    /// A step of the block index; `true` → done (the marks are not wanted,
    /// or every row is looked at and no news waits), and whether output is
    /// streaming. A different picture asks for the frame that draws it
    /// through the link — only while a bar is up to show it
    /// (`bt_gpu::DisplayLink::marks_changed`).
    ///
    /// **The pace is the index's own**, not the driver's: while output
    /// streams an unfinished index steps at most once per [`BLOCK_PACE`]
    /// however often the search's count turns the driver — a turn inside
    /// the pace skips the step and answers "not done, streaming".
    fn blocks_chunk(&self) -> (bool, bool) {
        let ivars = self.ivars();
        if !ivars.marks_wanted.get() {
            return (true, false);
        }
        if ivars
            .block_paced
            .get()
            .is_some_and(|at| at.elapsed() < BLOCK_PACE)
        {
            return (false, true);
        }
        let Some(report) = self.session().and_then(|session| session.block_step()) else {
            return (true, false);
        };
        if report.marks_changed
            && let Some(link) = self.link()
        {
            link.marks_changed();
        }
        ivars
            .block_paced
            .set((report.streaming && !report.complete).then(Instant::now));
        (report.complete, report.streaming)
    }

    /// ⏎ / ⌘G / ⇧⏎ / ⇧⌘G: if the panel is closed it is opened first (focus
    /// stays in place), then the next match.
    ///
    /// If the opening gave the query **again** (Esc had closed the search) the
    /// step is that selection itself: `set_search` chose and revealed the
    /// nearest match and one more step on top would make ⇧⌘G wrap to the
    /// oldest.
    fn search_step(&self, direction: SearchDirection) {
        if self.open_search(false) {
            return;
        }
        let (Some(bar), Some(session)) = (self.ivars().search.get(), self.session()) else {
            return;
        };
        let status = self.ivars().search_status.get();
        if status != SearchStatus::Ready {
            return;
        }
        let report = session.search_next(
            direction,
            self.search_cover(),
            self.ivars().smooth_scroll.get(),
        );
        // A search jump is scrolling input: the bar shows where it landed.
        self.poke_scrollbar();
        bar.set_count(status, report);
        if !report.complete {
            self.kick_search();
        }
    }

    /// Esc and the close button: the panel goes away, **the
    /// window stays in place**, the current match becomes the grid's selection
    /// and the keyboard returns to the terminal. The query stays in the field.
    pub(crate) fn close_search(&self) {
        let Some(bar) = self.ivars().search.get() else {
            return;
        };
        // ...and goes back up when the panel is gone: when it has faded out, not before (it
        // would stand over the panel while it fades). Where nothing fades the corner is free now.
        let pane = WeakId::new(self);
        bar.hide(!self.ivars().reduce_motion.get(), move || {
            if let Some(pane) = pane.load() {
                pane.corner_card_moved();
            }
        });
        self.corner_card_moved();
        bar.forget_applied();
        if let Some(session) = self.session() {
            session.select_search_match();
            session.clear_search();
        }
        self.ivars().search_status.set(SearchStatus::Empty);
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self.view()));
        }
    }

    /// Edit ▸ Find ▸ Use Selection for Find (⌘E): the selection's
    /// first line (grid or dock) becomes the query — escaped in regex mode —,
    /// is written to the find pasteboard and the panel opens with the field focused.
    pub(crate) fn use_selection_for_find(&self) {
        let Some(text) = self.session().and_then(|session| session.selection_text()) else {
            return;
        };
        let bar = self.search_bar();
        let Some(query) = selection_query(&text, bar.regex()) else {
            return;
        };
        bar.set_text(&query);
        // The pasteboard carries **plain** text: other applications do not know regex mode.
        if let Some(plain) = selection_query(&text, false) {
            // SAFETY: a constant name AppKit exposes, lives for the whole process.
            let name = unsafe { NSPasteboardNameFind };
            clipboard::copy(&NSPasteboard::pasteboardWithName(name), Some(plain));
        }
        self.open_search(true);
    }

    /// The folder of this Mac the pane's shell is in; `None` in a remote session (its
    /// directory is the one the shell left) and before the shell says.
    fn local_folder(&self) -> Option<std::path::PathBuf> {
        let session = self.session()?;
        if session.remote_mark().is_some() {
            return None;
        }
        session.working_directory()
    }

    /// The folder as Copy Folder Path writes it: the path, or `host:path` in a remote session
    /// (the host alone when the server says no folder), the way the tab's place line says it.
    fn folder_text(&self) -> Option<String> {
        let session = self.session()?;
        match session.remote_mark() {
            Some((host, _)) => {
                let folder = session.remote_link_directory();
                Some(if folder.is_empty() {
                    host
                } else {
                    format!("{host}:{folder}")
                })
            }
            None => session
                .working_directory()
                .map(|folder| folder.to_string_lossy().into_owned()),
        }
    }

    /// Gate of Find Next/Previous: whether the pane has a query or the find
    /// pasteboard has text.
    fn has_query(&self) -> bool {
        self.ivars()
            .search
            .get()
            .is_some_and(|bar| !bar.query().text.is_empty())
            || find_pasteboard_text().is_some()
    }

    /// The cells the panel covers; none if the panel is closed. The panel's
    /// coordinates are the pane's (its container is that).
    fn search_cover(&self) -> SearchCover {
        let Some(bar) = self.ivars().search.get().filter(|bar| bar.is_shown()) else {
            return SearchCover::default();
        };
        let view = self.view();
        view.search_cover(view.convertRect_fromView(bar.resting_frame(), Some(self)))
    }

    /// The upload queue (half of `uploader`).
    pub(crate) fn uploads(&self) -> &RefCell<Transfers> {
        &self.ivars().uploads
    }

    /// The first connection's row (`setup_row`).
    pub(crate) fn setup_row(&self) -> &RefCell<SetupRow> {
        &self.ivars().setup
    }

    /// Whether the pane has a dock — somewhere a row can be put.
    pub(crate) fn has_dock(&self) -> bool {
        self.ivars().dock_rows.get() != 0
    }

    /// The helper ssh session's handle.
    pub(crate) fn remote_helper(&self) -> &RefCell<RemoteHelper> {
        &self.ivars().remote_helper
    }

    /// The pane's completion list ([`crate::completion_card`]).
    pub(crate) fn completion_seat(&self) -> &CompletionSeat {
        &self.ivars().completion
    }

    /// The veil of a pane that is not the focused one: what floats over the terminal goes
    /// under it.
    pub(crate) fn dim_veil(&self) -> &NSView {
        &self.ivars().dim
    }

    /// The family the settings give the terminal, if any.
    pub(crate) fn font_family(&self) -> Option<String> {
        self.ivars().font.borrow().family.clone()
    }

    /// The pane's seat in its server's load sampling ([`crate::stats`]).
    pub(crate) fn stats_seat(&self) -> &RefCell<StatsSeat> {
        &self.ivars().stats
    }

    /// The pane's last input ([`PaneIvars::last_input`]); its one writer is
    /// [`TerminalPane::note_interaction`].
    pub(crate) fn input_stamp(&self) -> &Cell<Moment> {
        &self.ivars().last_input
    }

    /// `[remote]`'s download keys as last read.
    pub(crate) fn remote_files(&self) -> &RefCell<RemoteFiles> {
        &self.ivars().remote_files
    }

    /// The file promises of ⌘-dragged remote links ([`crate::promise`]).
    pub(crate) fn finder_drops(&self) -> &RefCell<FinderDrops> {
        &self.ivars().finder
    }

    /// The open upload sheet's slot.
    pub(crate) fn upload_alert(&self) -> &RefCell<Option<Retained<NSAlert>>> {
        &self.ivars().upload_alert
    }

    /// The open stop question's slot.
    pub(crate) fn upload_stop(&self) -> &RefCell<Option<StopSheet>> {
        &self.ivars().upload_stop
    }

    /// The open password sheet's slot.
    pub(crate) fn password(&self) -> &RefCell<Option<PasswordSheet>> {
        &self.ivars().password
    }

    /// The questions waiting for this pane's tab to come on screen — the
    /// sheet gate's slot ([`crate::sheets`]).
    pub(crate) fn parked(&self) -> &RefCell<crate::sheets::ParkedQueue> {
        &self.ivars().parked
    }

    /// The questions this pane has up on its tab's owner — the sheet gate's
    /// slot ([`crate::sheets`]).
    pub(crate) fn opened(&self) -> &RefCell<Vec<crate::sheets::Opened>> {
        &self.ivars().opened
    }

    /// The application's ssh masters; `None` in a timed run.
    pub(crate) fn masters(&self) -> Option<Arc<Masters>> {
        self.ivars().masters.clone()
    }

    /// The open "Show transfers (N)" popover's slot.
    pub(crate) fn upload_list(&self) -> &RefCell<Option<UploadPopover>> {
        &self.ivars().upload_list
    }

    /// The time of the event that closed the popover.
    pub(crate) fn list_closed_at(&self) -> &Cell<Option<f64>> {
        &self.ivars().list_closed_at
    }

    /// The open server card.
    pub(crate) fn server_card(&self) -> &RefCell<Option<ServerCard>> {
        &self.ivars().server_card
    }

    /// Puts `card` over the pane's top right corner, or takes the one that is there away (`None`).
    /// The card is the application's: it takes no key and is the pane's only as far as where it
    /// stands, which follows the pane's size ([`CORNER_INSET`]); the terminal's oldest lines are
    /// where it is, and not the input. It is a view of the container the pane stands in, not of
    /// the pane, so that a floating pane of the tab cannot come over it: the container keeps it
    /// over them (`SplitView::restack`).
    pub(crate) fn set_corner_card(&self, card: Option<&NSView>) {
        let slot = &self.ivars().corner_card;
        if let Some(old) = slot.borrow_mut().take() {
            old.removeFromSuperview();
        }
        let Some(card) = card else {
            return;
        };
        *slot.borrow_mut() = Some(objc2::Message::retain(card));
        self.place_corner_card();
        // A view put in is on top: the container puts it where it belongs now (under the grips
        // and the capsules at its corner), not at the next layout.
        self.host().card_put(self.id());
    }

    /// Stands the card in the corner again: the pane or the card changed its size or place, or
    /// the pane went to another container. Hidden with the pane (a zoom hides the others).
    pub(crate) fn place_corner_card(&self) {
        let Some(card) = self.ivars().corner_card.borrow().clone() else {
            return;
        };
        // A pane that stands in no container has no place for it yet: its container places it.
        // SAFETY: a read of the pane's parent on the main thread, where the pane is used.
        let Some(host) = (unsafe { self.superview() }) else {
            return;
        };
        stand_card_over(&card, self, &host, self.corner_card_top());
        card.setHidden(self.isHidden());
    }

    /// How far from the pane's top the card in its corner stands: under the find panel while it
    /// is open, since it stands in the same corner (the room the card is made for,
    /// `apps_card::view::build`).
    pub(crate) fn corner_card_top(&self) -> f64 {
        let panel = self
            .ivars()
            .search
            .get()
            .filter(|bar| bar.holds_corner())
            .map(SearchBar::resting_frame);
        card_top_inset(self.bounds().size.height, panel)
    }

    /// The find panel took the corner or left it: the card steps down or back up, and the owner
    /// that made it is told, since the room under its top is another ([`PaneHost::resized`]).
    fn corner_card_moved(&self) {
        self.place_corner_card();
        if self.ivars().corner_card.borrow().is_some() {
            self.host().resized(self.id());
        }
    }

    /// The pane leaves the container it stands in (closed there, or carried to another tab): its
    /// card, a view of that container, goes with it, and stands in the next container the pane is
    /// placed in ([`Self::place_corner_card`]).
    pub(crate) fn leave_container(&self) {
        if let Some(card) = self.ivars().corner_card.borrow().as_ref() {
            card.removeFromSuperview();
        }
        self.removeFromSuperview();
    }

    /// The card over this pane's corner, if there is one ([`Self::set_corner_card`]).
    pub(crate) fn corner_card_view(&self) -> Option<Retained<NSView>> {
        self.ivars().corner_card.borrow().clone()
    }

    pub(crate) fn listeners(&self) -> &RefCell<Vec<Listener>> {
        &self.ivars().listeners
    }

    pub(crate) fn environment_wants(&self) -> &Cell<Wants> {
        &self.ivars().environment_wants
    }

    pub(crate) fn watched(&self) -> &RefCell<HashSet<(u32, u64)>> {
        &self.ivars().watched
    }

    pub(crate) fn remote_ports(&self) -> &RefCell<RemotePorts> {
        &self.ivars().remote_ports
    }

    /// The listening ports' probe — on or off with `[shell] ports`.
    pub(crate) fn port_probe(&self) -> &PortProbe {
        &self.ivars().wake.port_probe
    }

    /// Schedules a scan of the listening ports, as an edge would
    /// ([`ShellWake::poke_ports`]).
    pub(crate) fn poke_ports(&self) {
        self.ivars().wake.poke_ports();
    }

    pub(crate) fn shell_parent(&self) -> Option<ShellParent> {
        self.ivars().shell_parent.get().copied()
    }

    /// The time of the event that closed the server card.
    pub(crate) fn card_closed_at(&self) -> &Cell<Option<f64>> {
        &self.ivars().card_closed_at
    }

    /// The queue's sent and total bytes; `None` if there is no queue — the
    /// input of the owner's Dock icon total ([`PaneHost::uploads_changed`]).
    pub(crate) fn upload_totals(&self) -> Option<(u64, u64)> {
        self.ivars().uploads.borrow().totals()
    }

    /// Whether the queue is running (Dock icon, `cancelUpload:`'s gate).
    pub(crate) fn upload_active(&self) -> bool {
        self.ivars().uploads.borrow().active()
    }

    /// The arrow and percentage of the title's `↑ N% · ` prefix (`↓` while
    /// only downloads flow); `None` if nothing is flowing (`upload::titled_as`).
    pub(crate) fn upload_title_prefix(&self) -> Option<(&'static str, u8)> {
        self.ivars().uploads.borrow().title_prefix()
    }

    /// The name of the item the transfer line speaks of; `None` while
    /// nothing streams — the tab bar's summary card.
    pub(crate) fn upload_flowing_name(&self) -> Option<String> {
        self.ivars()
            .uploads
            .borrow()
            .flowing_name()
            .map(str::to_owned)
    }
}

/// What made a pane a program's (the pane's `asked_for`); the default is a pane the user
/// opened.
#[derive(Clone, Debug, Default)]
struct AskedFor {
    /// The pane closes when its terminal ends.
    close_at_end: bool,
    /// Nothing follows the program it was asked for ([`Held::program_only`]).
    program_only: bool,
    /// Nothing is to be said of how its terminal is started again ([`Held::keep_unsaid`]).
    keep_unsaid: bool,
    /// Who asked for it, as its tab's card says.
    opener: Option<String>,
}

/// How long a nudged program sees the narrower size before the real one
/// comes back ([`nudge_program`]). A program behind ssh redraws only if ssh
/// **read** the narrower size — it forwards the size it reads, and the remote
/// kernel signals only a change — and ssh reads it on its next turn after
/// the signal, a scheduling round; a quarter of a second covers a loaded
/// machine and is too short to notice the narrower frame. A design constant.
const NUDGE_GAP: std::time::Duration = std::time::Duration::from_millis(250);

/// How often the pane of a terminal shown again asks whether its past has been read.
const REPLAY_POLL: Duration = Duration::from_millis(50);

/// How many times it asks at most: a minute.
const REPLAY_POLLS: u64 = 1200;

/// Nudges the program of a terminal shown again to redraw the screen that did not come
/// back: the PTY one column narrower now, its own size [`NUDGE_GAP`] later
/// (`Session::nudge_size`). The second half is skipped once the session's
/// reader is gone (the pane closed meanwhile).
fn nudge_program(session: &Arc<Session>) {
    session.nudge_size(true);
    let back = Arc::clone(session);
    let restore = move || {
        if back.reader_alive() {
            back.nudge_size(false);
        }
    };
    match DispatchTime::try_from(NUDGE_GAP) {
        Ok(when) => {
            let _ = DispatchQueue::main().after(when, restore);
        }
        Err(_) => restore(),
    }
}

/// What closing a pane that shows a terminal on a server would end: the program
/// in front there with the server's name (`npm on rasp`), or nothing when the
/// shell is waiting for a command (or the server has not said).
fn kept_foreground(kept: &Shown) -> Foreground {
    match kept.running() {
        Some(running) => Foreground::Running(vec![running]),
        None => Foreground::Idle,
    }
}

/// What a pane that owes `owed`'s program its view's restart does now that the terminal it shows
/// is `shown` and the conversation with its program stands at `view`
/// ([`TerminalPane::offer_owed_view`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owed {
    /// The server has not said what is in front of the terminal since it was attached, or the
    /// connection is gone again: an offer now would be let go of on the way, or typed at a shell.
    Wait,
    /// A program is in front: the restart is offered, over whatever of a view is left.
    Offer,
    /// A shell is in front: the program ended while the connection was gone. Its view ends with
    /// nothing written, for the shell's line editor would take it for typing.
    ProgramGone,
    /// Nothing is owed any more: the program said it ended, or the pane shows another terminal.
    Forget,
}

/// A program's view that waits behind a card ([`TerminalPane::view_hold`]).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ViewHold {
    /// What the program called itself, as the ledger or the view said.
    program: Option<String>,
    why: Why,
    /// The program is offered its view's restart by the way of a terminal a server keeps (the
    /// offer names the program) and not by the screen's.
    to_program: bool,
    /// The offer was held back: the program is there to be offered it. The card is up from then.
    held_back: bool,
}

/// Whether the view the ledger says a pane had open waits for the person where the pane is shown
/// again, and is not offered a restart by itself, and **why** — which is what its card says. The
/// launch follows a quit that was not expected (the view was open then, and may be what took bateri
/// with it: [`Why::Quit`]), or the card that asked was never answered, whichever way the bateri
/// after it was left: it says what the ledger kept, "the view stopped" after a page failed and
/// "bateri quit unexpectedly" only for an unexpected quit.
fn hold_at_launch(mark: &ViewMark, launch_unexpected: bool) -> Option<Why> {
    match mark.waits {
        Some(wait) => Some(why_of(wait)),
        None if launch_unexpected => Some(Why::Quit),
        None => None,
    }
}

/// What the ledger keeps of why a view waits.
fn wait_of(why: Why) -> WaitCause {
    match why {
        Why::Quit => WaitCause::Quit,
        Why::Stopped => WaitCause::Stopped,
    }
}

/// What the card says of a view that waits, from what the ledger kept.
fn why_of(wait: WaitCause) -> Why {
    match wait {
        WaitCause::Quit => Why::Quit,
        WaitCause::Stopped => Why::Stopped,
    }
}

/// Whether `ending` leaves the program with no view, none having run: an open that ended before
/// its view ran, of which the program was told (`closed`: refused, its files late or wrong, a
/// failure), or a restart's offer it let pass ([`bt_core::pencere::Ended::NotOpenedAgain`]): its
/// token is forgotten, and a program that would open again says `hello` first.
fn no_view_came(ending: &bt_core::pencere::Ending) -> bool {
    !ending.ran
        && matches!(
            ending.why,
            bt_core::pencere::Ended::Failed { .. } | bt_core::pencere::Ended::NotOpenedAgain
        )
}

fn owed_offer(owed: &Resume, shown: &Shown, view: Option<State>) -> Owed {
    if shown.account != owed.account || shown.terminal.as_str() != owed.terminal {
        return Owed::Forget;
    }
    if matches!(view, Some(State::Ended) | None) {
        return Owed::Forget;
    }
    if shown.link.is_passive() || !shown.program_fresh {
        return Owed::Wait;
    }
    match shown.program.as_deref() {
        None => Owed::Wait,
        Some(program) if program::is_shell_name(program) => Owed::ProgramGone,
        Some(_) => Owed::Offer,
    }
}

/// A new pane identity, from `NSUUID`.
pub(crate) fn new_pane_uuid() -> PaneUuid {
    // `UUIDString` gives the canonical 8-4-4-4-12 form; if `parse` rejects it
    // the defect is in `bt-core`'s contract, not on this line.
    PaneUuid::parse(&NSUUID::new().UUIDString().to_string())
        .expect("NSUUID's UUIDString must be a canonical UUID")
}

/// The most points a page's text may be said larger or smaller than the terminal's: a page that
/// says more has said what no size can show ([`page_text_zoom`] holds the size to the range a page
/// is drawn in), and the number stays one a person can step back from.
const PAGE_TEXT_SIZE_LIMIT: i32 = 100;

/// How much larger than its own size a page is drawn where the terminal's text is `points` large
/// and the page asked for `extra` points more: the terminal's size with the page's own, held to
/// the range a page can be laid out in. A size of nothing or less is the least, not the
/// kit's fallback of a size that is not one ([`bt_shell_common::native_view::Placement::zoom_for`]
/// takes it for 1).
fn page_text_zoom(points: f64, extra: i32) -> f32 {
    bt_shell_common::native_view::Placement::zoom_for((points + f64::from(extra)).max(1.0))
}

/// The frames' clock, the base of the link's tick stamps (`CACurrentMediaTime`, the pacer's): the
/// clock a page of the kit is given to read between frames (`Opening::clock`), so that what the
/// person does between frames and the frames themselves are on one clock.
fn frames_clock() -> f64 {
    CACurrentMediaTime()
}

/// The pane as the host of the page up (`pencere_drive::Host`): what the page said, done by AppKit
/// and the session, in the order the drive hands it over (`Drained::deliver`). Each part is done
/// only while the page is still up: a reply may have closed it (a demo's wish to close, its end),
/// and nothing after that is the pane's to do.
struct PageHost<'a>(&'a TerminalPane);

impl PageHost<'_> {
    /// The page is still up: nothing before this took it down.
    fn up(&self) -> bool {
        self.0.ivars().page_up.borrow().is_some()
    }

    /// The fields the page up has.
    fn fields(&self) -> Option<Rc<crate::native_page::PageFields>> {
        self.0
            .ivars()
            .page_up
            .borrow()
            .as_ref()
            .map(|page| Rc::clone(&page.fields))
    }
}

impl PageDriveHost for PageHost<'_> {
    /// What the page said to its program goes to the session's gate, which writes it only while
    /// the program's view is open: a page that was torn down a moment ago writes nothing.
    fn send(&mut self, message: String) {
        let pane = self.0;
        if pane.program_page_up()
            && let Some(session) = pane.session()
        {
            session.module_message(&message);
        } else if pane.inspector_up() {
            // The inspector asks nobody's program: what it says is answered in this process.
            pane.inspector_heard(&message);
        }
    }

    /// The page's vibration: played on the trackpad the finger is on, where the person is
    /// ([`TerminalPane::page_haptic`]).
    fn haptic(&mut self, haptic: bt_shell_common::native_view::haptic::Haptic) {
        if self.up() {
            self.0.page_haptic(&haptic);
        }
    }

    /// The page's sounds, played at the system's volume ([`TerminalPane::page_sound`]).
    fn sound(&mut self, ask: bt_shell_common::native_view::sound::Ask) {
        if self.up() {
            self.0.page_sound(&ask);
        }
    }

    /// A debug demo is the person's to close (Esc is its key for it). A program's view is the
    /// program's to end — its `dismiss` or `bye`, or ⌃C, which reaches the program — so the page's
    /// wish to close is not carried: a key the page reads for itself does not end what the program
    /// put there.
    fn close(&mut self) {
        if self.up() && self.0.inspector_up() {
            // The inspector is the pane's only face: its closing is the pane's.
            self.0.end_tool();
        } else if self.up() && !self.0.program_page_up() {
            self.0.take_page_down();
        }
    }

    fn redraw(&mut self) {
        if self.up()
            && let Some(link) = self.0.link()
        {
            link.poke_page();
        }
    }

    /// Only while the pointer is over the page itself: an answer that comes after it left would
    /// set the shape over the cursor rects of whatever it is over now (the divider's handle between
    /// panes, the tab column).
    fn cursor(&mut self, cursor: PageCursor) {
        if !self.up() || !self.0.view().page_pointer_is_over() {
            return;
        }
        let shape = match cursor {
            PageCursor::Pointer => NSCursor::pointingHandCursor(),
            PageCursor::Text => NSCursor::IBeamCursor(),
            // The room of a field is all the field's to the pointer, and the writing cursor is the
            // field's: over its padding too, where AppKit's own cursor rects (the text's) do not
            // reach and the page says the arrow.
            PageCursor::Arrow if self.0.pointer_in_a_field_room() => NSCursor::IBeamCursor(),
            PageCursor::Arrow => NSCursor::arrowCursor(),
            // Their replacements are macOS 15's; bateri runs on 14.
            #[allow(deprecated)]
            PageCursor::ResizeHorizontal => NSCursor::resizeLeftRightCursor(),
            #[allow(deprecated)]
            PageCursor::ResizeVertical => NSCursor::resizeUpDownCursor(),
            PageCursor::NotAllowed => NSCursor::operationNotAllowedCursor(),
            PageCursor::Grab => NSCursor::openHandCursor(),
            PageCursor::Grabbing => NSCursor::closedHandCursor(),
            PageCursor::Crosshair => NSCursor::crosshairCursor(),
        };
        self.0.view().set_page_shape(shape);
    }

    /// Told before the keyboard, so that a field the keyboard goes to holds what it is to edit (and
    /// has selected in it what the reply selects). A field the reply's own frame brings is told it
    /// with that frame ([`TerminalPane::deliver_held`]), after its fields exist.
    fn fill(&mut self, field: PageId, fill: PageFill) {
        if let Some(fields) = self.fields() {
            fields.fill(field, &fill);
        }
    }

    /// Only a pane that has the keyboard hands it on: the terminal of this pane, or one of its
    /// page's fields. A page asks for it in a reply to what its program said as well as to what the
    /// person did, and in a window of several panes a program that says something to a pane that is
    /// not the person's would otherwise take the keyboard (and what the person types) from the pane
    /// they are in. A pane the person clicks into has it from then on, and a page that opens
    /// where the keyboard already is can send it where it likes: the request is let go, not kept
    /// for the click.
    fn keyboard(&mut self, to: Keyboard) {
        // A browser is named like a field: the keyboard goes to its room.
        if let Some(browsers) = self.0.page_browsers()
            && self.0.holds_keyboard()
        {
            match to {
                Keyboard::Field(id) if browsers.is_room(id) => {
                    // Out of the host's field the keyboard was in (the address line a page sends it
                    // from after its Enter), or that field keeps the keys and its caret.
                    if let Some(fields) = self.fields() {
                        fields.send_keyboard(None);
                    }
                    browsers.give_keyboard(Some(id));
                    return;
                }
                _ => browsers.give_keyboard(None),
            }
        }
        let Some(fields) = self.fields() else {
            return;
        };
        if !self.0.holds_keyboard() {
            return;
        }
        // Where the page's keyboard is, as an agent's reading goes by it, moves with the person's:
        // a click of theirs on something that is no field takes the agent's field from the reading
        // too. A program's own word, said where the person is not, is not theirs to follow: a
        // program that draws again after an agent filled a field has not taken it away.
        self.0.agent_session().borrow_mut().field = match to {
            Keyboard::Field(id) => Some(id),
            Keyboard::Page => None,
        };
        match to {
            Keyboard::Field(id) => fields.send_keyboard(Some(id)),
            Keyboard::Page => fields.send_keyboard(None),
        }
    }

    /// How many points larger than the terminal's the page's text is, in what it said to the
    /// person's act or not: the page's own size, the terminal's text unchanged
    /// ([`TerminalPane::set_page_text_size`]).
    fn text_size(&mut self, points: i32) {
        if self.up() {
            self.0.set_page_text_size(points);
        }
    }

    /// The person pulled what an element carries out of the page: the system's drag of it begins in
    /// the event that moved the pointer ([`TerminalPane::begin_carry`]).
    fn carry(&mut self, carry: CarryOut) {
        if self.up() {
            self.0.begin_carry(&carry);
        }
    }

    /// What a page copies goes to the general pasteboard under `[clipboard] osc52`, the one setting
    /// that says whether a program may write it: `"copy"` lets every copy through (a page's Copy
    /// button, which waits for its program's answer, is one), `"off"` only the person's own act
    /// (`by_person`: their key, their press, their pick of a menu line). A pane with no session has
    /// no setting to read, and no program that could ask: it is held to the stricter.
    fn copy(&mut self, text: String, by_person: bool) {
        let mode = self
            .0
            .session()
            .map_or(Osc52::Off, |session| session.osc52());
        if self.up() && mode.lets_a_page_copy(by_person) {
            clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
        }
    }

    /// The page copied or cut files (⌘C, ⌘X): they are put on the pasteboard by name of a record the
    /// process keeps ([`TerminalPane::copy_pane_files`]).
    fn copy_files(&mut self, files: CopyFiles) {
        if self.up() {
            self.0.copy_pane_files(files);
        }
    }

    /// What the page asks to open goes to the session that holds the program's view, which says
    /// whether it is opened (the person asked for it: `Action::Open`), asked about first (an address
    /// nobody pressed: `Action::OpenLink`, the question a web view's link gets) or dropped. Both
    /// come back in `drain_views`. A debug demo has no program's view to ask for it.
    fn open(&mut self, open: PageOpen, by_person: bool) {
        let pane = self.0;
        if self.up()
            && pane.program_page_up()
            && let Some(session) = pane.session()
        {
            session.module_open(open_target(open.target), open.outside, by_person);
        }
    }

    /// A panel the page asks for, in a reply to something the person did: the session holds the
    /// page to one at a time and says when to show it (`Action::Pick`, `Action::Save`).
    fn panel(&mut self, panel: PagePanel) {
        if self.up() {
            self.0.ask_panel(panel);
        }
    }

    /// What the page asks of a browser it named: to the engine of its room.
    fn browser(&mut self, id: PageId, ask: bt_shell_common::native_view::BrowserAsk) {
        if self.up()
            && let Some(browsers) = self.0.page_browsers()
        {
            browsers.ask_of(id, ask);
        }
    }

    /// Last of a reply: the menu holds this call until the person has chosen.
    fn menu(&mut self, menu: PageMenu) {
        if self.up() {
            self.0.view().show_page_menu(&menu);
        }
    }

    /// An image the page named that could not be shown: the page goes on without it, and the one
    /// who wrote it reads why where a page's failures are read.
    fn diagnostic(&mut self, words: String) {
        eprintln!("bateri: the page's {words}");
    }

    /// The module is gone: the page goes down with it, and the terminal is the pane's again.
    fn ended(&mut self, why: PageFault) {
        let pane = self.0;
        if !self.up() {
            return;
        }
        eprintln!(
            "{}",
            page_ended_line(
                &bt_shell_common::clock::stamp(),
                &why.to_string(),
                pane.uuid().as_str(),
                pane.view_program_name().as_deref(),
            )
        );
        if pane.program_page_up()
            && let Some(session) = pane.session()
        {
            // Said above: the end of the view this brings is not said again.
            pane.ivars().view_end_said.set(true);
            // The program is told the view failed, not that the person closed it, and why: it
            // is the one that can say so on the screen once the shell has it back.
            session.view_failed(&why.to_string());
            // And down the way every end of a program's view goes: its questions and requests
            // with it, the tab's mark and the terminal's record.
            pane.end_view();
        } else if pane.inspector_up() {
            // The inspector's own page failed: its pane has nothing else to show, so it goes, and
            // with it the page it measured and the box it showed.
            pane.end_tool();
        } else {
            pane.take_page_down();
        }
    }

    /// A reply asked the page to be woken and nothing is to be drawn now: the link's clock is
    /// armed for the time, and the frame it comes at wakes the page.
    fn rearm(&mut self) {
        if self.up()
            && let Some(link) = self.0.link()
        {
            link.rearm_page();
        }
    }
}

/// The line of the log for a page that is gone and a terminal that is the pane's again: when
/// (`stamp`), why, and whose — the pane and the program whose view it was, so that one of a
/// number of panes and views is told from the others.
fn page_ended_line(stamp: &str, why: &str, pane: &str, program: Option<&str>) -> String {
    let whose = whose(program);
    format!("{stamp} bateri: {why}; the terminal is back (the pane {pane}, {whose})")
}

/// The line of the log for any end of a view, or of its open ([`TerminalPane::note_view_end`]):
/// when, how it ended, and whose.
fn view_ended_line(
    stamp: &str,
    ending: &impl std::fmt::Display,
    pane: &str,
    program: Option<&str>,
) -> String {
    let whose = whose(program);
    format!("{stamp} bateri: {ending} (the pane {pane}, {whose})")
}

/// Whose a view is, as a line of the log says it.
fn whose(program: Option<&str>) -> String {
    match program {
        Some(name) => format!("the view of the program {name:?}"),
        None => "a view of no program that named itself".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    /// The line of a page that did not come back says when, and which pane and program.
    #[test]
    fn the_line_of_a_page_that_is_gone_says_when_and_whose_it_was() {
        assert_eq!(
            super::page_ended_line(
                "2026-11-30 11:03:27",
                "the page did not come back within 5 s (a call: a frame, a settle, an event): 6.12 s passed, 0.02 s of it running, 1840 pages read from disk",
                "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A1",
                Some("pen"),
            ),
            "2026-11-30 11:03:27 bateri: the page did not come back within 5 s (a call: a frame, a settle, an event): 6.12 s passed, 0.02 s of it running, 1840 pages read from disk; the terminal is back (the pane 5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A1, the view of the program \"pen\")"
        );
        let nameless = super::page_ended_line(
            "2026-11-30 00:00:01",
            "the page did not finish starting within 10 s",
            "p",
            None,
        );
        assert!(
            nameless.starts_with("2026-11-30 00:00:01 bateri: "),
            "{nameless}"
        );
        assert!(
            nameless.contains("no program that named itself"),
            "{nameless}"
        );
    }

    /// Every end of a view leaves a line: how it ended, when and whose, whether the program was
    /// told or not.
    #[test]
    fn the_line_of_any_end_of_a_view_says_how_when_and_whose() {
        use bt_core::pencere::{Ended, Ending};
        let ended = |why, ran| {
            super::view_ended_line(
                "2026-11-30 11:03:27",
                &Ending { why, ran },
                "5A1E",
                Some("textpen"),
            )
        };
        assert_eq!(
            ended(Ended::ProgramEnded, true),
            "2026-11-30 11:03:27 bateri: the view ended: the program ended (the pane 5A1E, the view of the program \"textpen\")"
        );
        assert_eq!(
            ended(
                Ended::Failed {
                    code: "timeout",
                    words: None
                },
                false
            ),
            "2026-11-30 11:03:27 bateri: the view did not start: it failed (timeout) (the pane 5A1E, the view of the program \"textpen\")"
        );
        assert!(
            ended(Ended::NotOpenedAgain, false)
                .contains("the program did not open it again after the terminal started it again"),
        );
    }

    use super::saved_while_waiting;
    use std::path::PathBuf;

    /// A pane whose terminal has not come has said nothing yet — no directory, no remote line —
    /// and what a layout saved then keeps is what the pane was born with, or the pane would come
    /// back from it as a plain shell at home. Once the terminal is there the session says it.
    #[test]
    fn a_pane_that_waits_for_its_terminal_is_saved_with_what_it_was_born_with() {
        let born = (
            Some(PathBuf::from("/work/app")),
            Some("ssh prod".to_owned()),
        );
        let (dir, line) = saved_while_waiting(None, None, true, &born);
        assert_eq!(dir, Some(PathBuf::from("/work/app")));
        assert_eq!(line.as_deref(), Some("ssh prod"));
        // What the session says, when it says it, is what is saved, and an ssh that ended is not
        // brought back from what the pane was born with.
        let (dir, line) = saved_while_waiting(Some(PathBuf::from("/tmp")), None, false, &born);
        assert_eq!(dir, Some(PathBuf::from("/tmp")));
        assert_eq!(line, None);
        // Waiting and already told: what it says stands.
        let (dir, _) = saved_while_waiting(Some(PathBuf::from("/tmp")), None, true, &born);
        assert_eq!(dir, Some(PathBuf::from("/tmp")));
    }

    /// A pane's surface whose first configuration wgpu refused (here a width no GPU has; on a busy
    /// machine, a GPU that does not come idle in time) fails a frame, which the frame policy tries
    /// again, instead of ending the process: wgpu panics in `get_current_texture` for a surface it
    /// never took a configuration for.
    #[test]
    fn a_surface_whose_first_configuration_was_refused_fails_a_frame_and_does_not_end_the_process()
    {
        let renderer = super::Renderer::system_default().expect("a GPU");
        let layer = super::CAMetalLayer::new();
        // SAFETY: `layer` is a live `CAMetalLayer`, kept to the end of the test; wgpu retains it.
        let surface = unsafe {
            super::Surface::from_layer(
                &renderer,
                super::NonNull::from(&*layer).cast::<super::c_void>(),
            )
        }
        .expect("a surface");
        surface.set_size(1_000_000.0, 16.0);
        let refused = surface
            .acquires()
            .expect_err("no frame from a refused configuration");
        assert!(refused.to_string().contains("configured"), "{refused}");
        // Still refused: still a failed frame, and still no panic.
        assert!(surface.acquires().is_err());
        // A size wgpu takes: frames come.
        surface.set_size(64.0, 32.0);
        assert_eq!(surface.acquires().ok(), Some(true));
    }

    /// The command memory is filled on the start of a command, while its rows are on the grid: a
    /// start edge that does not ask for the memory's turn loses the command from the palette's
    /// history without anything failing. A source scan: the edges are the reader thread's.
    #[test]
    fn both_start_edges_ask_for_the_command_memorys_turn() {
        let source = include_str!("pane.rs");
        let code = &source[..source.find("#[cfg(test)]").expect("the tests follow")];
        let body = |signature: &str| {
            let start = code.find(signature).expect("the method is in this file");
            let rest = &code[start + signature.len()..];
            &rest[..rest.find("\n    fn ").unwrap_or(rest.len())]
        };
        assert!(body("    fn command_started(&self) {").contains("self.remember_soon()"));
        assert!(body("    fn remote_command_edge(&self) {").contains("self.remember_soon()"));
        assert!(body("    fn remember_soon(&self) {").contains("pane.remember_commands()"));
    }

    /// The pasteboard reaches an editor of a page only on the person's key or the person's pick of a
    /// menu line the host performs itself, and a pick is read against the menu that was shown, not
    /// the last the page asked for: the pane picks through `PageHandle::pick` with the shown menu
    /// and the general pasteboard, the view keeps the menu from the pop-up to the pick and shows
    /// no second one while it is up, and nothing else of the pane's reads the pasteboard for an
    /// editor. A source scan: the menu is AppKit's.
    #[test]
    fn a_pick_pastes_only_from_the_menu_that_was_shown_and_nothing_else_reads_the_pasteboard_for_an_editor()
     {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").expect("the tests follow")];
        let pick = pane
            .find("    pub(crate) fn page_menu_pick(")
            .expect("the pick");
        let pick = &pane[pick..];
        let pick = &pick[..pick.find("\n    }\n").expect("its end")];
        assert!(pick.contains("self.view().shown_page_menu()"), "{pick}");
        assert!(pick.contains("handle.pick(&shown, index"), "{pick}");
        assert!(
            pick.contains("clipboard::read(&NSPasteboard::generalPasteboard())"),
            "{pick}"
        );
        assert!(
            !pane.contains(".page().pick("),
            "a pick not read against the shown menu"
        );
        // The reads of the general pasteboard in this file: a key's paste in an editor, the pick
        // above, and the terminal's own (Edit ▸ Paste); a page's reply is none of them.
        let host = &pane[pane
            .find("impl PageDriveHost for PageHost")
            .expect("the host")..];
        assert!(
            !host.contains("clipboard::read"),
            "the page's host reads no pasteboard"
        );
        assert!(
            !host.contains("fn paste"),
            "the page's host reads no pasteboard"
        );
        let view = include_str!("view.rs");
        let show = &view[view.find("pub(crate) fn show_page_menu(").expect("show")..];
        let show = &show[..show.find("\n    }\n").expect("its end")];
        let raised = show.find("page_menu.raise(menu)").expect(show);
        let popped = show.find("popUpMenuPositioningItem").expect(show);
        let lowered = show.find("page_menu.lower()").expect(show);
        assert!(raised < popped && popped < lowered, "{show}");
        // The Paste line shows the host's ⌘V, whatever the page says of keys.
        assert!(
            show.contains(
                r#"PageMenuEntry::Paste { .. } => ("v".to_owned(), NSEventModifierFlags::Command)"#
            ),
            "{show}"
        );
        // What `copy` and a cut put on the pasteboard goes through the host's one `copy`, in a
        // frame (`Held::Copy`) and between frames (`Drained::copied`) alike, and that one asks
        // `[clipboard] osc52` first: the write is the setting's and the person's act, not the
        // page's own say.
        let copy = &host[host.find("fn copy(&mut self").expect("copy")..];
        let copy = &copy[..copy.find("\n    }\n").expect("its end")];
        assert!(
            copy.contains("fn copy(&mut self, text: String, by_person: bool)"),
            "{copy}"
        );
        assert!(
            copy.contains("lets_a_page_copy(by_person)"),
            "a page's copy that does not ask the setting: {copy}"
        );
        let asks = copy.find("lets_a_page_copy").expect(copy);
        let writes = copy
            .find("clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text))")
            .expect(copy);
        assert!(asks < writes, "the write comes before the setting: {copy}");
    }

    /// The general pasteboard is read in a pane's code in three places and a page reaches one of
    /// them only by the person's act: an editor's paste (`page_editor_route`, whose
    /// `Route::Paste` comes from ⌘V — a keymap line cannot bind `paste`), the pick of a menu line
    /// the host shows (`page_menu_pick`, above), and the find pasteboard's own name
    /// (`find_pasteboard_text`, not the general). A browser's paste reads none here: the Edit
    /// menu's Paste row (`page_editor_menu`) sends the engine the `Edit` command and the engine
    /// reads the pasteboard, which nothing a page says can make it do. A new reader in this file
    /// fails here until it is looked at. A source scan: the pasteboard is AppKit's.
    #[test]
    fn the_pane_reads_the_general_pasteboard_only_for_the_paste_key_and_the_menu_row() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").expect("the tests follow")];
        let mut readers = Vec::new();
        for (at, _) in pane.match_indices("clipboard::read(") {
            let before = &pane[..at];
            let function = before.rfind("fn ").expect("a function holds the read");
            let name = before[function + 3..]
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .expect("its name");
            readers.push(name.to_owned());
        }
        readers.sort();
        assert_eq!(
            readers,
            [
                "find_pasteboard_text",
                "page_editor_route",
                "page_menu_pick"
            ],
            "a new reader of the pasteboard in the pane: who may make it read?"
        );
        // A browser's paste is the engine's, by the `Edit` command, and reads nothing here.
        let menu = &pane[pane.find("fn page_editor_menu").expect("the menu")..];
        let menu = &menu[..menu.find("\n    }\n").expect("its end")];
        let sends = menu.find("browsers.edit_menu(self, key)").expect(menu);
        let route = menu.find("let Some(editors)").expect(menu);
        assert!(
            !menu[..route].contains("clipboard::read(") && sends < route,
            "{menu}"
        );
        // The editor's read is the `Route::Paste` arm and no other arm.
        let route = &pane[pane.find("fn page_editor_route").expect("the route")..];
        let route = &route[..route.find("\n    }\n").expect("its end")];
        let paste = route.find("Route::Paste =>").expect(route);
        let read = route.find("clipboard::read(").expect(route);
        let next = route[paste..].find("Route::NotEditor").expect(route) + paste;
        assert!(paste < read && read < next, "{route}");
    }

    /// The add-ons that work on a server are offered in a pane that shows a terminal a server
    /// keeps and in no other, and the rule is one predicate, `server_target`: an add-on that
    /// starts from `remote_target` (which only says an `ssh` is running) would be offered on a
    /// plain `ssh` and open a connection of bateri's own to the host, and nothing else would say
    /// so. A source scan, because the panes need a window server.
    #[test]
    fn every_add_on_on_a_server_asks_the_one_gate() {
        let add_ons = [
            ("uploader.rs", include_str!("uploader.rs")),
            ("promise.rs", include_str!("promise.rs")),
            ("stats.rs", include_str!("stats.rs")),
            ("server_card.rs", include_str!("server_card.rs")),
            ("hyperlink.rs", include_str!("hyperlink.rs")),
            ("remote_ports.rs", include_str!("remote_ports.rs")),
            ("footer.rs", include_str!("footer.rs")),
            ("password_sheet.rs", include_str!("password_sheet.rs")),
        ];
        for (name, source) in add_ons {
            let code = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
            assert!(
                !code.contains("remote_target()"),
                "{name}: an add-on asks `server_target`, not `remote_target`"
            );
            assert!(code.contains("server_target()"), "{name} asks the gate");
        }
        // The entries each add-on is started from, one by one.
        let entry = |source: &str, signature: &str| {
            let at = source
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            let rest = &source[at..];
            let end = rest.find("\n    }\n").expect("its end");
            rest[..end].to_owned()
        };
        // The one named exception to `server_target`: Shell ▸ Remove bateri from “{host}” is
        // offered in any pane that has an `ssh` running, plain or kept, and opens a connection of
        // bateri's own when none is kept — a command the person chose and confirms. It asks
        // `remote_target` in one place, and goes through the steps that ask before they write.
        let removal = include_str!("remove_host.rs");
        let removal = &removal[..removal.find("#[cfg(test)]").unwrap_or(removal.len())];
        assert_eq!(removal.matches("remote_target()").count(), 1, "one place");
        assert!(entry(removal, "fn removal_target(").contains("remote_target()"));
        assert!(
            removal.contains("removal::run("),
            "the steps are the module's"
        );
        assert!(
            removal.contains("Job::Remove"),
            "the login says what it is for"
        );
        let uploader = include_str!("uploader.rs");
        for signature in [
            "pub(crate) fn upload_drop(",
            "pub(crate) fn download_remote(",
            "pub(crate) fn check_upload_connection(",
        ] {
            assert!(
                entry(uploader, signature).contains("server_target()"),
                "{signature}"
            );
        }
        assert!(entry(uploader, "pub(crate) fn accepts_drop(").contains("is_plain_ssh()"));
        // The terminal a click on a server's path starts is asked of the server the pane shows.
        assert!(
            entry(include_str!("app.rs"), "pub(crate) fn open_program(")
                .contains("server_target()")
        );
        assert!(
            entry(
                include_str!("stats.rs"),
                "pub(crate) fn sync_stats_generation("
            )
            .contains("server_target()")
        );
        assert!(
            entry(
                include_str!("remote_ports.rs"),
                "pub(crate) fn request_remote_ports("
            )
            .contains("server_target()")
        );
        let hyperlink = include_str!("hyperlink.rs");
        for signature in ["fn check(&self, hit: &LinkHit)", "fn verify_remote("] {
            assert!(
                entry(hyperlink, signature).contains("server_target()"),
                "{signature}"
            );
        }
        let sheet = include_str!("password_sheet.rs");
        for signature in [
            "pub(crate) fn can_forget_password(",
            "pub(crate) fn forget_password(",
        ] {
            assert!(
                entry(sheet, signature).contains("server_target()"),
                "{signature}"
            );
        }
        // A terminal of this Mac that carries a pane's bytes is no server: none of the surfaces
        // that are for servers asks whether the pane is streamed, and the questions that decide
        // "shows a server's terminal" do not either.
        for (name, source) in [
            ("uploader.rs", include_str!("uploader.rs")),
            ("promise.rs", include_str!("promise.rs")),
            ("stats.rs", include_str!("stats.rs")),
            ("server_card.rs", include_str!("server_card.rs")),
            ("hyperlink.rs", include_str!("hyperlink.rs")),
            ("remote_ports.rs", include_str!("remote_ports.rs")),
            ("footer.rs", include_str!("footer.rs")),
            ("password_sheet.rs", include_str!("password_sheet.rs")),
        ] {
            let code = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
            assert!(
                !code.contains("keeps_local_terminal"),
                "{name}: a server surface asks `server_target` or the terminal the pane shows, \
                 never whether the pane's bytes come from a terminal of this Mac"
            );
        }
        let pane = include_str!("pane.rs");
        let body = |signature: &str| {
            let at = pane
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            let rest = &pane[at..];
            rest[..rest.find("\n    }\n").expect("its end")].to_owned()
        };
        for signature in [
            "pub(crate) fn shows_kept_terminal(",
            "pub(crate) fn server_target(",
            "pub(crate) fn saved_kept(",
            "pub(crate) fn opener(",
        ] {
            assert!(
                !body(signature).contains("keeps_local_terminal"),
                "{signature}: the terminal a pane shows is the server's, whatever carries its bytes"
            );
        }
        // And the pane's half of the connection bateri keeps for them: it is registered
        // and its login is probed for a server pane only.
        let pane = include_str!("pane.rs");
        for signature in ["fn sync_ssh_session(", "pub(crate) fn login_check("] {
            let body = entry(pane, signature);
            assert!(body.contains("server_target()"), "{signature}");
            assert!(!body.contains("remote_target()"), "{signature}");
        }
        // ⌘T and ⌘D take a pane for a server's only through the same gate.
        assert!(
            entry(include_str!("app.rs"), "    pub(crate) fn pane_launch_as(")
                .contains("server_target"),
            "the new pane's first program is the source's terminal only if the source is a server pane"
        );
        // The terminal appearing or going runs the pane's remote edge again: the probe and
        // the holder race, and the second to arrive is the one that opens the gate.
        let changed = entry(include_str!("hold_service.rs"), "fn terminal_changed(");
        assert!(changed.contains("remote_edge()"));
    }

    /// The server's word of what is in front of its terminal is for the icon: what a program on
    /// this Mac can do is asked of [`TerminalPane::local_program_kind`] — a program on a server
    /// reads the server's clipboard, so ⌘V's image key (⌃V) is not sent to it. A source scan,
    /// because the panes need a window server.
    #[test]
    fn what_only_a_program_here_can_do_asks_the_kind_of_the_program_here() {
        let paste = include_str!("view.rs");
        let paste = &paste[..paste.find("#[cfg(test)]").unwrap_or(paste.len())];
        assert!(paste.contains("image_paste_key(pane.local_program_kind())"));
        assert!(!paste.contains("image_paste_key(pane.program_kind())"));
        // The server's word reaches the pane through its own entry and no other.
        let hold = include_str!("hold_service.rs");
        let at = hold.find("fn program_changed(").expect("program_changed");
        let body = &hold[at..at + hold[at..].find("\n}\n").expect("its end")];
        assert!(body.contains("server_program_changed()"));
    }

    /// ⌘V in a pane a server keeps sends what a paste cannot carry there to the server first —
    /// the files of a Finder copy as a drop, an image with no text as a file whose path is pasted
    /// — and only there: the gate is `server_target`, after the pane's input gate and before the
    /// text, so a local pane and a plain `ssh` paste as before. A source scan, because the panes
    /// need a window server.
    #[test]
    fn a_paste_in_a_server_pane_sends_files_and_images_up_and_nowhere_else() {
        let view = include_str!("view.rs");
        let view = &view[..view.find("#[cfg(test)]").unwrap_or(view.len())];
        // A method of the class ends at its own indent, one of the `impl` at four spaces.
        let body = |signature: &str, end: &str| {
            let at = view
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            let rest = &view[at..];
            rest[..rest.find(end).expect("its end")].to_owned()
        };
        let paste = body("        fn paste_clipboard(", "\n        }\n");
        let at = |what: &str| {
            paste
                .find(what)
                .unwrap_or_else(|| panic!("{what}: {paste}"))
        };
        assert!(at("hold_input(false)") < at("self.paste_to_server(&board)"));
        assert!(at("self.paste_to_server(&board)") < at("clipboard::read(&board)"));
        let server = body("    fn paste_to_server(", "\n    }\n");
        assert!(server.contains("server_target().is_some()"), "{server}");
        assert!(!server.contains("remote_target()"), "{server}");
        // Files before text: a Finder copy holds the names as text too.
        assert!(server.find("dropped_paths(board)") < server.find("clipboard::read(board)"));
        assert!(server.contains("pane.upload_drop(paths)"));
        assert!(server.contains("pane.paste_image_up(png)"));
        // The pane pastes the paths only while it still shows that session, through its gate.
        let uploader = include_str!("uploader.rs");
        let fn_body = |signature: &str| {
            let at = uploader.find(signature).expect(signature);
            uploader[at..at + uploader[at..].find("\n    }\n").expect("its end")].to_owned()
        };
        let settle = fn_body("    pub(crate) fn settle_drops(");
        assert!(settle.contains("now == drop.command"), "{settle}");
        assert!(settle.contains("hold_input(false)"), "{settle}");
        // Every way the queue moves on or ends pastes what is over: an item's end, the queue's
        // end, a waiting item removed.
        for signature in ["    fn upload_finished(", "    fn show_end("] {
            assert!(
                fn_body(signature).contains("self.settle_drops()"),
                "{signature}"
            );
        }
        // The program in front decides where a drop goes, by the server's word.
        let drop = fn_body("    pub(crate) fn upload_drop(");
        assert!(
            drop.contains("paste_folder::for_program(self.program_kind())"),
            "{drop}"
        );
    }

    /// A program's view coming and going is news for the tab: its tile wears the program's own
    /// icon while the view is up (`view_face`) and the mark of what runs in the pane again after.
    /// Nothing else tells the tab, and a tile that missed it would keep the other picture until
    /// the next title change. A source scan, because the panes need a window server.
    #[test]
    fn a_view_that_comes_or_goes_has_the_tab_read_its_icon_again() {
        let pane = include_str!("pane.rs");
        for signature in ["    fn start_view(", "    fn end_view("] {
            let at = pane.find(signature).expect(signature);
            let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
            assert!(body.contains("program_changed("), "{signature}");
        }
    }

    /// A program's view is started again at the two places the screen is restored without the
    /// messages it lives on: the pane that shows a terminal again after a bateri before it, and
    /// the pane whose server terminal's connection came back. The first reads the ledger's
    /// record of the view (`view_was_open`), and the reconnection's one rule is
    /// [`PaneLink::comes_back`]. A source scan, because the panes need a window server.
    #[test]
    fn a_view_is_restarted_where_the_screen_comes_back_without_its_messages() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane
            .find("let shown_again = session.is_shown_again();")
            .expect("the terminal shown again");
        let body = &pane[at..at + pane[at..].find("nudge_program(&session);").expect("nudge")];
        assert!(body.contains("self.host().view_mark(self.uuid())"));
        // A terminal of this Mac is offered once its past is read and its process known, by the
        // poll that waits for that moment, and is forgotten when a shell is in front: not at the
        // launch, which cannot tell a shell at its prompt.
        assert!(body.contains("self.ivars().restart_here.set(true)"));
        assert!(!body.contains("restart_view_offered("), "{body}");
        let at = pane.find("    fn front_polled(").expect("the poll");
        let polled = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        let offer = polled
            .find("self.ivars().restart_here.replace(false)")
            .expect("the owed restart");
        let known = polled.rfind("session.front_known()").expect("the moment");
        assert!(known < offer, "{polled}");
        assert!(
            polled.contains("&& session.child_pid().is_some()"),
            "{polled}"
        );
        assert!(polled.contains("self.offer_restart_here(&session);"));
        // A poll that ran out of tries before the pid came is asked again when it comes.
        assert!(polled.contains("self.ivars().front_gave_up.set(!session.front_known())"));
        let at = pane.find("    fn terminal_settled(").expect("settled");
        let settled = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(
            settled.contains("if self.ivars().front_gave_up.replace(false) {"),
            "{settled}"
        );
        assert!(settled.contains("Self::front_polled"), "{settled}");
        let at = pane.find("    fn offer_restart_here(").expect("the offer");
        let here = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(here.contains("self.restart_view_offered(session, Session::restart_view)"));
        assert!(here.contains("session.view_state() != Some(State::Offered)"));
        assert!(here.contains("self.host().view_changed(self.uuid(), false, None)"));
        // And owed to the terminal a server keeps that the pane showed, by its name: that one has
        // no bridge behind it yet to carry an offer.
        assert!(body.contains(".view_owed"));
        assert!(body.contains("held.resume.clone()"));
        let at = pane.find("pub fn set_connection(").expect("set_connection");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("before.comes_back(link)"));
        // Owed when the terminal goes and paid when it is back, after the early return, so a
        // retry that changes nothing restarts nothing.
        assert!(body.find("return;").expect("the return") < body.find("self.owe_view();").unwrap());
        assert!(body.contains("link.is_passive() && !before.is_passive()"));
        assert!(
            body.find("self.owe_view();").unwrap() < body.find("self.offer_owed_view();").unwrap()
        );
        // The server shell's mirror is asked for at the same edge and under the same
        // rule: a screen that is back is not the stream that drew it.
        assert!(body.contains("session.refresh_dock()"));
        // And only where the terminal was never another computer's and the server says the
        // shell is in front: the bytes are keys to a program.
        assert!(body.contains("before != PaneLink::Taken"));
        assert!(body.contains("shown.shell_in_front()"));
        assert!(
            body.find("return;").expect("the return")
                < body.find("session.refresh_dock()").unwrap()
        );
        assert!(
            body.find("before.comes_back(link)").unwrap()
                < body.find("session.refresh_dock()").unwrap()
        );
        // The owed offer is asked wherever the server's word on the terminal can have come.
        for edge in [
            "pub fn set_connection(",
            "pub(crate) fn remote_edge(",
            "pub fn server_program_changed(",
        ] {
            let at = pane.find(edge).expect(edge);
            let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
            assert!(body.contains("self.offer_owed_view();"), "{edge}");
        }
    }

    /// What a page or a module says is held where a key is: a pane whose terminal is not there
    /// (`PaneLink::is_passive`, the rule `hold_input` takes its keys by) writes nothing for its
    /// view, and the view is offered to the program again when the screen is back. The rule is
    /// told to the session wherever the connection is written (`apply_connection`), and the
    /// session holds the lane the words of both take. A source scan, because the panes need a
    /// window server.
    #[test]
    fn a_pane_waiting_for_its_connection_holds_the_words_of_its_view_as_it_holds_a_key() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn apply_connection(").expect("apply_connection");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("session.set_view_held(link.is_passive());"));
        // The rule of the keys is the same predicate.
        let at = pane.find("fn on_wait(").expect("on_wait");
        let body = &pane[at..at + pane[at..].find("\n}\n").expect("its end")];
        assert!(body.contains("link.is_passive()"));
        // And it is told before the connection's edge restarts the view: a view offered again
        // must not find its lane held.
        let at = pane.find("pub fn set_connection(").expect("set_connection");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(
            body.find("self.apply_connection();").expect("applied")
                < body.find("self.offer_owed_view();").expect("offered")
        );
    }

    /// A program's view is told the person's language and time zone when they change, from
    /// the default centre's two notifications; a pane that opens later reads both when it opens.
    /// A source scan, because the panes need a window server.
    #[test]
    fn a_view_is_told_when_the_persons_language_or_time_zone_changes() {
        let app = include_str!("app.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("fn observe_locale(").expect("observe_locale");
        let body = &app[at..at + app[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("NSCurrentLocaleDidChangeNotification"));
        assert!(body.contains("NSSystemTimeZoneDidChangeNotification"));
        assert!(body.contains("NSNotificationCenter::defaultCenter()"));
        assert!(
            app.contains("self.observe_locale();"),
            "it is watched from the launch"
        );
        let at = app.find("fn apply_locale(").expect("apply_locale");
        let body = &app[at..at + app[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("pane.set_locale("));
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("pub(crate) fn set_locale(").expect("set_locale");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("session.set_view_locale("));
        let at = pane.find("fn view_options(").expect("view_options");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("pencere_view::locale_tag()"));
        assert!(body.contains("pencere_view::time_zone_name()"));
    }

    /// What an answer about a view is kept by is the application's reading of the pane — the
    /// name and the file (or script) the program was run from — and a pane that asks the keeper of the
    /// server terminal it shows to drop the unread input does it by the owner, never by the
    /// service directly. A source scan, because the panes need a window server.
    #[test]
    fn the_origin_of_a_question_has_the_place_of_the_program_and_the_owner_is_asked_to_drop() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn view_origin(").expect("view_origin");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("identity: self.view_identity(),"));
        assert!(body.contains("path: self.view_path(),"));
        let at = pane.find("fn view_options(").expect("view_options");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("self.host().shown_dropper(self.uuid())"));
        assert!(
            !pane.contains("hold_service::"),
            "the pane's modules do not bind to the application's"
        );
    }

    /// The bytes of a view's files cross through the folder the pane's owner keeps beside the
    /// program, and every way a view ends takes its transfers with it: the pane offers the folder
    /// when its session is made (the program's first `hello` is answered with it), the files of
    /// a view are told the way to it, the three actions of the session reach them, and the view's
    /// end — all of its ends go through `view_gone` — cuts what is under way. A source scan,
    /// because the panes need a window server.
    /// A terminal shown again whose past no longer holds the marks of the command that runs: the
    /// process table is asked before the probes run, since they start from the running command
    /// (a program that reads the keyboard is what takes the dock down). A source scan.
    #[test]
    fn a_program_in_front_of_a_terminal_shown_again_is_a_command_before_the_probes_run() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn front_polled(").expect("the poll");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        let front = body.find("note_program_in_front(").expect("asked");
        let probes = body.find("Wake::command_started(").expect("the probes");
        assert!(front < probes, "{body}");
        assert!(body.contains("job_in_foreground("), "{body}");
        assert!(body.contains("!parent.has_shell()"), "{body}");
        assert!(body.contains("!self.shows_kept_terminal()"), "{body}");
        // Both wait for the terminal's process as for its past: the pid of a terminal found
        // again comes after its bytes, and asked without it the process table says nothing.
        let wait = body.find("!session.front_known()").expect("the wait");
        assert!(wait < front, "{body}");
        assert!(!body.contains("session.replaying()"), "{body}");
        // And nothing else starts them for a terminal shown again: one moment, not two.
        assert_eq!(pane.matches("note_program_in_front(").count(), 1);
        assert_eq!(pane.matches("Self::front_polled").count(), 3);
    }

    /// A probe that finds no pid looks again with the next output while one is still to come (a
    /// terminal found again whose relay has not said it), and not when none will: a probe asked
    /// once too early otherwise left the pane a shell under a program for as long as it ran. A
    /// source scan.
    #[test]
    fn a_probe_that_finds_no_pid_looks_again_while_one_is_to_come() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let identity = body_of("    pub(crate) fn probe_identity(");
        let no_pid = identity
            .find("let Some(child) = session.child_pid() else {")
            .expect("the pid");
        assert!(
            identity[no_pid..].contains("undecided: !session.child_settled()"),
            "{identity}"
        );
        let program = body_of("    pub(crate) fn probe_program(");
        let no_pid = program
            .find("let Some(child) = session.child_pid() else {")
            .expect("the pid");
        assert!(
            program[no_pid..].starts_with(
                "let Some(child) = session.child_pid() else {\n            return !session.child_settled();"
            ),
            "{program}"
        );
    }

    #[test]
    fn the_folder_is_offered_when_the_session_is_made_and_the_views_end_cuts_its_transfers() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let options = body_of("fn view_options(");
        assert!(options.contains("self.stage_offer()"));
        assert!(options.contains("options.stage ="));
        assert!(options.contains("self.ivars().stage.replace("));
        assert!(body_of("fn view_files_for(").contains("files.with_way("));
        let gone = body_of("fn view_gone(");
        assert!(gone.contains("end_transfers()"));
        // The places an application's promise waits on go with the view: cancelled, not hanging.
        assert!(gone.contains("end_places()"));
        for ending in ["fn end_view(", "fn drop_view("] {
            assert!(body_of(ending).contains("self.view_gone()"), "{ending}");
        }
        let drain = body_of("pub(crate) fn drain_views(");
        for arm in [
            "Action::StageFile {",
            "files.stage(stage, &handle, offset, &pipe)",
            "Action::FetchFile {",
            "files.fetch(fetch, &handle, offset, size, &pipe)",
            "Action::Unstage { transfer }",
            "files.unstage(transfer)",
        ] {
            assert!(drain.contains(arm), "{arm}");
        }
    }

    /// The folder a pane's programs are offered is the machine's they run on: the server account's
    /// when the pane shows a terminal a server keeps (asked of the one gate, before anything else),
    /// none when an `ssh` of the user's own is in front, this Mac's otherwise — and it is offered
    /// again whenever that changes: at the pane's remote edge, and when the account's folder is
    /// made after the edge ran. A source scan, because the panes need a window server.
    #[test]
    fn the_folder_offered_is_the_machines_the_program_runs_on_and_is_offered_again_when_it_changes()
    {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |source: &str, name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            source[at..at + source[at..].find("\n    }\n").expect("its end")].to_owned()
        };
        let offer = body_of(pane, "fn stage_offer(");
        let gate = offer.find("self.server_target()").expect("asks the gate");
        let unprobed = offer
            .rfind("self.host().kept_terminal(")
            .expect("tells a server's terminal the probe has not found");
        let plain = offer.find("remote_target()").expect("tells a plain ssh");
        let here = offer.find("self.host().stage_folder(").expect("this Mac's");
        assert!(
            gate < unprobed && unprobed < plain && plain < here,
            "the gate first, a terminal not yet probed next, a plain ssh after it, this Mac last"
        );
        assert!(offer.contains("Offered::server("));
        assert!(offer.contains("stage_account(&shown.account)"));
        assert!(body_of(pane, "pub(crate) fn remote_edge(").contains("self.refresh_stage()"));
        assert!(body_of(pane, "pub(crate) fn refresh_stage(").contains("session.offer_stage("));

        // The account's folder is made on a thread of the service: the notice reaches every pane
        // that shows a terminal of the account.
        let service = include_str!("hold_service.rs");
        assert!(service.contains("staged: Box::new(stage_ready)"));
        assert!(body_of(service, "fn stage_ready(").contains("app.stage_ready(&account)"));
        let app = include_str!("app.rs");
        let notice = body_of(app, "pub(crate) fn stage_ready(");
        assert!(notice.contains("shown.account == account"));
        assert!(notice.contains("pane.refresh_stage()"));
    }

    /// The connection-lost veil stops at the dock's context row — the line typed into the
    /// remote dock's input row is a picture of a moment that has passed, like the grid, and
    /// the context row keeps saying what is going on. The measure is
    /// [`grid::veil_clear_rows`] (its own test holds the arithmetic); this scan holds that the
    /// frame asks it and not the dock's whole share. A source scan, because the pane needs a
    /// window server.
    #[test]
    fn the_connection_veil_stops_at_the_context_row() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn place_link_veil(").expect("the placement");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("grid::veil_clear_rows(ivars.dock_rows.get())"));
        assert!(!body.contains("dock_px(\n            ivars.dock_rows.get()"));
    }

    /// A pane that owes a program its view (a new bateri showing the terminal, a connection that
    /// came back) waits for the server's word since the terminal was attached: a program is
    /// offered the restart over whatever of a view is left, a shell ends the view with nothing
    /// written, and a program that said it ended, and another terminal, owe nothing.
    #[test]
    fn a_view_owed_to_a_server_terminal_waits_for_the_servers_word() {
        use super::{Owed, owed_offer};
        use crate::launch::Resume;
        use bt_core::pencere::State;
        use bt_shell_common::kablo::SessionId;
        use bt_shell_common::kablo::service::{PaneLink, Shown};
        let owed = Resume {
            account: "u@rasp:22".into(),
            terminal: "t35".into(),
        };
        let shown = |program: Option<&str>| Shown {
            account: "u@rasp:22".into(),
            host: "rasp".into(),
            argv: vec!["ssh".into(), "rasp".into()],
            terminal: SessionId::new("t35").expect("an id"),
            program: program.map(str::to_owned),
            program_fresh: true,
            link: PaneLink::Live,
            taken_by: None,
        };
        let open = Some(State::Open);
        assert_eq!(
            owed_offer(&owed, &shown(None), open),
            Owed::Wait,
            "not said"
        );
        let stale = Shown {
            program_fresh: false,
            ..shown(Some("node"))
        };
        assert_eq!(
            owed_offer(&owed, &stale, open),
            Owed::Wait,
            "said before the connection went: the program may have ended since"
        );
        let stale_shell = Shown {
            program_fresh: false,
            ..shown(Some("bash"))
        };
        assert_eq!(owed_offer(&owed, &stale_shell, open), Owed::Wait);
        let gone = Shown {
            link: PaneLink::Reconnecting,
            ..shown(Some("node"))
        };
        assert_eq!(
            owed_offer(&owed, &gone, open),
            Owed::Wait,
            "the bridge went"
        );
        // Whatever is left of a view: one that is up, one on its way, an offer that may have gone
        // nowhere and one whose time ran out while the connection was gone.
        for view in [State::Open, State::Opening, State::Offered, State::Idle] {
            assert_eq!(
                owed_offer(&owed, &shown(Some("node")), Some(view)),
                Owed::Offer,
                "{view:?}"
            );
            for program in ["zsh", "-bash", "fish"] {
                assert_eq!(
                    owed_offer(&owed, &shown(Some(program)), Some(view)),
                    Owed::ProgramGone,
                    "{program} {view:?}"
                );
            }
        }
        for view in [Some(State::Ended), None] {
            assert_eq!(
                owed_offer(&owed, &shown(Some("node")), view),
                Owed::Forget,
                "{view:?}"
            );
        }
        let other = Shown {
            terminal: SessionId::new("t36").expect("an id"),
            ..shown(Some("node"))
        };
        assert_eq!(
            owed_offer(&owed, &other, open),
            Owed::Forget,
            "another terminal"
        );
    }

    /// What the ledger says of a view and how the launch was reached decide whether it waits, and
    /// which of its two cards it has: the one for a view whose page stopped is not the one for a
    /// quit that was not expected, whichever way the bateri after it was left.
    /// An open that ended before its view ran, with the program told, and an offer the program
    /// let pass are forgotten by the ledger; the end of a view that ran is not this, nor an offer
    /// that runs out while the terminal is away.
    #[test]
    fn the_ledger_forgets_a_view_whose_open_ended_before_it_ran() {
        use bt_core::pencere::{Ended, Ending};
        let ending = |why, ran| Ending { why, ran };
        let refused = Ended::Failed {
            code: "screen",
            words: None,
        };
        assert!(super::no_view_came(&ending(refused.clone(), false)));
        assert!(!super::no_view_came(&ending(refused, true)));
        assert!(super::no_view_came(&ending(Ended::NotOpenedAgain, false)));
        assert!(!super::no_view_came(&ending(Ended::ProgramEnded, false)));
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let forget = body_of("    fn forget_view_that_did_not_open(");
        assert!(forget.contains("self.host().view_changed(self.uuid(), false, None)"));
        for guard in [
            "!no_view_came(ending)",
            "self.program_page_up()",
            "self.view_host().is_some()",
            "view_hold.borrow().is_some()",
            "view_owed.borrow().is_some()",
            "self.connection().is_passive()",
        ] {
            assert!(forget.contains(guard), "{guard}");
        }
        // Every end the conversation tells is looked at.
        let drain = body_of("    pub(crate) fn drain_views(");
        assert!(drain.contains("self.forget_view_that_did_not_open(&ending)"));
    }

    #[test]
    fn a_view_waits_after_an_unexpected_quit_or_an_unanswered_card_and_says_which() {
        use super::{WaitCause, Why};
        let open = super::ViewMark {
            program: Some("linearpen".to_owned()),
            waits: None,
        };
        let asked = super::ViewMark {
            waits: Some(WaitCause::Quit),
            ..open.clone()
        };
        let stopped = super::ViewMark {
            waits: Some(WaitCause::Stopped),
            ..open.clone()
        };
        // After a clean quit, or an update's relaunch, or a connection that came back in a run
        // that was fine (which never comes here at all): the view is offered a restart by itself.
        assert_eq!(super::hold_at_launch(&open, false), None);
        // After any unexpected quit — a crash, a forced quit, a power cut — it waits, and the
        // card says the quit.
        assert_eq!(super::hold_at_launch(&open, true), Some(Why::Quit));
        // A card nobody answered keeps it waiting through a quit that was clean, saying what it
        // said: the quit for one that asked after a quit, "stopped" for a page that failed.
        assert_eq!(super::hold_at_launch(&asked, false), Some(Why::Quit));
        assert_eq!(super::hold_at_launch(&stopped, false), Some(Why::Stopped));
        // A page that stopped and a bateri that then quit unexpectedly: it did stop.
        assert_eq!(super::hold_at_launch(&stopped, true), Some(Why::Stopped));
        // And only a quit that was not expected says "quit unexpectedly".
        assert_eq!(super::hold_at_launch(&open, false), None);
        // A row an earlier bateri wrote has no name and is the same.
        let nameless = super::ViewMark {
            program: None,
            waits: None,
        };
        assert_eq!(super::hold_at_launch(&nameless, true), Some(Why::Quit));
        assert_eq!(super::hold_at_launch(&nameless, false), None);
        // What the ledger keeps is what the card says, both ways round.
        for why in [Why::Quit, Why::Stopped] {
            assert_eq!(super::why_of(super::wait_of(why)), why);
        }
        // And the words are the card's: the title of the one for a stopped page says so after a
        // clean quit as well.
        let card =
            bt_shell_common::apps::card::Card::for_waiting_view(Some("linearpen"), Why::Stopped);
        assert_eq!(card.title(), "linearpen\u{2019}s view stopped.");
        let card =
            bt_shell_common::apps::card::Card::for_waiting_view(Some("linearpen"), Why::Quit);
        assert_eq!(
            card.title(),
            "linearpen was open when bateri quit unexpectedly."
        );
    }

    /// The legs of a view that waits that the kept terminal of this Mac does not have: the one a
    /// server keeps (its restart is owed until the server says the program is there, and goes
    /// through the same gate, and the card's answer offers it to the program and not to a shell)
    /// and the pane that has no terminal kept (the program's end is its conversation's). Each
    /// ends in the same place: the card and the ledger's mark go with the program, and nothing
    /// else ends them. Source scans, because the panes need a window server; what they do not
    /// say — the sequences — the pure parts do ([`hold_at_launch`], [`owed_offer`]), and kablo's
    /// news of a program of this Mac's terminals is a test of its own
    /// (`a_pane_of_this_mac_is_told_once_when_the_program_in_front_of_its_terminal_changes`).
    #[test]
    fn a_view_that_waits_on_a_server_or_without_a_kept_terminal_ends_with_its_program_too() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |signature: &str| {
            let at = pane
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The server's leg. Born holding, with the restart owed to the program, not offered now.
        let born = pane
            .find("let shown_again = session.is_shown_again();")
            .expect("the terminal shown again");
        let born = &pane[born..born
            + pane[born..]
                .find("nudge_program(&session);")
                .expect("nudge")];
        let held = born.find("self.hold_view(").expect("held at launch");
        assert!(born[held..].contains("held.as_ref().is_some_and(|held| held.resume.is_some())"));
        assert!(
            born.contains("self.ivars().view_owed.replace(Some(resume))"),
            "{born}"
        );
        // Paid by the server's word, through the gate and as an offer to the program; a program
        // that is not there ends the hold, and the card's answer offers the same way.
        let owed = body_of("    fn offer_owed_view(");
        assert!(
            owed.contains("Owed::Offer => self.restart_view_offered(&session, Session::restart_view_to_program)"),
            "{owed}"
        );
        assert!(owed.contains("Owed::ProgramGone"), "{owed}");
        let reopen = body_of("    pub(crate) fn reopen_view(");
        assert!(reopen.contains("hold.to_program"), "{reopen}");
        // The server's word is the news that ends the card of a program that is not there.
        let news = body_of("    pub fn server_program_changed(");
        assert!(news.find("self.offer_owed_view()") < news.find("self.check_view_hold()"));
        let hold_service = include_str!("hold_service.rs");
        let told = &hold_service[hold_service.find("fn program_changed(").expect("the news")..];
        assert!(
            told[..told.find("\n}\n").expect("its end")].contains("pane.server_program_changed()")
        );
        // Where the terminal is kept (here or on a server) the card goes when the shell is in
        // front: the server's word, or the shell kablo says is in front of this Mac's terminal.
        let check = body_of("    fn check_view_hold(");
        assert!(check.contains("kept_terminal(self.uuid())"), "{check}");
        assert!(check.contains("program_fresh"), "{check}");
        assert!(check.contains("local_program(self.uuid())"), "{check}");
        // A pane with no terminal kept has the conversation's own end: the command ending, which
        // is the session's `Action::DestroyView`, and that ends the hold with the view.
        assert!(
            body_of("    pub(crate) fn drain_views(")
                .contains("Action::DestroyView => self.end_view()")
        );
        let end = body_of("    fn end_view(");
        assert!(
            end.find("self.end_view_hold()") < end.find("self.program_page_up()"),
            "{end}"
        );
        // Nothing but these ends a hold: the ledger and the card go in the one function.
        assert_eq!(
            pane.matches("self.end_view_hold()").count(),
            4,
            "its callers"
        );
    }

    /// The gate is the one place every restart comes to, the card's answer goes through it, and
    /// what waits is let go of where its program is gone. Source scans, because the panes need a
    /// window server.
    #[test]
    fn a_view_that_waits_is_held_back_in_the_one_place_and_ends_with_its_program() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |signature: &str| {
            let at = pane
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // Held back before the program is told anything, with its card up.
        let offered = body_of("    fn restart_view_offered(");
        assert!(
            offered.find("view_hold").expect("the gate")
                < offered.find("restart(session)").unwrap(),
            "{offered}"
        );
        assert!(offered.contains("self.want_view_card(hold)"), "{offered}");
        // The answer offers the restart the way the offer was held back, through the same place.
        let reopen = body_of("    pub(crate) fn reopen_view(");
        assert!(
            reopen
                .contains("self.restart_view_offered(&session, Session::restart_view_to_program)")
        );
        assert!(reopen.contains("self.restart_view_offered(&session, Session::restart_view)"));
        // Born holding (from the ledger and the launch), written beside the terminal at once.
        let born = pane
            .find("let shown_again = session.is_shown_again();")
            .expect("the terminal shown again");
        let born = &pane[born..born
            + pane[born..]
                .find("nudge_program(&session);")
                .expect("nudge")];
        assert!(born.contains("hold_at_launch(&mark, self.host().launch_was_unexpected())"));
        assert!(born.contains("self.hold_view("));
        // What the ledger keeps is why the card waits, so that the next launch says the same.
        assert!(
            body_of("    fn hold_view(")
                .contains("self.host().view_waits(self.uuid(), Some(wait_of(why)))")
        );
        // Gone with the program: the server's word that a shell is in front, the shell speaking
        // after kablo says so, the conversation ending; a program that is not there when the
        // server answers; another view opening.
        assert!(body_of("    pub fn server_program_changed(").contains("self.check_view_hold()"));
        // Only the news ends a card, and the one place that tells it: what kablo last said of a
        // terminal of this Mac can be older than the view (a program that has just started is still
        // "zsh"), and reading it from anywhere else ended the card for a view nobody opens again.
        assert_eq!(pane.matches("self.check_view_hold()").count(), 1);
        let check = body_of("    fn check_view_hold(");
        assert!(check.contains("program::is_shell_name"), "{check}");
        assert!(check.contains("self.end_view_hold()"), "{check}");
        let end = body_of("    fn end_view_hold(");
        assert!(end.contains("view_notice_dropped("), "{end}");
        assert!(
            end.contains("view_changed(self.uuid(), false, None)"),
            "{end}"
        );
        assert!(body_of("    fn end_view(").contains("self.end_view_hold()"));
        let owed = body_of("    fn offer_owed_view(");
        assert!(owed.matches("self.end_view_hold()").count() == 2, "{owed}");
        for start in ["    fn start_native_view(", "    fn start_view("] {
            assert!(body_of(start).contains("self.drop_view_hold()"), "{start}");
        }
    }

    /// A page that fails is the page's alone: what runs for it is in its error boundary, the
    /// failure only says so where it was caught, and the page comes down on a later turn — as a
    /// view that waits behind its card, which the program is not told of (`closed`) and the ledger
    /// still says is open. A source scan: it needs a window server and a page that fails.
    #[test]
    fn a_page_that_fails_comes_down_later_and_waits_behind_its_card_and_the_program_is_not_told() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |signature: &str| {
            let at = pane
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The entries that run the page's code or what it said, on the main thread.
        for (signature, guard) in [
            (
                "    pub(crate) fn drain_page(",
                "handle.guard(\"what the page said\"",
            ),
            (
                "    pub(crate) fn page_field_changed(",
                "handle.guard(\"a field's text\"",
            ),
            (
                "    pub(crate) fn page_field_focused(",
                "handle.guard(\"the keyboard\"",
            ),
            (
                "    pub(crate) fn drain_views(",
                "handle.guard(\"a message\"",
            ),
            (
                "    pub(crate) fn drain_views(",
                "handle.guard(\"the room\"",
            ),
        ] {
            assert!(body_of(signature).contains(guard), "{signature}: {guard}");
        }
        // Registered where every page is: the debug page's and the program's.
        let fields = body_of("    fn page_fields(");
        assert!(fields.contains("handle.watch_failure("), "{fields}");
        // Said where it was caught, nothing taken down there: a block on the main queue does it.
        let said = body_of("    fn page_failed(");
        assert!(said.contains("exec_async("), "{said}");
        assert!(!said.contains("take_page_down"), "{said}");
        let down = body_of("    fn take_failed_page_down(");
        // The program is told nothing and the ledger keeps the view: no failure to the session
        // (`view_failed` closes the program's view with an error), no end of the view.
        for told in [
            "view_failed(",
            "end_view()",
            "view_changed(",
            "restart_view",
        ] {
            assert!(!down.contains(told), "{told}: {down}");
        }
        assert!(down.contains("self.take_page_down()"), "{down}");
        assert!(down.contains("native_view::contained("), "{down}");
        assert!(!down.contains("catch_unwind"), "{down}");
        // Only the page that failed, not one a view that began since put up; and the keyboard it
        // may have taken with it goes back to the terminal.
        assert!(down.contains("handle.failed()"), "{down}");
        assert!(
            down.contains("makeFirstResponder(Some(self.view()))"),
            "{down}"
        );
        assert!(
            down.contains("self.hold_view(name, Why::Stopped, false)"),
            "{down}"
        );
        assert!(down.contains("hold.held_back = true"), "{down}");
        assert!(down.contains("self.want_view_card(hold)"), "{down}");
    }

    /// The token a restart offers the program is a token it was handed unasked, and a program
    /// that never opens its view again must not leave it valid for as long as the pane lives:
    /// the offer has a time to be taken up (`Waits`), set where the offer is made. A call of
    /// `restart_view` anywhere else would offer a token with no clock behind it.
    #[test]
    fn a_restart_is_offered_only_where_the_offer_has_its_time() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let lines = || {
            pane.lines()
                .filter(|line| !line.trim_start().starts_with("//"))
        };
        assert_eq!(
            lines()
                .filter(|line| {
                    line.contains(".restart_view()") || line.contains(".restart_view_to_program()")
                })
                .count(),
            0,
            "no call but through the function that sets the time"
        );
        let calls = lines().filter(|line| line.contains("Session::restart_view"));
        for call in calls {
            assert!(call.contains("restart_view_offered("), "{call}");
        }
        let at = pane.find("fn restart_view_offered(").expect("the offer");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("restart(session)"));
        assert!(body.contains("restart_offered()") && body.contains("wait_for_view("));
    }

    /// A session is opened to host views with how its shell is found from its child (`login(1)`
    /// forks it on macOS: the child's own pid is not the shell's group, and a pane that took it
    /// for one answered a `hello` into a line editor) and with the pane's area in points (the
    /// grid's device pixels are twice that on a Retina display).
    #[test]
    fn a_pane_gives_its_session_how_to_find_the_shell_and_the_area_in_points() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn view_options(").expect("view_options");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("shell_parent: ShellParent"));
        assert!(body.contains("jobs::shell_group(shell_parent, child, &SystemTable)"));
        assert!(body.contains("pencere_view::content_size(self.bounds())"));
        // The parent is the one the command was chosen with, in the same branch.
        assert!(pane.contains("views: self.view_options(shell_parent),"));
    }

    /// A card over the pane's corner steps down under the find panel while it is open (they stand
    /// in the same corner) and goes back up when it closes: the card is stood again where the panel
    /// is opened and closed, and the place it is stood in follows the panel while it is shown.
    /// A source scan, because a pane needs a window server.
    #[test]
    fn a_corner_card_steps_down_under_the_find_panel_and_back_up() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let open = body_of("    fn open_search(");
        let shown = open.find("bar.show(").expect("the panel opens");
        assert!(open[shown..].contains("self.corner_card_moved()"), "{open}");
        let close = body_of("    pub(crate) fn close_search(");
        let hidden = close.find("bar.hide(").expect("the panel closes");
        assert!(
            close[hidden..].contains("self.corner_card_moved()"),
            "{close}"
        );
        // It goes back up when the panel has faded out (the callback), and the place it is
        // stood in keeps it under the panel until then (the panel holds the corner while it fades).
        assert!(
            close[hidden..].contains("pane.corner_card_moved()"),
            "{close}"
        );
        // The card is stood again and its owner is told, since the room under its top changed
        // (the card is made again where that changes what it shows).
        let moved = body_of("    fn corner_card_moved(");
        assert!(moved.contains("self.place_corner_card()"), "{moved}");
        assert!(moved.contains("self.host().resized("), "{moved}");
        let place = body_of("    pub(crate) fn place_corner_card(");
        assert!(place.contains("self.corner_card_top()"), "{place}");
        let top = body_of("    pub(crate) fn corner_card_top(");
        assert!(top.contains(".filter(|bar| bar.holds_corner())"), "{top}");
        assert!(top.contains("SearchBar::resting_frame"), "{top}");
        assert!(top.contains("card_top_inset("), "{top}");
    }

    /// A pane opened for a program waits for it under a cover and wears it once: put on at the
    /// pane's birth and for no other pane, taken off where there is something to see — the
    /// program's view, of either kind, or anything the terminal has drawn, asked at an edge of
    /// output — and never put back. Such a pane reserves no dock: no shell will give it a prompt,
    /// on this computer or on a server, and the reserve would be an empty dock under the program.
    /// A source scan, because a pane needs a window server.
    #[test]
    fn a_pane_opened_for_a_program_waits_under_a_cover_until_there_is_something_to_see() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // Born with the pane, for a program's pane alone, and armed with it.
        let born = body_of("    pub(crate) fn new(");
        assert!(born.contains(
            "let program_wait = launch\n            .program\n            .is_some()\n            \
             .then(|| ProgramWait::new(mtm, &theme, reduce_motion));"
        ));
        assert!(
            born.contains("if program_wait.is_some() {\n                        probe.rearm();")
        );
        assert_eq!(pane.matches("ProgramWait::new(").count(), 2);
        // Under the veils, which dim it as they dim a view.
        let place = |word: &str| born.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(place("this.addSubview(wait);") < place("this.addSubview(&link_veil);"));
        // A web view takes it off at its start; a view the pane draws keeps it on, or puts one
        // on, until its first page — in every pane, however it was opened.
        let view = body_of("    fn start_view(");
        let place = |word: &str| view.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(place("self.wait_for_page();") < place("let waited = self.end_program_wait();"));
        let page = body_of("    fn wait_for_page(");
        assert!(page.contains("ivars.page_wait.set(true);"));
        assert!(page.contains("ProgramWait::new("));
        // The first page ends it, asked where the page is drained; so does the view's end.
        assert!(body_of("    fn page_drew(").contains("handle.page().root().is_some()"));
        assert!(body_of("    pub(crate) fn drain_page(").contains("self.page_drew();"));
        assert!(body_of("    fn view_gone(").contains("self.end_program_wait();"));
        // So does what the terminal draws, and only that: output that draws nothing asks again.
        let probe = body_of("    fn probe_program_wait(");
        assert!(probe.contains("|| self.ivars().page_wait.get()"));
        assert!(probe.contains("session.shows_nothing()"));
        assert!(probe.contains("if self.end_program_wait() {"));
        // Once: the cover is taken, not read, and the header's words go with it.
        let end = body_of("    fn end_program_wait(");
        assert!(end.contains("self.ivars().program_wait.take()"));
        assert!(end.contains("self.ivars().wait_words.replace(None);"));
        // While it waits the header says what is on its way, after a view's own words.
        let head = body_of("    pub fn view_head(");
        let place = |word: &str| head.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(place(".page_words") < place(".wait_words"));
        // No dock is reserved, before the start and at it.
        let rows = body_of("fn birth_dock_rows(");
        assert!(rows.contains("if birth.launch.program.is_some() {\n        0"));
        assert!(body_of("    pub fn start(").contains("let rows = birth_dock_rows(&birth);"));
        assert!(
            body_of("    fn reserved_dock_rows(")
                .contains(".map_or(self.ivars().dock_rows.get(), birth_dock_rows)")
        );
        assert_eq!(pane.matches("integration.dock_rows").count(), 1);
    }

    /// The program a click opens a path in reads no startup file: it is started in a shell's
    /// place. So it is given what the person's shell has, as the shell last said, under
    /// everything that is said of the pane itself; the click takes the last answer and asks
    /// again behind the start, and waits for nothing. With no answer the program starts as it
    /// did before: with what keeps its terminal has.
    #[test]
    fn a_program_started_in_a_shells_place_is_given_what_the_persons_shell_has() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane
            .find("let program_env = program")
            .expect("the program's environment");
        let chosen = &pane[at..at + pane[at..].find(";\n").expect("its end")];
        // This computer's program alone: a server's shell is not this computer's.
        assert!(chosen.contains(".filter(|_| held.is_none())"));
        let at = pane
            .find("env: program_env")
            .expect("the session's environment");
        let chain = &pane[at..at + pane[at..].find(".collect()").expect("its end")];
        let place = |word: &str| chain.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(place("program_env") < place(".chain(extra_env)"));
        assert!(place(".chain(extra_env)") < place(".chain(system_locale)"));
        assert!(place(".chain(system_locale)") < place(".chain(integration)"));

        let app = include_str!("app.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app
            .find("let env = child::login_env()")
            .expect("the click's environment");
        let start = &app[at..at + app[at..].find("..Start::default()").expect("the start")];
        assert!(start.contains(".unwrap_or_default();"));
        assert!(start.contains("child::refresh_login_env();"));
        assert!(start.contains("runs: PaneRuns::Program { keep_open: false },"));
    }

    /// The program a click opens a path in, and the one a command starts (`bateri split --
    /// PROGRAM`), is started in the shell's place, as the terminal's own process: it leads the
    /// tty's foreground group itself. A pane that took it for its shell saw the shell in front
    /// for as long as it ran and never answered its `hello`, and the program (textpen) fell back
    /// to the person's `$EDITOR` in the floating pane. So the pane says there is no shell, from
    /// what it runs, where the command is chosen, and the views are opened with that.
    #[test]
    fn a_pane_whose_child_is_a_program_tells_its_views_there_is_no_shell() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        // What the pane runs says it, for a program a click started and one a command started.
        assert!(pane.contains(".then(|| runs.shell_parent())"));
        assert!(
            pane.contains("None => (local_program.or(shell.0), says.unwrap_or(shell.1), None),")
        );
        let at = pane.find("fn view_options(").expect("view_options");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        let branch = body
            .find("if shell_parent.has_shell() {")
            .expect("the branch");
        let other = body[branch..].find("} else {").expect("the other arm");
        assert!(
            body[branch + other..]
                .trim_start_matches("} else {")
                .trim_start()
                .starts_with("ShellGroup::no_shell()")
        );
    }

    /// The news that a view has something for the pane arrives on the reader's thread, possibly
    /// under the `Term` lock (a command's end that tore the view down): it takes nothing and posts
    /// one job, which the comment says as `Wake` does — not "no `Term` lock held".
    #[test]
    fn the_news_of_a_view_is_a_job_posted_with_nothing_taken() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane
            .find("    fn view_changed(&self) {")
            .expect("view_changed");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("`Term` lock may be held"), "{body}");
        assert!(!body.contains("no `Term` lock"), "{body}");
        for taken in ["session", "lock(", ".lock()", "borrow"] {
            assert!(
                !body.contains(taken),
                "nothing is taken in the news: {taken}"
            );
        }
        assert!(body.contains("pane.drain_views()"));
        let wake = include_str!("../../bt-core/src/wake.rs");
        assert!(
            wake.contains("possibly under it when a command's"),
            "the trait says the `Term` lock may be held"
        );
    }

    /// A module's page is a program's view, and every way a view goes takes the page down with
    /// it: the session's `DestroyView` (`end_view`), the pane's closing and a handover
    /// (`drop_view`, which `quiesce` calls). A source scan: what it guards needs a window server
    /// and a program with a view in a pane; a way out that forgot the page would leave a module
    /// running under a terminal nobody can reach.
    #[test]
    fn every_way_a_view_goes_takes_a_modules_page_down_with_it() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        for signature in ["    fn end_view(&self) {", "    fn drop_view(&self) {"] {
            let body = body(signature);
            assert!(body.contains("program_page_up()"), "{signature}: {body}");
            assert!(body.contains("take_page_down()"), "{signature}: {body}");
        }
        assert!(
            body("    fn quiesce(").contains("self.drop_view()"),
            "the pane's closing drops its view"
        );
        // The program's view is a view for everything that asks (the menu's greys, the
        // handover's record, the restart a coming-back screen offers) and a web view for the
        // one thing that is the web view's: the terminal's frames stopping.
        assert!(body("    pub(crate) fn shows_view(").contains("self.program_page_up()"));
        assert!(body("    pub fn set_visibility(").contains("!self.shows_web_view()"));
    }

    /// What reaches the program from a module's page goes by the session's one gate
    /// (`Session::module_message`, which writes only while the view is open), only for the
    /// program's page, and ⌃C and the header's button are the program's, as a web view's are.
    #[test]
    fn a_modules_words_go_to_the_program_by_the_one_gate_and_its_interrupt_is_the_programs() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // What the page said is done by the pane as the page's host, in the drive's order.
        let drain = body("    pub(crate) fn drain_page(");
        assert!(
            drain.contains("drained.deliver(&mut PageHost(self))"),
            "{drain}"
        );
        let send = body("    fn send(&mut self, message: String) {");
        assert!(send.contains("pane.program_page_up()"), "{send}");
        assert!(send.contains("session.module_message(&message)"), "{send}");
        let ended = body("    fn ended(&mut self, why: PageFault) {");
        assert!(
            ended.contains("session.view_failed(&why.to_string())"),
            "{ended}"
        );
        assert!(
            pane.matches("module_message(").count() == 1,
            "nothing else writes a module's words"
        );
        // On the page or in one of its fields: ⌃C is the program's wherever the keyboard is.
        let signal = body("    fn page_signal(");
        assert!(signal.contains("self.interrupt_program()"), "{signal}");
        let key = body("    pub(crate) fn page_key(");
        assert!(key.contains("self.page_signal(event)"), "{key}");
        // The page reads ⌃ with a letter, and ⇧⇥, as its editors do, going down and going up.
        assert!(key.contains("event_key_of(event)"), "{key}");
        let up = body("    pub(crate) fn page_key_up(");
        assert!(up.contains("event_key_of(event)"), "{up}");
        let field = body("    fn page_field_command(");
        assert!(field.contains("self.page_signal(event)"), "{field}");
        assert!(
            signal.contains("self.signal_program(character)"),
            "{signal}"
        );
        // The header's button over a program's page is ⌃C to the program.
        let native = body("    fn start_native_view(");
        assert!(native.contains("pencere_view::Exit::Quit"), "{native}");
        assert_eq!(
            crate::pencere_view::Exit::Quit.action(),
            objc2::sel!(quitProgram:)
        );
        // A page's wish to close ends a debug demo and nothing a program opened.
        let close = body("    fn close(&mut self) {");
        assert!(close.contains("!self.0.program_page_up()"), "{close}");
        assert!(close.contains("self.0.take_page_down()"), "{close}");
        assert!(!close.contains("close_view"), "{close}");
    }

    /// The person's ask to quit has one way into the tty, `signal_program`: ⌃C of a native page or
    /// of a web view, ⌃\ and ⌃Z of both, and the header's Quit (`quitProgram:` →
    /// `interrupt_program`). It writes the character and tells the session, which ends the view
    /// of a program whose end the stream said (§10.3, §14). A second way would be a ⌃C that
    /// leaves that out. A source scan: the pane needs a window server.
    #[test]
    fn every_signal_the_person_sends_a_program_asks_it_to_quit_in_the_one_place() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let signal = body("    pub(crate) fn signal_program(");
        let wrote = signal.find("session.write(&[character])").expect(signal);
        let asked = signal.find("session.ask_program_to_quit()").expect(signal);
        assert!(wrote < asked, "{signal}");
        assert!(
            body("    pub(crate) fn interrupt_program(").contains("self.signal_program("),
            "the header's Quit and ⌃C are a signal"
        );
        assert_eq!(
            pane.matches("ask_program_to_quit(").count(),
            1,
            "the ask is made in one place"
        );
        let web = include_str!("pencere_view.rs");
        assert!(
            web.contains("pane.signal_program(character)"),
            "a web view's ⌃C, ⌃\\ and ⌃Z are signals of the same way"
        );
        assert!(
            !web.contains("session.write(&[INTERRUPT"),
            "a web view writes no ⌃C of its own"
        );
    }

    /// A key the page chose for a copy is a program's word and `osc52 = "off"` keeps it from the
    /// pasteboard; the system's own copy and cut keys, and the Edit menu's, are the person's.
    #[test]
    fn under_off_an_editors_copy_reaches_the_pasteboard_only_on_the_system_copy_keys() {
        use bt_shell_common::native_view::{Key, Mods, Press};
        let command = Mods {
            command: true,
            ..Mods::default()
        };
        let keys = [
            (Some((Key::Character('c'), command)), true),
            (Some((Key::Character('x'), command)), true),
            // A keymap line, a letter the page bound to `copy`, with or without a modifier.
            (Some((Key::Character('a'), Mods::default())), false),
            (Some((Key::Function(6), Mods::default())), false),
            (Some((Key::Character('a'), command)), false),
            (
                Some((
                    Key::Character('c'),
                    Mods {
                        shift: true,
                        ..command
                    },
                )),
                false,
            ),
        ];
        for (key, person) in keys {
            let key = key.map(|(key, mods)| Press::new(key, mods));
            assert_eq!(
                super::editor_key_may_copy(super::Osc52::Off, key),
                person,
                "{key:?}"
            );
            assert!(
                super::editor_key_may_copy(super::Osc52::Copy, key),
                "{key:?}"
            );
        }
        // The route is where it is asked, and a route's copy is written nowhere else.
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let route = &pane[pane.find("fn page_editor_route").expect("the route")..];
        let route = &route[..route.find("\n    }\n").expect("its end")];
        let copy = route
            .find("Route::Copy(text) | Route::Cut(text)")
            .expect(route);
        let gate = route.find("editor_key_may_copy(mode, key)").expect(route);
        let write = route.find("clipboard::copy(").expect(route);
        assert!(copy < gate && gate < write, "{route}");
    }

    /// The keyboard goes where a program asks only when the person is there: a page's `keyboard`
    /// (`PageHost::keyboard`) and `bateri split --focus` (`agent::put`) ask the same pane.
    #[test]
    fn what_a_program_asks_of_the_keyboard_is_let_through_where_the_person_has_it() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane
            .find("    fn keyboard(&mut self, to: Keyboard) {")
            .expect("keyboard");
        let keyboard = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(keyboard.contains("self.0.holds_keyboard()"), "{keyboard}");
        // An agent's reading goes by where the page's keyboard last was where the person is: the
        // host tells the session only once it has found the pane holds the keyboard, and not for a
        // program's word said where the person is not.
        assert!(
            keyboard
                .find("agent_session()")
                .is_some_and(|told| told > keyboard.find("holds_keyboard()").unwrap_or(usize::MAX)),
            "{keyboard}"
        );
        // The gate stands in `place`, before `put` makes the pane: the rule every keyboard-moving
        // command passes (the cursor is in the pane that asked, its web view's included, or bateri
        // is behind, or the pane goes to another window). `put` gives the keyboard to the new pane
        // only as that gate said: in each of the three places a pane is made (a card, a split, a
        // tab).
        let agent = include_str!("agent.rs");
        let place = &agent[agent.find("    fn place_on(").expect("place")..];
        let place = &place[..place.find("\n    }\n").expect("its end")];
        let keyboard = place.find("arrange::keyboard(").expect(place);
        let go = place.find("rule::go(").expect(place);
        let made = place.find("self.put(").expect(place);
        assert!(keyboard < made && go < made, "{place}");
        let put = &agent[agent.find("    fn put(").expect("put")..];
        let put = &put[..put.find("\n    }\n").expect("its end")];
        assert!(
            put.contains("let focus = place.focus;")
                && !put.contains("holds_keyboard")
                && put.matches("show_pane(").count() == 3
                && put.matches("if focus {").count() == 3,
            "{put}"
        );
    }

    /// What a reply asks of a field its own frame brings (a find bar opened, filled and given the
    /// keyboard in one reply) is done by the pane's host after the outline of that frame has made
    /// the field: the drive holds it for the frame (`Painted::held`), the link's build of the frame
    /// hands the frame to the pane right after the outline, and the pane does it as the rest of what
    /// a page said is done (`PageHost`: the field's text and what is selected in it, then the
    /// keyboard). A source scan: the field is AppKit's and needs a window server.
    #[test]
    fn what_a_frame_brings_for_a_field_a_reply_opened_is_done_by_the_host_after_its_outline() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The handle is told by the page's own frames, and the pane it tells is held weakly: the
        // closure is the handle's, the handle is the pane's.
        let fields = body("    fn page_fields(");
        assert!(fields.contains("handle.watch_held("), "{fields}");
        assert!(fields.contains("WeakId::new(self)"), "{fields}");
        assert!(fields.contains("pane.deliver_held(painted)"), "{fields}");
        // The outline is told first, in the same call, so that the fields are the pane's.
        let outline = fields.find("handle.watch_outline(").expect("the outline");
        assert!(outline < fields.find("handle.watch_held(").expect("held"));
        let held = body("    fn deliver_held(");
        assert!(
            held.contains("painted.deliver_held(&mut PageHost(self))"),
            "{held}"
        );
        // The host's `fill` and `keyboard` are the ones the drain does: a text and what is selected
        // in it ([`PageFill`]) first, the keyboard after.
        let host = body("    fn fill(&mut self, field: PageId, fill: PageFill) {");
        assert!(host.contains("fields.fill(field, &fill)"), "{host}");
        let host = pane
            .find("impl PageDriveHost for PageHost<'_>")
            .expect("the host");
        let host = &pane[host..];
        assert!(
            host.find("fn fill(").expect("fill") < host.find("fn keyboard(").expect("keyboard")
        );
    }

    /// A page's wakes come from the frames while its pane is seen and from the pane's own clock
    /// while it is not (the kit's specification, §4): a wake a reply asks between frames arms the
    /// link's clock and draws nothing, a pane that is covered wakes the page itself on the frames'
    /// clock and arms nothing for a page that waits for no wake, and a pane that becomes covered
    /// takes over from its frames at once. A source scan: what it guards needs a window server and
    /// a pane that is covered with a page up.
    #[test]
    fn a_pages_wakes_come_from_the_frames_while_it_is_seen_and_the_panes_clock_while_it_is_not() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The drive says which of the two a drain wants (`Drained::deliver`: a frame, else the
        // clock): a frame is the link's, and a wake alone arms the link's clock and draws nothing.
        let frame = body("    fn redraw(&mut self) {");
        assert!(frame.contains("link.poke_page()"), "{frame}");
        let armed = body("    fn rearm(&mut self) {");
        assert!(armed.contains("link.rearm_page()"), "{armed}");
        assert!(
            !armed.contains("poke_page"),
            "a wake alone is not a frame: {armed}"
        );
        let drain = body("    pub(crate) fn drain_page(");
        assert!(drain.contains("self.wake_unseen_page();"), "{drain}");
        let unseen = body("    fn wake_unseen_page(");
        assert!(unseen.contains("if self.ivars().seen.get()"), "{unseen}");
        assert!(
            unseen.contains("handle.page().wake_unseen(now)"),
            "{unseen}"
        );
        assert!(unseen.contains("frames_clock()"), "{unseen}");
        assert!(
            unseen.contains(
                "let Some(at) = handle.page().wake_unseen(now) else {\n            return;"
            ),
            "nothing is armed for a page that waits for no wake: {unseen}"
        );
        // And the page's own clock is the frames': the base of the link's tick stamps.
        assert!(
            pane.contains("fn frames_clock() -> f64 {\n    CACurrentMediaTime()\n}"),
            "the page is given the frames' clock"
        );
        assert!(unseen.contains("Self::unseen_wake_due"), "{unseen}");
        let due = body("    fn unseen_wake_due(");
        assert!(due.contains("if armed != number {"), "{due}");
        assert!(due.contains("self.drain_page()"), "{due}");
        let visibility = body("    pub fn set_visibility(");
        let seen = visibility
            .find("self.set_visible(visible)")
            .expect("the pane's seen");
        let woken = visibility
            .find("self.wake_unseen_page()")
            .expect("the clock takes over");
        assert!(seen < woken, "{visibility}");
    }

    /// What a page asks of the trackpad and the speaker reaches the application's service by the
    /// one path, keyed by the pane: the vibration only where the person is, the end of the view
    /// (the page taken down, the pane closing) ends both, and a sound still being decoded is
    /// drained again when the page gives up on it. A source scan: what it guards needs a window
    /// server and a page up.
    #[test]
    fn what_a_page_asks_of_the_trackpad_and_the_speaker_goes_to_the_service_and_ends_with_the_view()
    {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let haptic = body("    fn haptic(&mut self, haptic:");
        assert!(
            haptic.contains("self.up()") && haptic.contains("self.0.page_haptic(&haptic)"),
            "{haptic}"
        );
        let sound = body("    fn sound(&mut self, ask:");
        assert!(
            sound.contains("self.up()") && sound.contains("self.0.page_sound(&ask)"),
            "{sound}"
        );
        // The vibration is felt where the person is, by the one rule the service keeps.
        let felt = body("    fn page_haptic(");
        assert!(
            felt.contains("crate::feel::is_felt(")
                && felt.contains("self.is_active()")
                && felt.contains("self.holds_keyboard()")
                && felt.contains("self.view().page_pointer_is_over()"),
            "{felt}"
        );
        // A sound is no touch: it does not ask where the person is.
        let heard = body("    fn page_sound(");
        assert!(!heard.contains("is_active"), "{heard}");
        // The view's end: the page taken down and the pane closing.
        let down = body("    fn take_page_down(");
        assert!(down.contains("self.end_feel()"), "{down}");
        let quiesce = body("    fn quiesce(");
        assert!(quiesce.contains("self.end_feel()"), "{quiesce}");
        let ends = body("    fn end_feel(");
        assert!(ends.contains("feel.view_ended(self.id())"), "{ends}");
        // The page's own deadline for a sound it is still decoding.
        let drain = body("    pub(crate) fn drain_page(");
        assert!(drain.contains("self.wake_for_sounds();"), "{drain}");
        let waking = body("    fn wake_for_sounds(");
        assert!(waking.contains("sounds_deadline()"), "{waking}");
        assert!(waking.contains("Self::sounds_wake_due"), "{waking}");
        let due = body("    fn sounds_wake_due(");
        assert!(due.contains("if armed != number {"), "{due}");
        assert!(due.contains("self.drain_page()"), "{due}");
    }

    /// What a page of the kit asks to open goes to the session, only for the program's page: what
    /// the person asked for comes back as `Action::Open` and is opened, an address nobody pressed
    /// as `Action::OpenLink`, the question a web view's link gets, by the one path both take. The
    /// web view's own link still goes to the session as its message. A source scan: what it guards
    /// needs a window server and a program's view.
    #[test]
    fn what_a_page_asks_to_open_is_opened_or_asked_about_by_the_session() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // (Before the menu, which holds the call until the person has chosen: the drive's order,
        // `Drained::deliver`.)
        let open = body("    fn open(&mut self, open: PageOpen, by_person: bool) {");
        let asked = open.find("session.module_open(").expect("the page's ask");
        assert!(
            open[..asked].contains("&& pane.program_page_up()"),
            "{open}"
        );
        assert_eq!(
            pane.matches("module_open(").count(),
            1,
            "nothing else asks for what a page opens"
        );
        // One question for both kinds of view.
        let views = body("    pub(crate) fn drain_views(");
        assert!(
            views.contains("pencere_view::ask::link(self, &session, link, &url, outside, &origin)"),
            "{views}"
        );
        // Only what the person asked for is opened with no question.
        assert!(
            views.contains(
                "Action::Open { target, outside } => self.open_for_page(target, outside)"
            ),
            "{views}"
        );
        assert_eq!(pane.matches("open_for_page(").count(), 2);
        assert_eq!(pane.matches("ask::link(").count(), 1);
        let web = include_str!("pencere_view.rs");
        assert!(web.contains("self.ivars().session.view_message(&text.to_string())"));
    }

    /// How the terminal draws its cursor and its selection is **told** to a page and never applied
    /// to its editors (the user's rule, 2026-10-29: bateri says, the page decides): the settings'
    /// save-time path, the geometry (the cursor's bar is as thick as the font's rule at the
    /// display's scale) and the page's opening all go through one place that changes the slot the
    /// page's program reads, and the page is told from the main queue, never from inside the call
    /// that changed the slot (the geometry's refresh and the settings' apply may have the page
    /// borrowed). A source scan: what it guards needs a window server and a program's view.
    #[test]
    fn the_terminals_look_is_told_to_a_page_and_never_applied_to_its_editors() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let app = include_str!("app.rs");
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let geometry = body("    pub(crate) fn refresh_geometry(");
        assert!(
            geometry.contains("self.refresh_terminal_look();"),
            "{geometry}"
        );
        let opening = body("    fn page_opening(");
        assert!(
            opening.contains("self.refresh_terminal_look();"),
            "{opening}"
        );
        assert!(
            opening.contains("look: self.ivars().look.clone()"),
            "{opening}"
        );
        let refresh = body("    pub(crate) fn refresh_terminal_look(");
        assert!(refresh.contains("self.ivars().look.set(look)"), "{refresh}");
        assert!(
            refresh.contains("DispatchQueue::main().exec_async"),
            "{refresh}"
        );
        assert!(
            !refresh.contains("terminal_look_changed"),
            "told from the main queue, not from here: {refresh}"
        );
        let told = body("    fn page_look_changed(&self) {");
        assert!(
            told.contains("handle.page().terminal_look_changed();"),
            "{told}"
        );
        assert!(told.contains("self.drain_page();"), "{told}");
        assert_eq!(
            pane.matches("terminal_look_changed(").count(),
            1,
            "the page is told in one place"
        );
        // The save-time path hands the new settings to every pane when a key behind the look moved.
        let apply = &app[app.find("fn apply_settings(").expect("apply_settings")..];
        let apply = &apply[..apply.find("\n    }\n").expect("its end")];
        assert!(
            apply.contains("if changes.terminal || changes.caret || changes.motion {")
                && apply.contains("pane.set_terminal_look(&new);"),
            "{apply}"
        );
        // Nothing writes an editor's options from the host's side: the look is read by the page.
        for source in [
            pane,
            include_str!("native_page.rs"),
            include_str!("view.rs"),
        ] {
            assert!(
                !source.contains("EditorOptions"),
                "the host sets no editor's options"
            );
            assert!(
                !source.contains("TerminalLook::fill"),
                "the page's helper is the page's"
            );
        }
    }

    /// A page sets the pointer's shape only while the pointer is over the page itself. The window
    /// gets every move and the first responder's view hears them all, so a move over the handle
    /// of a divider (which reaches a few points into the panes either side of its gap) or over
    /// the tab column must not go to the page, and the page's answer to the one that took the
    /// pointer out of it must not set a shape: that overrode the divider's resize pointer. A
    /// source scan, because what it guards needs a window server and a split tab with a view in
    /// one pane.
    #[test]
    fn a_page_hears_and_answers_only_the_moves_over_the_page_itself() {
        let view = include_str!("view.rs");
        let view = &view[..view.find("#[cfg(test)]").unwrap_or(view.len())];
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |source: &'static str, signature: &str| {
            let at = source.find(signature).expect(signature);
            // A method of an `impl` ends at its closing brace one indent out; the view's
            // handlers are one level deeper, in the class definition.
            let end = if signature.starts_with("        ") {
                "\n        }\n"
            } else {
                "\n    }\n"
            };
            &source[at..at + source[at..].find(end).expect("its end")]
        };
        // Nothing hands the page a move without asking where the pointer is.
        assert_eq!(
            view.matches("Input::Move {").count(),
            1,
            "the page is moved in one place"
        );
        assert!(body(view, "    fn page_pointer(").contains("Input::Move {"));
        assert!(body(view, "    fn page_pointer(").contains("self.over_page("));
        for signature in ["        fn mouse_moved(", "        fn mouse_entered("] {
            let moved = body(view, signature);
            assert!(moved.contains("self.page_pointer("), "{signature}: {moved}");
            assert!(!moved.contains("page_input"), "{signature}: {moved}");
        }
        // The pointer is over the page when it is in the pane's visible area and the view the
        // window finds there is the pane's own (the divider's handle is not).
        let over = body(view, "    fn over_page(");
        assert!(over.contains("visibleRect()"), "{over}");
        assert!(over.contains(".hitTest("), "{over}");
        assert!(over.contains("isDescendantOf("), "{over}");
        // Leaving is told once.
        let left = body(view, "    fn page_pointer_left(");
        assert!(left.contains("page_over.replace(false)"), "{left}");
        assert!(left.contains("Input::Leave"), "{left}");
        // An answer sets the shape only while the pointer is over the page (the drive tells the
        // shape only for an answer to the pointer).
        let shape = body(pane, "    fn cursor(&mut self, cursor: PageCursor) {");
        let set = shape.find("set_page_shape(").expect("a shape is set");
        let guard = shape.find("page_pointer_is_over()").expect("the guard");
        assert!(guard < set, "{shape}");
        assert!(body(pane, "    fn take_page_down(").contains("forget_page_pointer()"));
        // AppKit asks again without a move (a write of the window's title), and `NSView`'s answer
        // is the arrow: the shape the page gave last is said again, and none once the pointer left.
        // A browser in the page has the same way.
        let browser = include_str!("native_browser.rs");
        assert_eq!(browser.matches("cursor_of(").count(), 2);
        assert_eq!(
            browser.matches("set_page_shape(input::cursor_of(").count(),
            2
        );
        let at = view
            .find("        fn cursor_update(")
            .expect("cursorUpdate:");
        let again = &view[at..at + view[at..].find("\n        }\n").expect("its end")];
        assert!(again.contains("page_pointer_is_over()"), "{again}");
        assert!(again.contains("page_shape"), "{again}");
        for gone in [left, body(view, "    pub(crate) fn forget_page_pointer(")] {
            assert!(gone.contains("page_shape.replace(None)"), "{gone}");
        }
    }

    /// A press on a page ends what an input method composes in the editor with the keyboard: the
    /// editor keeps it as typed and the system is told to forget it, in the order a text view keeps
    /// (it unmarks, then has its input context discard), and before the press moves the caret or
    /// the keyboard — whether the press is the pointer's or a screen reader's. A source scan,
    /// because what it guards needs a window server and an input method.
    #[test]
    fn a_press_ends_what_an_input_method_composes_before_it_moves_the_caret() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body = |signature: &str| {
            let at = pane.find(signature).expect(signature);
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        for signature in [
            "    pub(crate) fn page_input(",
            "    pub(crate) fn press_page_at(",
        ] {
            let press = body(signature);
            let ended = press.find("self.end_composition()").expect("ended");
            let told = press.find("handle.input(").expect("the press");
            assert!(ended < told, "{signature}: {press}");
        }
        let page_input = body("    pub(crate) fn page_input(");
        let ended = page_input.find("self.end_composition()").expect("ended");
        let left = page_input
            .find("self.page_field_focused(None)")
            .expect("left");
        assert!(ended < left, "{page_input}");
        let end = body("    fn end_composition(");
        let unmark = end.find("editors.unmark()").expect("unmarked");
        let discard = end.find("discardMarkedText()").expect("forgotten");
        assert!(unmark < discard, "{end}");
        assert_eq!(pane.matches("discardMarkedText()").count(), 1);
    }

    /// The page is told what the person does only through the page's handle, which catches it up
    /// with the modifiers the system holds before the pointer is told anything (a move, a press, a
    /// release, the wheel): a ⌘ pressed while another window had the keyboard is not heard
    /// (`flagsChanged` is the key window's alone), and the editor's links and the hand over them
    /// wait for it. The pane reads the system's modifiers at that moment (`NSEvent`'s class
    /// `modifierFlags`, not an event's, which a scroll phase or a drag may not have), and the
    /// keyboard's leaving goes through the handle too, which makes the drive forget them. A source
    /// scan: the handle's catch-up is tested in `native_view::pane_tests`, and what this guards is
    /// that every way into the page is the handle's.
    #[test]
    fn the_pointer_is_told_the_modifiers_the_system_holds_before_it_is_told_anything() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let view = include_str!("view.rs");
        let view = &view[..view.find("#[cfg(test)]").unwrap_or(view.len())];
        let body = |source: &'static str, signature: &str| {
            let at = source.find(signature).expect(signature);
            let end = if signature.starts_with("        ") {
                "\n        }\n"
            } else {
                "\n    }\n"
            };
            &source[at..at + source[at..].find(end).expect("its end")]
        };
        // Nothing of the person's goes to the drive's page but through the handle.
        for call in [
            ".page().input(",
            ".page().wheel(",
            ".page().magnify(",
            ".page().rotate(",
            ".page().smart_magnify(",
            ".page().swipe(",
            ".page().pressure(",
            ".page().key_up(",
            ".page().set_active(",
            ".page().key(",
        ] {
            assert!(
                !pane.contains(call),
                "{call} goes round the handle's record of the modifiers"
            );
            assert!(!view.contains(call), "{call}");
        }
        let held = "crate::native_page::held_mods()";
        let input = body(pane, "    pub(crate) fn page_input(");
        assert!(
            input.contains(&format!("handle.input(input, {held})")),
            "{input}"
        );
        // The wheel and the fingers say the modifiers their own event was made with, to the
        // handle, which catches the page up with them before it tells anything.
        let wheel = body(pane, "    pub(crate) fn page_wheel(");
        assert!(
            wheel.contains("self.page_touch(")
                && wheel.contains("page.wheel(at, dx, dy, phase, precise, mods)"),
            "{wheel}"
        );
        let touch = body(pane, "    pub(crate) fn page_touch(");
        assert!(
            touch.contains("tell(&handle);") && touch.contains("self.drain_page()"),
            "{touch}"
        );
        for selector in ["magnify", "rotate"] {
            let tell = format!("page.{selector}(");
            let at = view.find(&tell).unwrap_or_else(|| panic!("{tell}"));
            assert!(view[at..at + 80].contains("mods)"), "{tell}");
        }
        let live = body(include_str!("native_page.rs"), "pub(crate) fn held_mods(");
        assert!(live.contains("NSEvent::modifierFlags_class()"), "{live}");
        // The modifiers alone, the keyboard's way out and the pointer's go through the same.
        let active = body(pane, "    fn tell_page_active(");
        assert!(active.contains("handle.set_active(active)"), "{active}");
        // The one move, press, release and wheel of the view reach the page by `page_input` and
        // `page_wheel`, which drain what it said (the pointer's shape, the clock) right after.
        assert!(body(view, "        fn flags_changed(").contains("pane.page_input(Input::Mods("));
        assert!(body(view, "    fn page_pointer(").contains("pane.page_input(Input::Move {"));
        assert!(body(view, "    fn page_pointer_left(").contains("pane.page_input(Input::Leave)"));
        assert!(touch.contains("self.drain_page()"), "{touch}");
        assert!(input.contains("self.drain_page()"), "{input}");
    }

    /// The shape a modifier alone gives the pointer over a link (`Drained::cursor`, ⌘ held over a
    /// word) is set by the same host method as the shape of a reply to the pointer, and so is held to
    /// the same rule: only while the pointer is over the page itself. It comes with the drain of the
    /// `flagsChanged` that told the page the modifier, so the pointer need not move. A source scan,
    /// because what it guards needs a window server and an editor with links in a pane.
    #[test]
    fn the_shape_a_modifier_gives_the_pointer_is_set_where_a_replys_is_and_by_the_same_rule() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane
            .find("    fn cursor(&mut self, cursor: PageCursor) {")
            .expect("cursor");
        let shape = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(
            shape.find("page_pointer_is_over()") < shape.find("set_page_shape("),
            "{shape}"
        );
        // The drive hands the shape of a modifier to `Host::cursor` as it does a reply's: the pane
        // has no second method for it.
        assert_eq!(pane.matches("fn cursor(&mut self").count(), 1);
        let drain = pane.find("    pub(crate) fn drain_page(").expect("drain");
        let drain = &pane[drain..drain + pane[drain..].find("\n    }\n").expect("its end")];
        assert!(
            drain.contains("drained.deliver(&mut PageHost(self))"),
            "{drain}"
        );
    }

    /// A pane that shows a program's view has the keyboard in the view, and the window's ways of
    /// giving the keyboard to a pane (a pane switched to, a tab shown, the name field giving it up)
    /// go through [`TerminalPane::focus`], which knows it: given to the terminal under the view
    /// instead, the keyboard is in a view nobody can see and the program's view takes no key — a
    /// restored view found that after a restart. The one place that gives it to a terminal
    /// directly is a window's birth, when no pane has a view yet; and a pane that is the user's
    /// with its keyboard in the covered terminal moves it ([`TerminalPane::apply_focus`]). A source
    /// scan, because what it guards needs a window server and a pane with a view in a window.
    #[test]
    fn the_keyboard_is_given_to_a_pane_through_the_pane_and_not_to_the_terminal_under_a_view() {
        let live =
            |source: &'static str| &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        // The arguments of every `makeFirstResponder(` that name a terminal view.
        let to_a_terminal = |source: &str| {
            source
                .match_indices("makeFirstResponder(")
                .filter(|(at, _)| {
                    let call = &source[*at..(*at + 120).min(source.len())];
                    call[..call.find(");").unwrap_or(call.len())].contains(".view()")
                })
                .count()
        };
        assert_eq!(
            to_a_terminal(live(include_str!("window.rs"))),
            1,
            "only a window's birth gives the keyboard to a terminal itself"
        );
        assert_eq!(to_a_terminal(live(include_str!("tab.rs"))), 0);
        let pane = live(include_str!("pane.rs"));
        let at = pane
            .find("pub(crate) fn apply_focus(")
            .expect("apply_focus");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("self.keep_keyboard_in_view();"), "{body}");
        let at = pane.find("fn keep_keyboard_in_view(").expect("the rule");
        let body = &pane[at..at + pane[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("self.shows_view()") && body.contains("self.focus()"));
    }

    #[test]
    fn a_pane_that_waits_for_its_connection_takes_every_key_but_enter() {
        use super::{Wait, on_wait};
        use bt_shell_common::kablo::service::PaneLink;
        for link in [PaneLink::Connecting, PaneLink::Live] {
            // The first connection and a live one are the terminal's own.
            assert_eq!(on_wait(link, false), Wait::Pass, "{link:?}");
            assert_eq!(on_wait(link, true), Wait::Pass, "{link:?}");
        }
        assert_eq!(on_wait(PaneLink::Reconnecting, true), Wait::TryNow);
        assert_eq!(on_wait(PaneLink::NeedsLogin, true), Wait::LogIn);
        // A terminal another computer took is taken back by ⏎ — not dialed for, which would
        // try a connection that is there.
        assert_eq!(on_wait(PaneLink::Taken, true), Wait::BringBack);
        for link in [
            PaneLink::Reconnecting,
            PaneLink::NeedsLogin,
            PaneLink::Taken,
        ] {
            assert_eq!(on_wait(link, false), Wait::Beep, "{link:?}");
        }
    }

    #[test]
    fn closing_a_pane_on_a_server_asks_about_the_program_there() {
        use crate::jobs::Foreground;
        use bt_shell_common::kablo::service::{PaneLink, Shown};
        let shown = |program: Option<&str>| Shown {
            account: "u@rasp:22".into(),
            host: "rasp".into(),
            argv: vec!["ssh".into(), "rasp".into()],
            terminal: bt_shell_common::kablo::SessionId::new("b-1").expect("an id"),
            program: program.map(str::to_owned),
            program_fresh: true,
            link: PaneLink::Live,
            taken_by: None,
        };
        assert_eq!(
            super::kept_foreground(&shown(Some("npm"))),
            Foreground::Running(vec!["npm on rasp".to_owned()])
        );
        // What another computer took is not running here: closing the dimmed pane asks nothing.
        let taken = Shown {
            link: PaneLink::Taken,
            taken_by: Some("iMac".into()),
            ..shown(Some("npm"))
        };
        assert_eq!(super::kept_foreground(&taken), Foreground::Idle);
        // The shell waiting for a command is not a job, nor is a server that
        // has said nothing yet; a login shell is named with a dash.
        for program in [Some("zsh"), Some("-bash"), Some("fish"), Some(""), None] {
            assert_eq!(
                super::kept_foreground(&shown(program)),
                Foreground::Idle,
                "{program:?}"
            );
        }
    }

    #[test]
    fn pane_uuids_are_canonical_and_distinct() {
        let (a, b) = (super::new_pane_uuid(), super::new_pane_uuid());
        assert_ne!(a, b, "two NSUUID identities must differ");
        assert_eq!(bt_core::PaneUuid::from_url(&a.url()), Some(a));
    }

    /// Fake owner: records the events with their ids — no window, no
    /// pasteboard.
    #[derive(Default)]
    struct FakeHost(std::cell::RefCell<Vec<(u64, String)>>);

    impl super::PaneHost for FakeHost {
        fn title_changed(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "title".into()));
        }
        fn focused(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "focused".into()));
        }
        fn shell_exited(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "exit".into()));
        }
        fn uploads_changed(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "uploads".into()));
        }
        fn activity_changed(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "activity".into()));
        }
        fn notify(&self, pane: u64, title: &str, _body: &str) {
            self.0.borrow_mut().push((pane, format!("notify {title}")));
        }
        fn post_notices(&self, pane: u64, _source: crate::notices::Source, _messages: Vec<String>) {
            self.0.borrow_mut().push((pane, "notices".into()));
        }
        fn copy_to_clipboard(&self, pane: u64, text: String) {
            self.0.borrow_mut().push((pane, format!("copy {text}")));
        }
        fn questions_changed(&self, pane: u64) {
            self.0.borrow_mut().push((pane, "questions".into()));
        }
        fn program_notification(&self, pane: u64, _title: Option<&str>, _body: &str) {
            self.0.borrow_mut().push((pane, "note".into()));
        }
        fn cover(
            &self,
            _pane: &super::TerminalPane,
        ) -> Option<std::rc::Rc<dyn crate::sheets::Cover>> {
            None
        }
    }

    #[test]
    fn an_owner_with_no_shortcuts_of_its_own_keeps_none_from_a_view() {
        use bt_core::{Chord, Key, Mods};
        // Its menu still gets what the view leaves unhandled; the view just is not stopped
        // from seeing ⌘T first.
        let host = FakeHost::default();
        let chord = Chord::plain(Mods::CMD, Key::Char('t'));
        assert!(!super::PaneHost::keeps_key(&host, &chord));
    }

    #[test]
    fn title_and_copy_events_reach_the_host_with_the_pane_id() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let host = FakeHost::default();
        // Title: the flag drops, the event goes to the owner with the pane's id.
        // The pane's edge runs after the flag dropped.
        let pending = AtomicBool::new(true);
        let edge_saw = std::cell::Cell::new(true);
        super::announce_title(
            &pending,
            || edge_saw.set(pending.load(Ordering::Acquire)),
            &host,
            7,
        );
        assert!(!pending.load(Ordering::Acquire));
        assert!(!edge_saw.get(), "the edge ran before the flag dropped");
        // Copy: the text in the slot goes to the owner, not to the general
        // pasteboard; an empty slot produces no event.
        let copy = crate::clipboard::PendingCopy::default();
        assert!(copy.put("osc52".into()));
        super::announce_copy(&copy, &host, 7);
        super::announce_copy(&copy, &host, 7);
        assert_eq!(
            *host.0.borrow(),
            vec![(7, "title".to_owned()), (7, "copy osc52".to_owned())]
        );
    }

    #[test]
    fn remote_probe_repeats_only_while_undecided() {
        use super::RemoteProbe;
        let probe = RemoteProbe::default();
        // When unarmed, output throws no probe.
        assert!(!probe.output());
        // The `C` edge sets the arm and throws a single job; output arriving
        // while a job waits does not throw a second.
        assert!(probe.command_started());
        assert!(!probe.output());
        // The job starts, the probe is undecided: the arm is set back, the
        // next output throws again.
        assert!(probe.begin());
        probe.rearm();
        assert!(probe.output());
        // The job starts, the answer is definitive: the arm stays down, output throws nothing.
        assert!(probe.begin());
        assert!(!probe.output());
        // A new `C` arriving while the definitive answer is being probed is not overwritten.
        assert!(probe.command_started());
        assert!(probe.begin());
        assert!(probe.command_started());
        assert!(probe.begin(), "the new command must be probed");
        // When the arm is down a job that fell into the queue does not probe.
        assert!(!probe.begin());
        // A job that could not be scheduled gives its slot back and keeps the
        // arm: the next edge schedules again.
        assert!(probe.command_started());
        probe.release();
        assert!(probe.output(), "the slot was given back");
    }

    /// The process table's answer settles the identity probe, an unknown one does not — unless the
    /// command's own line already named the program, which the table would only second.
    #[test]
    fn the_identity_probe_rests_on_a_name_and_looks_again_without_one() {
        use super::{Kind, Seen, after_table};
        use bt_shell_common::program::identity::Agent;
        let claude = Kind::Agent(Agent::ClaudeCode);
        assert_eq!(after_table(Seen::Kind(claude), None), (Some(claude), false));
        assert_eq!(
            after_table(Seen::Kind(Kind::Task), Some(Kind::Shell)),
            (Some(Kind::Task), false),
            "the table says what the program is, whatever the line guessed"
        );
        assert_eq!(after_table(Seen::Waiting, None), (None, true));
        assert_eq!(after_table(Seen::Nothing, None), (None, true));
        assert_eq!(
            after_table(Seen::Nothing, Some(Kind::Editor)),
            (None, false),
            "a line that named the program is enough"
        );
        assert_eq!(
            after_table(Seen::Waiting, Some(Kind::Editor)),
            (None, false)
        );
        assert_eq!(
            after_table(Seen::Kind(Kind::Shell), Some(Kind::Agent(Agent::Pi))),
            (None, true),
            "a launcher script before it execs is no answer, and does not hide the line"
        );
    }

    /// What a pane ran is handed over for the command that ended only if it was seen during that
    /// one; a command that came and went since leaves the shell.
    #[test]
    fn an_ended_command_keeps_the_program_seen_while_it_ran() {
        use super::{Kind, kind_of_end};
        assert_eq!(kind_of_end(Some((7, Kind::Task)), Some(7)), Kind::Task);
        assert_eq!(
            kind_of_end(Some((6, Kind::Task)), Some(7)),
            Kind::Shell,
            "a command came and went since: the pane is at its prompt"
        );
        assert_eq!(kind_of_end(None, Some(7)), Kind::Shell);
        assert_eq!(kind_of_end(Some((7, Kind::Task)), None), Kind::Shell);
    }

    /// A program that says it is done and the command's own end are two ends of one command: the
    /// program it was seen running stays its, however many ends were noticed together.
    #[test]
    fn two_ends_of_one_command_keep_its_program() {
        use super::{Kind, kind_of_end};
        let ran = Some(("claude -p", Kind::Task));
        for _ends_noticed in [1, 2, 3] {
            assert_eq!(kind_of_end(ran, Some("claude -p")), Kind::Task);
        }
    }

    /// A command nobody names is looked at a bounded number of times, a decided one not at all.
    #[test]
    fn the_identity_probe_gives_up_on_a_program_nobody_names() {
        use super::{IDENTITY_LOOKS, keep_looking};
        assert!(keep_looking(true, 1));
        assert!(keep_looking(true, IDENTITY_LOOKS - 1));
        assert!(!keep_looking(true, IDENTITY_LOOKS));
        assert!(!keep_looking(false, 1), "named: nothing left to look for");
    }

    #[test]
    fn jump_to_latest_counts_its_lines_in_the_singular_and_the_plural() {
        assert_eq!(super::jump_count(1), "1 new line");
        assert_eq!(super::jump_count(2), "2 new lines");
        assert_eq!(super::jump_count(12_345), "12345 new lines");
    }

    #[test]
    fn jump_to_latest_stands_above_the_dock_clear_of_the_track() {
        use objc2_foundation::{NSPoint, NSSize};
        let (pane, size) = (NSSize::new(600.0, 400.0), NSSize::new(180.0, 24.0));
        // The self-hiding forms leave no track; the dock's reserve below.
        assert_eq!(
            super::jump_origin(pane, size, 0.0, 50.0),
            NSPoint::new(600.0 - 20.0 - 180.0, 50.0 + 12.0)
        );
        // "always": further in by the track's width; no dock: above the bottom.
        assert_eq!(
            super::jump_origin(pane, size, 16.0, 0.0),
            NSPoint::new(600.0 - 20.0 - 16.0 - 180.0, 12.0)
        );
        // A pane narrower than the button keeps it inside its left edge.
        let narrow = NSSize::new(150.0, 400.0);
        assert_eq!(
            super::jump_origin(narrow, size, 0.0, 0.0).x,
            super::TIP_MARGIN
        );
    }

    #[test]
    fn a_block_tip_says_only_what_the_ledger_knows() {
        use bt_core::BlockInfo;
        let clock = |started: u32| format!("@{started}");
        let info = BlockInfo {
            command: "make".into(),
            color: [0, 0, 0],
            running: false,
            exit: Some(2),
            duration: Some("3.4s".into()),
            started: Some(7),
            depth: 0,
        };
        assert_eq!(super::block_meta(&info, clock), "exit 2 · 3.4s · @7");
        // Over an update from an older build: no time of day.
        let older = BlockInfo {
            started: None,
            ..info.clone()
        };
        assert_eq!(super::block_meta(&older, clock), "exit 2 · 3.4s");
        let quick = BlockInfo {
            duration: None,
            ..info.clone()
        };
        assert_eq!(super::block_meta(&quick, clock), "exit 2 · @7");
        let running = BlockInfo {
            running: true,
            exit: None,
            duration: None,
            ..info.clone()
        };
        assert_eq!(super::block_meta(&running, clock), "running · since @7");
        let unstamped = BlockInfo {
            started: None,
            ..running
        };
        assert_eq!(super::block_meta(&unstamped, clock), "running");
        // A restored block: its text alone.
        let restored = BlockInfo {
            exit: None,
            duration: None,
            started: None,
            ..info
        };
        assert_eq!(super::block_meta(&restored, clock), "");
    }
    /// A page names its text size by points over the terminal's: the page is drawn that much
    /// larger, held to the range a page can be laid out in, and a size of nothing is the least,
    /// not the kit's fallback of 1 for what is no size.
    #[test]
    fn a_page_says_its_text_size_in_points_over_the_terminals() {
        let kit = f64::from(bt_shell_common::native_view::ZOOM_TEXT);
        // The terminal's size and no more: the page as large as the terminal's text.
        assert!((super::page_text_zoom(kit, 0) - 1.0).abs() < 1e-6);
        // Two points more, and two fewer.
        assert!((super::page_text_zoom(kit, 2) - (kit as f32 + 2.0) / kit as f32).abs() < 1e-6);
        assert!(super::page_text_zoom(kit, 2) > super::page_text_zoom(kit, 0));
        assert!(super::page_text_zoom(kit, -2) < super::page_text_zoom(kit, 0));
        // The range a page is drawn in, both ends: a page that says a great deal more or less is
        // held to it, and a size below nothing is the least.
        assert_eq!(super::page_text_zoom(kit, 1_000), 4.0);
        assert_eq!(super::page_text_zoom(kit, -1_000), 0.5);
        assert_eq!(super::page_text_zoom(kit, i32::MIN), 0.5);
        assert_eq!(super::page_text_zoom(kit, i32::MAX), 4.0);
        // The terminal's text bigger, the page with it.
        assert!(super::page_text_zoom(kit + 4.0, 0) > super::page_text_zoom(kit, 0));
    }

    /// What a page says of its text size is the page's, and the terminal's own text does not
    /// follow it: it is applied where the page's zoom is (`apply_page_zoom`), and the terminal's
    /// Bigger and Smaller (`apply_font`) keep it; the page that goes, or the next one, starts at
    /// the terminal's size. A source scan, because a pane needs a window server.
    #[test]
    fn a_pages_text_size_is_its_own_and_goes_with_the_page() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The terminal's text is not touched by it.
        let said = body_of("    fn set_page_text_size(");
        assert!(said.contains("self.apply_page_zoom();"));
        assert!(
            !said.contains("set_font") && !said.contains("zoom.set"),
            "{said}"
        );
        // Its zoom is one place, the terminal's size with the page's own.
        assert!(
            body_of("    fn page_zoom(")
                .contains("page_text_zoom(font.size, self.ivars().page_text_size.get())")
        );
        assert!(body_of("    fn apply_font(").contains("self.apply_page_zoom();"));
        // The host says it, while the page is up.
        let host = body_of("    fn text_size(&mut self, points: i32)");
        assert!(
            host.contains("if self.up()") && host.contains("self.0.set_page_text_size(points);")
        );
        // Forgotten where the page goes, and not carried to the next.
        assert!(body_of("    fn take_page_down(").contains("self.ivars().page_text_size.set(0);"));
        assert!(body_of("    fn page_fields(").contains("self.ivars().page_text_size.set(0);"));
    }
    /// What a page carries out of the view is dragged by the system from the pane: the page is told
    /// the host carries (or it keeps the pointer), the host's `carry` begins the drag in the event
    /// that moved the pointer and the drag's end is told back to the page; where none can be begun
    /// the page is told it is not done. A source scan, because a drag needs a window server and
    /// the mouse.
    #[test]
    fn what_a_page_carries_is_dragged_from_the_pane_and_its_end_is_told_back() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let carry = include_str!("carry.rs");
        let carry = &carry[..carry.find("#[cfg(test)]").unwrap_or(carry.len())];
        let body = |source: &'static str, name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        assert!(body(pane, "    fn page_fields(").contains("page.set_carry(true);"));
        let host = body(pane, "    fn carry(&mut self, carry: CarryOut)");
        assert!(host.contains("if self.up()") && host.contains("self.0.begin_carry(&carry);"));
        let begin = body(pane, "    fn begin_carry(");
        assert!(
            begin.contains("crate::carry::begin(self, out, look)"),
            "{begin}"
        );
        assert!(
            begin.contains("self.view().forget_page_pointer();"),
            "{begin}"
        );
        assert!(
            begin.contains("self.carry_ended(false);"),
            "not begun is not done: {begin}"
        );
        // The drag's end is the page's: told done where an operation was done, then drained.
        assert!(body(pane, "    pub(crate) fn carry_ended(").contains("carried(done)"));
        let ended = &carry[carry.find("fn session_ended(").expect("the end")..];
        assert!(
            ended.contains("operation != NSDragOperation::None"),
            "{ended}"
        );
        assert!(ended.contains("pane.carry_ended(done)"), "{ended}");
        // With no drop nobody will ask for a file: the pane lets go of what it kept for them.
        assert!(
            ended.contains("pane.finder_drag_ended(session, operation)")
                && ended.contains("pane.forget_drag(drag)"),
            "{ended}"
        );
        // Begun with the event being handled and only if it is the person's left drag. What is on
        // the pasteboard is `offer`'s (promises for files, plain words and an address for none:
        // never a file URL, the host never reads a path), kept with the drag's view as it was when
        // the drag began.
        let started = &carry[carry.find("pub(crate) fn begin(").expect("begin")..];
        assert!(
            started.contains("NSEventType::LeftMouseDragged"),
            "{started}"
        );
        assert!(started.contains("currentEvent()"), "{started}");
        assert!(
            started.contains("pane.keep_drag(out.id, out.drag, &carry)"),
            "{started}"
        );
        assert!(started.contains("offer(&carry, &names)"), "{started}");
        assert!(started.contains("offer.goes_out()"), "{started}");
        assert!(!carry.contains("NSPasteboardTypeFileURL") && !carry.contains("NSURL"));
        // Only a terminal takes one.
        assert!(
            body(pane, "    pub(crate) fn takes_carry(")
                .contains("!self.page_is_up() && !self.shows_web_view()")
        );
    }

    /// A tool's pane is born in this process: its process is the pane's own and ends with it, so
    /// the terminal of kablo's, which would keep it past bateri, is never asked for, and what a
    /// close asks about running jobs is nothing. A source scan, because a pane needs a window
    /// server.
    #[test]
    fn a_tool_is_born_here_and_asks_kablo_for_no_terminal() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        // The terminal of kablo's is asked for only after the tool's own is ruled out.
        let local = body_of("    fn local_terminal(");
        let place = |word: &str| local.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("self.ivars().tool.is_some()") < place("self.host().open_local_terminal("),
            "{local}"
        );
        // The page comes up once the session does, in the pane's first moment.
        let start = body_of("    pub fn start(");
        let place = |word: &str| start.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("self.start_session(mtm, grid, birth)?;")
                < place("self.start_inspector(target);"),
            "{start}"
        );
        // Closing a tool asks nothing, whatever its process is.
        let foreground = body_of("    pub fn foreground(");
        let place = |word: &str| foreground.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("self.ivars().tool.is_some()") < place("self.host().kept_terminal("),
            "{foreground}"
        );
        // And its process is no saved terminal: nothing of a tool is written for the next launch.
        assert!(
            !body_of(" fn saved(").contains("tool"),
            "a tool is left out of the layout by the tab, not by the pane"
        );
    }

    /// What the inspector's page says is answered in this process and never reaches a program's
    /// session; the page's wish to close, and the header's button, close the pane; the pane's page
    /// coming and going, and the pane itself closing, reach the inspectors that look at it.
    #[test]
    fn the_inspectors_page_is_answered_here_and_its_closing_is_the_panes() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let host = &pane[pane
            .find("impl PageDriveHost for PageHost")
            .expect("the page's host")..];
        let send =
            &host[host.find("fn send(").expect("send")..host.find("fn close(").expect("close")];
        let program = send
            .find("session.module_message(&message);")
            .expect("the program's");
        let inspector = send
            .find("pane.inspector_heard(&message);")
            .expect("the inspector's");
        assert!(program < inspector, "{send}");
        assert!(
            !send[inspector..].contains("module_message"),
            "an inspector's words are not a program's"
        );
        let close =
            &host[host.find("fn close(").expect("close")..host.find("fn redraw(").expect("redraw")];
        assert!(
            close.contains("self.0.inspector_up()") && close.contains("self.0.end_tool();"),
            "{close}"
        );
        // The inspector's own page failing ends its pane: there is nothing else to show in it.
        let ended = &host[host.find("fn ended(").expect("ended")..];
        let ended = &ended[..ended.find("\n    }\n").expect("its end")];
        assert!(
            ended.find("pane.inspector_up()").expect(ended)
                < ended.find("pane.take_page_down();").expect(ended),
            "{ended}"
        );
        assert!(ended.contains("pane.end_tool();"), "{ended}");
        // The header's button and the pane's own end: through the owner, from the main queue.
        let end = body_of("    pub(crate) fn end_tool(");
        assert!(end.contains("DispatchQueue::main().exec_async"), "{end}");
        assert!(end.contains("pane.host().shell_exited(id);"), "{end}");
        let button = body_of("        fn close_ui_page_sent(");
        assert!(button.contains("self.end_tool();") && button.contains("self.take_page_down();"));
        // The page up and down are told to the inspectors; the pane closing is too.
        for name in [
            "    pub(crate) fn toggle_container_demo(",
            "    fn start_native_view(",
            "    fn take_page_down(",
        ] {
            assert!(body_of(name).contains("self.page_changed();"), "{name}");
        }
        let quiesce = body_of("    fn quiesce(");
        assert!(
            quiesce.contains("crate::inspector::unwatch(self.id());"),
            "{quiesce}"
        );
        assert!(
            quiesce.contains("crate::inspector::target_closing(self.mtm(), self.id());"),
            "{quiesce}"
        );
    }

    /// An inspector is told of the frames of the pane it looks at while it looks, from a slot the
    /// frame's path only looks into; the box over the pane and the page measured go with the
    /// inspector. A source scan, because a pane needs a window server.
    #[test]
    fn a_target_tells_its_frames_only_while_an_inspector_looks_at_it() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let body_of = |name: &str| {
            let at = pane.find(name).unwrap_or_else(|| panic!("{name}"));
            &pane[at..at + pane[at..].find("\n    }\n").expect("its end")]
        };
        let watch = body_of("    pub(crate) fn sync_frame_watch(");
        let place = |word: &str| watch.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("inspectors_of(self.id()).is_empty()") < place("handle.watch_frames(None);"),
            "{watch}"
        );
        assert!(
            watch.contains("crate::inspector::target_drew(id)"),
            "{watch}"
        );
        // The inspector's closing lets the page go and the target's slot empty, in that order.
        let quiesce = body_of("    fn quiesce(");
        let place = |word: &str| quiesce.find(word).unwrap_or_else(|| panic!("{word}"));
        assert!(
            place("inspecting.responder.end();") < place("crate::inspector::unwatch(self.id());"),
            "{quiesce}"
        );
        assert!(
            place("crate::inspector::unwatch(self.id());") < place("looked_at.sync_frame_watch();"),
            "{quiesce}"
        );
        // What the frame's path does is write the pane down; the telling is from the main queue.
        let inspector = include_str!("inspector.rs");
        let drew = &inspector[inspector
            .find("pub(crate) fn target_drew(")
            .expect("target_drew")..];
        let drew = &drew[..drew.find("\n}\n").expect("its end")];
        assert!(drew.contains("DispatchQueue::main().exec_async"), "{drew}");
        assert!(
            drew.find("drew.push(target)").expect(drew) < drew.find("exec_async").expect(drew),
            "{drew}"
        );
    }

    /// View ▸ Inspect Page is one command for the menu and the key: the browser's tools are opened
    /// by the rule the key has always had (`open_tools`, which the page's own key path calls too),
    /// and the decision of which way it goes is the one function that is tested. A source scan,
    /// because a pane needs a window server.
    #[test]
    fn inspect_page_asks_the_one_rule_of_the_tools_key_and_the_one_decision() {
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let at = pane.find("fn inspect_page_sent(").expect("the action");
        let action = &pane[at..at + pane[at..].find("\n        }\n").expect("its end")];
        assert!(
            action.contains("inspect(self.inspect_asked(by_key))"),
            "{action}"
        );
        assert!(action.contains("browsers.open_tools(self);"), "{action}");
        assert!(action.contains("is_tools_key(&event)"), "{action}");
        assert!(
            !action.contains("tools_for"),
            "the rule is not copied: {action}"
        );
        // The grey of the item is the same decision, asked as the menu asks it.
        let validate = &pane[pane.find("fn validate_menu_item(").expect("validate")..];
        assert!(
            validate.contains("inspect(self.inspect_asked(false))"),
            "the item is grey where the command has nothing to do"
        );
        let browser = include_str!("native_browser.rs");
        let key = &browser[browser.find("pub(crate) fn key_down(").expect("key_down")..];
        let key = &key[..key
            .find("let Some(room) = self.focused.get()")
            .expect("its next step")];
        assert!(key.contains("self.open_tools(pane)"), "{key}");
        assert!(!key.contains("Command::DevTools"), "{key}");
    }
}
