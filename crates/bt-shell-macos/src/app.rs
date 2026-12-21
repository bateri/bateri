//! The application delegate: everything **app-wide** — reads and watches the
//! settings, resolves the theme and appearance, owns the subtitle slots, opens
//! and lists windows, distributes the on-save paths to every window and runs
//! the shutdown sequence. Everything per-window (surface, renderer, session,
//! display link, dock share, temporary point size) lives in `window`. There is
//! **no** drawing call here; this file's job is wiring.

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use bt_core::{
    HostMark, InitialInput, MarkSubject, PaneUuid, ReduceMotion, RemoteKind, RestoreWindows,
    SHUTDOWN_GRACE, SYSTEM_THEME, Scrollbar, Settings, SettingsEdit, ShellIntegration, TabDetails,
    TabPosition, Teardown, Theme,
};
use bt_gpu::{DisplayLink, MIN_SAMPLES, Renderer, ScrollbarMode, Stats};
use bt_shell_common::kablo::quit;
use bt_shell_common::shortcuts::{self, Resolved, Tapped};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAlertFirstButtonReturn, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationDelegate, NSApplicationTerminateReply, NSControlStateValueOff,
    NSControlStateValueOn, NSDragOperation, NSEvent, NSEventModifierFlags, NSMenu, NSMenuDelegate,
    NSMenuItem, NSPreferredScrollerStyleDidChangeNotification, NSScreen, NSText, NSWindow,
    NSWindowNumberListOptions, NSWindowStyleMask, NSWindowUserTabbingPreference, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillPowerOffNotification,
};
use objc2_foundation::{
    NSArray, NSBundle, NSCurrentLocaleDidChangeNotification, NSDictionary,
    NSKeyValueObservingOptions, NSNotification, NSNotificationCenter, NSNumber, NSObject,
    NSObjectNSDelayedPerforming, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSPoint,
    NSRect, NSRunLoopCommonModes, NSSize, NSString, NSSystemTimeZoneDidChangeNotification, NSURL,
    NSUserDefaults, ns_string,
};

use crate::arrange::Hold;
use crate::embed;
use crate::ids;
use crate::launch::{
    self, Held, Identity, Integration, Launch, Note, ProcessEnv, Resume, fallen_back,
};
use crate::leaving::{self, QuitKind};
use crate::menu::ShellMenuDelegate;
use crate::moves::{self, Joins, Move, Plan, Refusal, Slot, Step};
use crate::notices::{Notices, Source};
use crate::pane::TerminalPane;
use crate::pane_drag::Session;
use crate::restore::{self, Frame, Saved, SavedKept, SavedPane, SavedWindow};
use crate::settings_window::SettingsWindow;
use crate::split::{Axis, Direction, Tree};
use crate::ssh_route::{self, Masters};
use crate::tab::{Histories, TabHost, TerminalTab};
use crate::tab_drag::{Carried, Landed, TabDragSource};
use crate::tab_merge::{End, Merge};
use crate::tabs::{self, Landing};
use crate::undo::Record;
use crate::watch::{Notify, Watch};
use crate::window::{self, CloseScope, Placement, Seat, TerminalWindow};
use crate::zoom::Zoom;
use crate::{Options, Run, Workload};
mod hotkey;
mod web_links;
use crate::{child, focus, jobs, retired_holders, settings};
use bt_shell_common::child::PaneRuns;
use web_links::EngineJob;
pub(crate) use web_links::links_install_ended;
pub(crate) use web_links::note_layout_problems;

/// Guard for zero idle frames: in the [`Workload::Smoke`] workload the window
/// sits idle for ~`run_seconds` seconds after the first draw.
///
/// **The operand of the limit is not `frames` but [`Counters::content`]**
/// (the `content=` token): not the frame the GPU finished but the content
/// frame **decided to be drawn**. The reason is an aged debt in this limit's
/// own doc: "an animation with a forgotten stop condition passes today's gate
/// green". The remedy was not to move the limit but to keep motion frames out
/// of the gate: a cursor slide legitimately raises `frames` to ~24 and never
/// raises `content`.
///
/// **The relation between the two counters broke with motion** (a code
/// review finding): when the operand changed it was written that
/// "every frame that ends without error was a content frame", and that
/// sentence was true before motion landed, **not** after — a motion frame also
/// commits a command buffer, so it raises `frames` without raising `content`.
/// The direction has even reversed today: the measured healthy smoke run has
/// `frames` 27–30 while `content` is 2–3 (the 2026-09-16 row below). So the limit
/// sits on a **looser** counter, not a tighter one — and that is why a
/// number that was **re-measured**, not carried over, was needed.
///
/// **The number was measured twice; the second time in a visible window, and
/// it did not change it.** Here only the poles that gave rise to the limit
/// and the derivation are kept.
///
/// - **2026-09-12 (debug, unbundled process):** `2` → `8`. The
///   basis of the old `2` ("the system suspends the display link, ceiling ~3
///   frames") was refuted by measurement: [`Workload::Load`] produced
///   `frames=594` in five seconds in the same window state, so what was
///   measured was not a ceiling but a run corrupted by shutdown locking.
///   Moreover `2` **fell red on a correct build** (a healthy five-second run
///   was `frames=4`). Poles: healthy at most `4`, broken at least `49`.
/// - **2026-09-15 (debug + release bundle; in the two probed
///   runs the window was on screen and in front):** the highest of fifty
///   healthy runs is `2`, the lowest of six broken runs is `353`. The visible
///   window did **not** raise the legitimate frame count; it did take the broken run to the full refresh rate.
///
/// `8` lies between the poles of the two measurements: twice the highest
/// healthy observation (`4`), a sixth of the lowest broken observation
/// (`49`). The second measurement only widened the gap; there is no observation that would move
/// the limit — lowering it would mean declaring the first healthy `4` invalid without re-measuring it.
///
/// - **2026-09-16 (debug + release bundle):** the **first**
///   measurement after the operand moved from `frames` to `content`, so the
///   numbers in the two rows above now belong to another counter. In thirty
///   healthy runs `content` is at most `3`, in the broken arm (an
///   unconditional `wake()`) at least `357`. The rule holds at both ends and
///   there is **no observation that moves the limit**: `8` is larger than
///   twice `3` (`6`) and far below `357`.
///
/// **The profile tied to the gate is debug**, because the only unattended
/// context is `make smoke` and it builds debug. The release bundle is subject
/// to the same limit (the gate is profile-independent) and its distribution
/// was measured separately; the same number carries both.
///
/// The limit is safe in both regimes of this machine, but the margin depends
/// on the regime. In the throttled regime (2026-09-12: the measurement load gave
/// `frames=21` in 5 s, i.e. ~4 Hz) a broken three-second smoke makes ~12
/// frames, **1.5 times** `8` — this is the reason not to raise the limit from
/// here. No throttling was seen in the 2026-09-15 visible window. The likeliest
/// variable for the same binary giving two regimes under the measurement load
/// (`frames=21` in one run, `frames=597` in another) is window visibility, but
/// this is **unverified**: the 2026-09-15 runs saw the window on screen under the smoke load
/// and did not run the measurement load.
///
/// **As the limit grew, the gate's detection floor rose too** and its cost
/// will be paid later, not today. The gate fires at `n > limit`, so catching
/// needs `limit + 1` frames: in a three-second run the old `2` would catch a
/// **1 Hz** leak, today's `8` catches only **3 Hz**. (Both derive from `make
/// smoke`'s 3 seconds; if the duration changes, so does the threshold.) A
/// 2 Hz blink with a forgotten stop condition makes ~6 frames in three
/// seconds — below the limit, so this number alone **cannot see** it.
///
/// **So the limit is not the whole gate, only one tier.** The gate is built
/// in two tiers and both are independent of this one: (a) if an **unsettled**
/// animation remains at the deadline the run is red — independent of speed,
/// needs no measurement, but only sees animations that go through the motion
/// infrastructure; (b) the quiet between the last frame and the deadline
/// ([`QUIET_FLOOR`]) — sees leaks that bypass the infrastructure too and was
/// **measured**: it is now the gate's most sensitive tier, because
/// it catches every leak with a period shorter than 868 ms, while this number catches only those above 3 Hz.
///
/// **The mechanism of the variation in healthy runs was not measured.** The
/// frame request (`requests=`) stayed **constant** in all three measurements
/// (2–3 on 2026-09-15, 4 on 2026-09-16), so the extra frames do not come from extra
/// **requests** — had it been the geometry/occlusion hooks, `requests` would
/// have risen too. The variation split by profile in all three measurements
/// but its direction **turned** on 2026-09-16: on 2026-09-15 `frames` was mostly `1` in
/// debug and `2` in the release bundle; on 2026-09-16 `content` is mostly `3` in
/// debug and `2` in the release bundle. The request again did not split. What
/// remains is whether requests merge or not (if the startup frame was drawn
/// before the shell's first bytes a second frame is needed; the profile
/// difference could test this with `startup=`, it was not tested) but this is
/// a **hypothesis**, not a measurement.
///
/// **The gate is evaluated only on the `BT_RUN_SECONDS` path**
/// ([`AppDelegate::report_and_exit`]). The only unattended context is `make
/// smoke`; a run opened from the bundle with the same environment is subject
/// to the same limit (the 2026-09-15 broken bundle runs fired it). An interactive run never evaluates this limit.
///
/// **When to re-measure:** when a set arrives that changes the frame path or
/// the window's visibility (motion, tabs). Tabs arrived (2026-10-08): the
/// smoke run now measures the second of two tabs, born the way ⌘T opens one,
/// with the deadline at its birth — re-observed over three runs, its
/// `content`, `motion` and `quiet` stayed inside the bands above; not
/// re-measured.
///
/// **Known false positive (stays):** `DisplayLink::resize` requests a frame
/// unconditionally, so dragging the window during the run produces legitimate
/// frames and can exceed eight. `make smoke` runs unattended, the cost was
/// accepted; the lasting fix is to keep frames coming from the geometry path out of the counter.
///
/// The limit stands on the **drawn** frame because of its name: "zero frames
/// when idle" is a claim about drawing. `requests=` counts earlier but is not
/// a gate — its threshold was not measured.
///
/// **The measured `requests ≈ frames + 2` relation became invalid with motion**
/// and what the sentence corrects is not a number but a mechanism: motion
/// frames never touch the `Waker` (the `bt_gpu::link` module header), so they
/// inflate `frames` without inflating `requests`. The new form of the
/// relation was **measured** (2026-09-16, thirty healthy runs): `requests` is
/// `4` in all thirty runs, `content` `2`–`3`, i.e. `requests ≈ content +
/// 1..2` — while `frames` is 27–30, completely detached from it.
/// (In a later run `requests=3` was seen and its cause was not measured.)
/// Under the measurement load `requests` and `frames` differ by three orders
/// of magnitude (see `bt_gpu`'s `requests` counter); a gate could be built on
/// the ratio but that was not measured.
/// Re-observed after the move to the wgpu window path (2026-09-30):
/// unchanged.
const IDLE_FRAME_LIMIT: u64 = 8;

/// The **minimum** quiet expected at the end of a smoke run: between the last
/// drawn frame and the deadline (the `quiet=` token). Below it is red, `quiet=none` is red too.
///
/// The **complement of [`IDLE_FRAME_LIMIT`], not a copy.** That one sees a
/// leak drawing more than eight content frames in three seconds, i.e. only
/// above ~3 Hz; this one sees every leak whose **period** is shorter than
/// this value (above ~1.15 Hz). The measured gap was exactly this: a
/// half-second leak passes with `content=8` **without exceeding** the limit
/// and that run fell green (the "slow leak" measurement).
///
/// **The rule's direction is reversed in this token:** `quiet` is large in a
/// healthy run, small in a broken one. So the floor is "at most half the
/// lowest healthy observation **and** above the highest broken observation"
/// and is chosen from the **largest** end of the interval — a number chosen
/// from the middle would blind the gate to a slow leak. Derivation
/// (2026-09-17, twenty healthy runs): lowest healthy `1737.12 ms` → ceiling
/// `868.56 ms`; highest broken `129.25 ms` (2026-09-16). `868` is the largest whole millisecond of that interval.
///
/// **It has already fired once, and that is this constant's real lesson.**
/// The 2026-09-16 derivation had given `870` from an end of `1742.29 ms`;
/// after the smoke recipe changed, a twenty-run re-observation lowered
/// the band's lower end to `1737.12` and `870` exceeded the rule's ceiling by
/// **1.44 ms**. The gate was green in those runs — the excess hid in the
/// denominator, not in the number. Lesson: this constant's trigger is narrow
/// and **silent**; if a healthy three-second run drops below `1737 ms` what
/// breaks is not the gate but **the rule itself**, and the number must be re-derived.
///
/// **Four numbers are tied together**: `BT_RUN_SECONDS`'s 3,
/// [`bt_core::smoke_shell`]'s 1-second sleep, the same recipe's cursor jump
/// **distance** and this floor. The quiet is `run duration − (sleep +
/// settling)`, so **if either of the two moves this number must move too**:
/// with `BT_RUN_SECONDS=2` the tail shrinks to ~0.75 seconds and the gate
/// falls while the code is right. If the three are spread over three files,
/// when one moves the gate silently becomes fragile.
///
/// **A fifth input arrived with tabs:** the smoke run's background tab is
/// born first, from the same recipe, and its `\033[2G` must land while it is
/// hidden (the `back_wakes=` witness). The deadline counts from the measured
/// tab's birth, so this floor's tail is the measured tab's alone — but the
/// sleep now serves two clocks: shortened below the background tab's first
/// frame, its print lands before it hides and the run falls red on the
/// background arm, not here.
///
/// **Known false positive** (same root as [`IDLE_FRAME_LIMIT`]'s): dragging
/// the window, covering and uncovering it or waking the screen during the
/// last `QUIET_FLOOR` of the run gives birth to a legitimate frame and resets
/// the tail. The lasting remedy is the same: keep geometry-caused frames out
/// of the counter (a recorded debt).
///
/// Asked only in [`Workload::Smoke`]: the measurement load streams output
/// until the deadline, so there the quiet **must** be near zero (with the
/// same rationale as [`Verdict::MotionUnsettled`] being exempt in the same arm).
///
/// Re-observed after the move to the wgpu window path (2026-09-30): the
/// lowest healthy run was `1746.88 ms` (half: `873.44`), the highest broken
/// one `155.21 ms` — `868` is still inside the rule, unchanged.
const QUIET_FLOOR: Duration = Duration::from_millis(868);

/// The **single** branch of the entries that open onto the user's world.
///
/// A timed run (`make smoke`, measurement) does not see the settings file,
/// file watching, the system's light/dark appearance, the Reduce Motion
/// setting and the Theme menu filling from `themes/`:
/// the gate's result must not depend on that machine's `~/.config/bateri/`:
/// [`AppDelegate::load_settings`], which reads the file and sets up the
/// watch, and [`AppDelegate::reload_settings`], [`AppDelegate::apply_appearance`],
/// which reads the appearance, and `menuNeedsUpdate:`, which fills Theme ▸.
/// "Settings…", which creates the file ([`AppDelegate::edit_settings`]), and
/// the theme choice that writes ([`AppDelegate::save_theme`]) look at this
/// value too and do not write their own `run.is_some()` condition — the day
/// one of five separate conditions is forgotten the gate would silently be
/// tied to the user's file.
///
/// **The fifth is Reduce Motion** ([`resolve_reduce_motion`]) and
/// its branch is not in the settings file but in the system: if
/// `NSWorkspace`'s accessibility setting were read, `make smoke`'s `motion=`
/// token would be tied to the measuring machine's accessibility preference,
/// i.e. the gate would fall green on one machine and red on another. The
/// [`AppDelegate::observe_reduce_motion`] that sets up the observer looks at
/// the same value too.
///
/// The cost: no gate sees the wire from file to screen; temporary-directory
/// tests (`settings`) and visual inspection carry it.
///
/// **Not stored**, derived every time it is asked from [`AppDelegate::inputs`]
/// and `Ivars.run`: a separate ivar would be a second copy of the same
/// decision and the day the two diverge a timed run would read the user's file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Inputs {
    /// Timed run: embedded defaults, nothing from outside.
    Hermetic,
    /// The user's session. `config_root` `None` → the home directory could not
    /// be resolved and the settings file is not searched for.
    User { config_root: Option<PathBuf> },
}

/// [`Inputs`]'s decision — pure, tested.
/// Whether ⌘Z is not Undo Move's to take: the keyboard is in a field being edited, or in a
/// program's view where Undo is the content's (the shortcut table marks it so:
/// `content_in_view`). A pane that shows a view while the keyboard is somewhere else is not
/// either.
fn undo_is_not_ours(editing: bool, content_in_view: bool) -> bool {
    editing || content_in_view
}

fn decide_inputs(run: Option<Run>, home: Option<PathBuf>, profile: Option<&str>) -> Inputs {
    match run {
        Some(_) => Inputs::Hermetic,
        None => Inputs::User {
            config_root: home
                .as_deref()
                .map(|home| settings::profile_root(home, profile)),
        },
    }
}

/// Three-valued `[motion] reduce_motion` + the system's answer → a single
/// `bool` ([`launch::reduce_motion`]) — except in a timed run, which never
/// consults the system: in [`Inputs::Hermetic`] `make smoke`'s line would be
/// tied to the measuring machine's accessibility setting
/// (`hermetic_run_does_not_read_reduce_motion`).
fn resolve_reduce_motion(
    inputs: &Inputs,
    setting: ReduceMotion,
    system: impl FnOnce() -> bool,
) -> bool {
    if let Inputs::Hermetic = inputs {
        return false;
    }
    launch::reduce_motion(setting, system)
}

/// `[terminal] scrollbar` + the system's scroll bar preference → the bar's
/// one resolved form ([`launch::scrollbar`]). **A timed run never asks the
/// system and gets `Auto`** — `make smoke`'s grid and tokens must not depend
/// on the measuring machine's preference (or a mouse plugged into it):
/// `Always` would take columns from the grid.
fn resolve_scrollbar(
    inputs: &Inputs,
    setting: Scrollbar,
    overlay: impl FnOnce() -> bool,
) -> ScrollbarMode {
    if let Inputs::Hermetic = inputs {
        return ScrollbarMode::Auto;
    }
    launch::scrollbar(setting, overlay)
}

/// How a new window is opened — [`AppDelegate::open_window`]'s two decisions
/// come from here: tab or window, and whether the shell gets a first input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opening {
    /// ⌘N, Dock icon, the startup's first window: a separate window, local shell.
    Window,
    /// ⌘T and the tab bar's `+`: a tab in `from`'s window, right of the
    /// selected one; to the same host if `from` is remote.
    Tab,
    /// Shell ▸ New Local Tab (⌥⌘T): a tab, always a local shell.
    LocalTab,
    /// Shell ▸ Split Right / Split Down (⌘D / ⇧⌘D): a split next to the focused
    /// pane; by ⌘T's rule, to the same host from a remote pane.
    /// The axis is carried by [`AppDelegate::open_split`].
    Split,
    /// Session restore: a saved pane — its directory, identity, zoom,
    /// history and ready remote line come from the save, not from a `from`
    /// ([`restored_launch`]).
    Restore,
}

/// A restored window and its built tabs: each tab's id with its index in
/// the saved window's tab list ([`AppDelegate::restore_window`]).
type RestoredWindow = (Retained<TerminalWindow>, Vec<(usize, u64)>);

/// Whether ⌘N opens a tab in `key` rather than a window — the system's
/// "Prefer tabs when opening documents" (Desktop & Dock): always, or in full
/// screen while `key` is. With macOS's own tabs off this is no longer
/// AppKit's to do, so it is read here.
fn prefers_tabs(mtm: MainThreadMarker, key: &TerminalWindow) -> bool {
    match NSWindow::userTabbingPreference(mtm) {
        NSWindowUserTabbingPreference::Always => true,
        NSWindowUserTabbingPreference::InFullScreen => key
            .ns_window()
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen),
        _ => false,
    }
}

/// The new shell's first input: only with ⌘T and splits and only from a remote
/// `from` — the line is `from`'s remote target's escaped line ([`bt_core::Session::remote_line`]).
/// ⌘N is a new workspace, ⌥⌘T the escape route; both are local.
fn initial_line(opening: Opening, remote_line: Option<String>) -> Option<String> {
    match opening {
        Opening::Tab | Opening::Split => remote_line,
        Opening::Window | Opening::LocalTab | Opening::Restore => None,
    }
}

/// Where a new pane starts and what is on its line when the palette chose rather than the pane it
/// grows from: a folder to be born in, a line left ready (a command from the history) or run (a
/// server's `ssh host`). A pane with a `Start` is **local**: it inherits nothing of the source's
/// remote session, whatever the source is ([`first_input`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Start {
    /// The folder the shell starts in; `None`: the source's, as without a `Start`.
    pub(crate) directory: Option<PathBuf>,
    /// The line put on the input line; the user's ⏎ runs it unless `run`.
    pub(crate) line: Option<String>,
    /// Whether `line` runs as the shell's first command: a server the user chose to connect to,
    /// in the tab or split the choice opened. A command from the history never does.
    pub(crate) run: bool,
    /// A terminal a server keeps that nobody shows, which the new pane's first program is the
    /// pipe to ([`Held::resume`]): a terminal from the palette's list of those running in the
    /// background. No line is typed and nothing is inherited — the terminal is the pane's.
    pub(crate) held: Option<Held>,
    /// The identity the pane is born with, when it was decided before it was made: a pane a
    /// program on this Mac asked for, whose terminal the ledger has for it already
    /// ([`crate::hold_service::register_local`]).
    pub(crate) uuid: Option<PaneUuid>,
    /// What the pane runs, when a command asked ([`PaneRuns`]): its integration and its dock follow.
    pub(crate) runs: PaneRuns,
    /// The program the pane is opened for, which its terminal runs in place of a shell: a ⌘-clicked
    /// file or folder ([`AppDelegate::open_program`]).
    pub(crate) program: Option<launch::ProgramStart>,
    /// What bateri opens the pane for when it is one of its own tools ([`launch::Tool`]).
    pub(crate) tool: Option<launch::Tool>,
}

/// Where a command the palette lists ran, in the same order as the list the palette was handed
/// ([`bt_shell_common::palette::Commands::items`]): what a choice needs to find its pane and its
/// output, none of which the rules see.
#[derive(Clone, Debug)]
pub(crate) struct Origin {
    pub(crate) tab: u64,
    pub(crate) pane: u64,
    pub(crate) id: bt_core::CommandId,
    /// The line, as the rules wrote it ([`bt_shell_common::palette::write_line`]); `None` when
    /// it cannot be left on a prompt.
    pub(crate) line: Option<String>,
    /// The command's own text, for the pasteboard.
    pub(crate) text: String,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) remote: bool,
}

/// The new pane's first input and the remote line it inherits (the `ssh` start folder is asked
/// about the second only, never about a line the palette wrote — the folder is the source's
/// server's and the line may name another). A `Start` makes the pane local: nothing inherited,
/// its line waits ([`InitialInput::ready`]) or, for a server, runs; without one ⌘T's rule
/// ([`initial_line`]) runs the source's remote line.
fn first_input(
    opening: Opening,
    remote_line: Option<String>,
    start: Option<&Start>,
) -> (Option<InitialInput>, Option<String>) {
    match start {
        Some(start) => (
            start.line.clone().map(if start.run {
                InitialInput::run
            } else {
                InitialInput::ready
            }),
            None,
        ),
        None => {
            let inherited = initial_line(opening, remote_line);
            (inherited.clone().map(InitialInput::run), inherited)
        }
    }
}

/// The terminal a new pane shows first when it grows from a pane that shows one a server keeps
/// (⌘T, ⌘D): the same `ssh` the source's session has, as the new pane's **first program**
/// ([`Held`]) instead of a line typed into a shell — nothing is written to a shell, the source's
/// connection is the one it rides, and the pane is a remote session from its first byte. Only
/// beside ⌘T's rule ([`initial_line`]) and without a palette `Start` (the pane is local then, as
/// [`first_input`] has it); only for `ssh` — mosh is not a terminal a server keeps; and only
/// where the shell integration is installed (`BATERI_BIN` and the masters' instance in
/// `integration`): elsewhere the program would find nobody. `None`: ⌘T's other rule, the
/// source's line typed to a shell, which a plain `ssh` source still takes.
fn held_start(
    opening: Opening,
    start: Option<&Start>,
    kept: bool,
    target: Option<&bt_core::RemoteTarget>,
    integration: &[(String, String)],
) -> Option<Held> {
    // A terminal chosen from the list of those nobody shows: the pipe asks for it by name,
    // whatever pane the new one grows from.
    if let Some(held) = start.and_then(|start| start.held.as_ref()) {
        return pipe_installed(integration).then(|| held.clone());
    }
    if !matches!(opening, Opening::Tab | Opening::Split) || start.is_some() || !kept {
        return None;
    }
    let target = target.filter(|target| target.kind == RemoteKind::Ssh)?;
    let (program, args) = target.argv.split_first()?;
    (program == "ssh" && !args.is_empty() && pipe_installed(integration)).then(|| Held {
        args: args.to_vec(),
        close_at_end: false,
        resume: None,
        opener: None,
    })
}

/// The entry of `servers` for the server `name` (`deploy@db-1` and `db-1` are one), made when
/// there is none.
fn server_slot<'a>(
    servers: &'a mut Vec<bt_shell_common::palette::ServerFacts>,
    name: &str,
) -> &'a mut bt_shell_common::palette::ServerFacts {
    let bare = bt_core::bare_host(name);
    let at = servers
        .iter()
        .position(|server| bt_core::bare_host(&server.name) == bare)
        .unwrap_or_else(|| {
            servers.push(bt_shell_common::palette::ServerFacts {
                name: name.to_owned(),
                background: Vec::new(),
                elsewhere: Vec::new(),
                panes: Vec::new(),
            });
            servers.len() - 1
        });
    &mut servers[at]
}

/// Whether the shell integration's environment names the executable and the instance a pane's
/// pipe to a terminal on a server needs ([`launch::held_command`]): without them it would find
/// nobody.
pub(crate) fn pipe_installed(integration: &[(String, String)]) -> bool {
    ["BATERI_BIN", "BATERI_SSH_INSTANCE"]
        .iter()
        .all(|key| integration.iter().any(|(name, _)| name == key))
}

/// The remote folder the new pane's terminal starts in: the folder the dock shows
/// ([`bt_core::Session::remote_link_directory`]), when the server could be sent it
/// ([`bt_shell_common::ssh_wrap::is_start_dir`]). It goes to the service, not into the shell's
/// environment ([`crate::hold_service::expect_directory`]).
fn start_directory(dir: String) -> Option<String> {
    bt_shell_common::ssh_wrap::is_start_dir(&dir).then_some(dir)
}

/// The session directory ([`restore::directory`]) — `None` in a timed run and
/// in an unbundled process (`cargo run`), which neither restore nor save,
/// and when the home directory cannot be resolved.
///
/// `bundle_id` and `home` are **closures**, the precedent of
/// [`shell_integration_env`]: a timed run never asks either, so `make smoke`
/// cannot depend on — or touch — the user's saved session
/// (`hermetic_run_does_not_restore_or_save`).
fn restore_dir(
    inputs: &Inputs,
    bundle_id: impl FnOnce() -> Option<String>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Inputs::Hermetic = inputs {
        return None;
    }
    let bundle_id = bundle_id()?;
    let home = home()?;
    Some(restore::directory(
        &home.join("Library/Application Support"),
        &bundle_id,
    ))
}

/// A saved pane's start: its directory, its identity, its history and its remote target's
/// line **ready, not run** — the user's ⏎ connects.
///
/// A pane that showed a terminal a server keeps is different: its first program is the pipe to
/// that terminal again, asked for by name ([`Held::resume`]) — no line is typed and nothing is
/// written to a shell, the pane reads its remote session from the pipe's marks like any pane
/// whose first program is one ([`bt_core::first_command_begun`]). A pane a program on the server
/// asked for is that program's again: it closes when its terminal ends and its card says who
/// asked ([`Held::close_at_end`], [`Held::opener`]). `keeps` says whether the
/// terminal can be asked for ([`crate::hold_service::keeps`]: the ledger has it as one meant to
/// live, on an account it can reach again). When it cannot — it was ended with the bateri that
/// showed it (`keep_running = "update"` after a crash), or the record of it is gone — the pane
/// is today's: a shell with the line ready, and a note under the history that says what
/// became of the terminal.
///
/// A directory that no longer exists is the session's to handle (an unreachable one is
/// inherited, `SessionOptions::working_directory`).
fn restored_launch(
    pane: &SavedPane,
    replay: Option<Vec<u8>>,
    keeps: impl Fn(&SavedKept) -> bool,
) -> Launch {
    let ready = || pane.remote_line.clone().map(InitialInput::ready);
    let (held, initial_input, replay) = match &pane.kept {
        Some(kept) if keeps(kept) => (
            Some(Held {
                args: kept.args.clone(),
                close_at_end: kept.close_at_end,
                resume: Some(Resume {
                    account: kept.account.clone(),
                    terminal: kept.terminal.as_str().to_owned(),
                }),
                opener: kept.opener.clone(),
            }),
            None,
            replay,
        ),
        Some(_) => (None, ready(), Some(fallen_back(replay, Note::Server))),
        None => (None, ready(), replay),
    };
    Launch {
        working_directory: pane.dir.clone(),
        initial_input,
        uuid: Some(pane.uuid.clone()),
        replay,
        env: Vec::new(),
        held,
        // What it comes back as is asked with what became of its terminal ([`PaneRuns::after_restart`]).
        runs: PaneRuns::UserShell,
        // A program a click opened a pane for is not saved: it comes back as the terminal it
        // showed (a server's, by its name), or not at all.
        program: None,
        // A tool is not saved either: nothing a saved pane was is one.
        tool: None,
    }
}

/// Whether a saved pane does not come back: a pane a program on a server asked for, which closes
/// when its terminal ends, whose terminal is no longer there to show (`start` has no pipe to it)
/// — the terminal ended with the quit, or after a crash — and a program a command started on this
/// Mac whose terminal is not there either (`terminal_here`). Had bateri
/// been running, the pane would have closed with it; a pane asked to stay open, and every pane the
/// user opened, comes back as a shell with the note of what became of the terminal.
fn gone_with_its_terminal(pane: &SavedPane, start: &Launch, terminal_here: bool) -> bool {
    let on_a_server =
        start.held.is_none() && pane.kept.as_ref().is_some_and(|kept| kept.close_at_end);
    on_a_server || (pane.runs.ends_with_its_terminal() && !terminal_here)
}

/// How long after the first windows are built a launch counts as settled
/// ([`AppDelegate::settled`]): the layout starts going to disk and the attempt count goes back to
/// nothing ([`restore::settle_attempt`]). Not counted in
/// frames — a background tab, a pane hidden by a zoom or a sleeping display
/// draws none, and a launch with two tabs would never settle. What can still
/// crash a launch after its windows are built is the readers parsing the past
/// of each terminal shown again, which takes a fraction of this, and the launch waits for them
/// ([`SETTLE_TRIES`]); a crash later than that is another fault than the restore. A design
/// constant.
const SETTLE_DELAY: Duration = Duration::from_secs(5);

/// How many [`SETTLE_DELAY`]s a launch waits at most for the panes that still read the past of
/// their terminals: a minute, the bound a pane gives a past that is never said to be complete.
const SETTLE_TRIES: u32 = 12;

/// How long the system waits before it shows ⌘Q's reminder that programs
/// keep running ([`AppDelegate::leave_quit_notice`]). A notification arriving
/// while bateri is still in front is silenced, so it must arrive after the
/// process is gone: what is left of the quit once the reminder is added is at
/// most [`NOTICE_WAIT`] and the process's exit, and two seconds clear that
/// while still reading as the quit's own answer. A design constant.
const NOTICE_DELAY: Duration = Duration::from_secs(2);

/// How long the quit waits for the system to take the reminder: the request
/// must leave the process before it exits, and the system answers within a
/// scheduling round; a system that does not answer within a second does not
/// get to hold the quit. A design constant.
const NOTICE_WAIT: Duration = Duration::from_secs(1);

/// What an update's relaunch waits for ([`AppDelegate::postpone_update`]):
/// the application's unfinished transfers and an open password
/// sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UpdateWait {
    transfers: usize,
    sheet: bool,
}

impl UpdateWait {
    /// Whether the relaunch must wait — the user's answer:
    /// it waits rather than cutting a transfer or a sign-in short.
    fn holds(self) -> bool {
        self.transfers > 0 || self.sheet
    }
}

/// Whether ⇧ is held as this launch begins — macOS' "launch without
/// restoring" gesture: the saved session is not read (the terminals kablo keeps for it wait
/// for the next launch, untouched), so a restore that crashes every launch has a way out.
/// Read before `NSApplication` exists: the class's modifier state is the window server's, it
/// needs no application. Never in a timed run.
pub(crate) fn shift_held_at_launch(opts: &Options) -> bool {
    opts.run.is_none() && NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Shift)
}

/// A saved window frame clamped onto a visible screen: the screen
/// it overlaps most, or the main one (the first) if it overlaps none — a
/// display unplugged since the quit; the size shrinks to the screen and the
/// origin moves inside. Frames are AppKit's (bottom-left origin, points), the
/// screens their `visibleFrame` (no menu bar, no Dock). No screen: unchanged.
fn clamp_frame(frame: Frame, screens: &[Frame]) -> Frame {
    let overlap = |screen: &Frame| {
        let width = (frame.x + frame.width).min(screen.x + screen.width) - frame.x.max(screen.x);
        let height = (frame.y + frame.height).min(screen.y + screen.height) - frame.y.max(screen.y);
        width.max(0.0) * height.max(0.0)
    };
    let mut best: Option<(&Frame, f64)> = None;
    for screen in screens {
        let area = overlap(screen);
        if area > 0.0 && best.is_none_or(|(_, most)| area > most) {
            best = Some((screen, area));
        }
    }
    let Some(screen) = best.map(|(screen, _)| screen).or_else(|| screens.first()) else {
        return frame;
    };
    let width = frame.width.min(screen.width);
    let height = frame.height.min(screen.height);
    Frame {
        x: frame.x.clamp(screen.x, screen.x + screen.width - width),
        y: frame.y.clamp(screen.y, screen.y + screen.height - height),
        width,
        height,
    }
}

/// What shell integration adds to the child — nothing if not set up,
/// and never in a timed run: `make smoke`'s result must not depend on the
/// measuring machine's shell or its configuration, so neither `shell` nor
/// `script_dir` is consulted there (`hermetic_run_does_not_set_up_shell_integration`).
/// The decision itself is the pane's ([`launch::integration_env`]).
fn shell_integration_env(
    inputs: &Inputs,
    setting: ShellIntegration,
    completion_list: bool,
    shell: impl FnOnce() -> Option<PathBuf>,
    script_dir: impl FnOnce(child::ShellKind) -> Option<PathBuf>,
    bash_version: impl FnOnce(&Path) -> Option<child::BashVersion>,
    process: ProcessEnv,
) -> Integration {
    if matches!(inputs, Inputs::Hermetic) {
        return Integration::default();
    }
    launch::integration_env(
        setting,
        completion_list,
        shell,
        script_dir,
        bash_version,
        process,
    )
}

/// The application's delegate — the way back from a window to the app level.
///
/// A window does **not** hold a reference to the app delegate: the delegate
/// lives for the whole process and can be found each time from `NSApp`'s
/// `delegate` property, so a stored reference would only add a cycle or a
/// dangling possibility. Its callers: main-queue jobs (the alternate-screen
/// messenger, the title news, the shell's exit, a closing window's removal
/// from the list — from id to window), point-size actions (the setting's
/// font) and geometry (the font diagnostic's subtitle). `None` → the delegate is not bound yet; the caller silently drops.
pub(crate) fn delegate(mtm: MainThreadMarker) -> Option<Retained<AppDelegate>> {
    let delegate = NSApplication::sharedApplication(mtm).delegate()?;
    let object: &AnyObject = (*delegate).as_ref();
    object.downcast_ref::<AppDelegate>().map(Message::retain)
}

/// The notification of the watch sources ([`notify_settings_changed`]).
///
/// The watch notifies on its own background queue (`watch`'s contract); the
/// applier needs the main thread, so the event hops there.
///
/// **At most one hop in flight** ([`WATCH_PENDING`]): earlier the sources
/// ran on the main queue and libdispatch merged the events that arrived while
/// main was busy into one handler call. Without the flag a burst (a chunked
/// write, a rename-over's directory + file events) would reload the settings
/// once per event on the main thread.
fn watch_notify() -> Notify {
    Arc::new(|| {
        if !WATCH_PENDING.swap(true, Ordering::AcqRel) {
            DispatchQueue::main().exec_async(|| {
                // Cleared **before** the reload reinstalls and rereads: an
                // event after this point posts a new hop, so no save is lost.
                WATCH_PENDING.store(false, Ordering::Release);
                notify_settings_changed();
            });
        }
    })
}

/// Whether a watch event's hop to the main queue is already queued
/// ([`watch_notify`]).
static WATCH_PENDING: AtomicBool = AtomicBool::new(false);

/// Carries a watch event to the applier: **with a targetless action** to
/// `settingsDidChange:`, through the path of the appearance change (`view.rs`).
///
/// It captures nothing: had the source's context held a delegate reference
/// the cancel handler would drop it and tie its lifetime to libdispatch's
/// cancel timing. The responder chain reaches `NSApp` and its delegate even
/// when no window is key (the user is in the editor).
fn notify_settings_changed() {
    // audit: the only caller is `watch_notify`, which runs this through
    // `DispatchQueue::main().exec_async`, and work on the main queue is on the
    // main thread by definition.
    let mtm = MainThreadMarker::new().expect("the watch notification is hopped to the main queue");
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: the selector is valid; the target `None` → the responder chain.
    // Its receiver is `AppDelegate::settings_did_change`, which takes a single
    // `Option<&AnyObject>` argument and does not look at the sender. If there
    // is no receiver (the delegate is not bound yet) it returns `false` and the event drops; the next save arrives again.
    let _ = unsafe { app.sendAction_to_from(sel!(settingsDidChange:), None, None) };
}

/// The first item that holds the key and is **not closed** — the single rule
/// for lookups by id (`AppDelegate::pane`, `window_by_tab`).
/// `key` gives, per item, `(matches, closed)`.
///
/// A closed item is `None` even if it matches: the pane's window leaves the
/// list one turn later (`forget_window`) and in the meantime a stale message
/// from the reader thread or a `bateri://tab/` open must not find a closed
/// session. Pure, tested.
fn find_open<T>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> (bool, bool)) -> Option<T> {
    items.into_iter().find(|item| {
        let (matches, closed) = key(item);
        matches && !closed
    })
}

/// Opens the file in the user's editor; `false` if no way could open it.
///
/// First the file type's default application (`NSWorkspace`, the path of a
/// double-click in Finder). The application that claims `.toml` does not
/// exist on every machine — even if the system does not recognize the type
/// nobody may open it; then the default **text** editor (`open -t`, TextEdit
/// on most machines). The second is a child process and its return is awaited: `open` hands the job to LaunchServices and exits at once.
///
/// **Known limit — the main thread waits.** `open` does not return while the
/// editor starts cold and the display link is on the main thread: meanwhile
/// the window draws no frames and no keys are processed (a code review
/// finding, waived). Only when no application claims `.toml`
/// and on the user's own click; focus is moving to the editor anyway. Not waiting would cut the error's path to the subtitle.
fn open_in_editor(path: &Path) -> bool {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    if NSWorkspace::sharedWorkspace().openURL(&url) {
        return true;
    }
    std::process::Command::new("/usr/bin/open")
        .arg("-t")
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

/// Turns off the **accent popover** of a held-down letter: in a terminal a
/// held key means **repeat** (`j` in vim, `u` in the shell), the popover would swallow it.
///
/// The side effect comes with `NSTextInputClient` itself: in a
/// view that does not implement the protocol the popover did not appear anyway.
///
/// The place written is the app's **own `registerDefaults`**, i.e. the
/// in-memory registration domain: the user's plist is left untouched and the
/// setting does not carry from run to run. The rationale is the same as the
/// rule of not touching the shell's rc file — we do not write to the user's
/// file. The evidence of an installed product shows the same key: iTerm2 keeps
/// `ApplePressAndHoldEnabled = 0` in its own domain.
///
/// **Half was measured** (2026-09-20): in this machine's `NSGlobalDomain`
/// `ApplePressAndHoldEnabled` **does not exist** (`defaults read -g`), i.e.
/// in the lookup order there is no link above the registration domain to
/// override it — the set gate's objection "NSGlobalDomain or MDM may be overriding" is moot in this setup.
///
/// **The second half was measured too** (2026-09-20, the user in a real
/// window): when a letter is held the popover **does not appear**, i.e.
/// AppKit reads the decision through `NSUserDefaults` and sees the
/// registration domain. The source of the suspicion was the possibility of
/// looking at `CFPreferences` directly (iTerm2 keeping the value in the
/// *persistent* domain was a hint of that possibility; ghostty uses the same
/// `registerDefaults` path) and it fell. A hermetic test would depend on the machine; what closed it was holding `e` down.
///
/// **Had it not held, the symptom would have had two halves** and the second
/// silent: the noisy half is the held key not repeating, the silent half is
/// the letter chosen from the popover going to the shell **twice** — that call
/// is `insertText:"é" replacementRange:{n-1,1}` and since
/// `view::BateriView` skips the range, `eé` is typed. What opens the popover
/// is `NSTextInputClient` itself, i.e. the same change that causes both
/// symptoms and whose only remedy is here.
fn disable_press_and_hold() {
    let key = ns_string!("ApplePressAndHoldEnabled");
    let off = NSNumber::numberWithBool(false);
    let defaults = NSDictionary::from_slices::<NSString>(&[key], &[off.as_ref()]);
    // SAFETY: the dictionary's key is an `NSString`, its value an `NSNumber`
    // that can enter a property list — the types `registerDefaults` wants.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

/// The delegate's state — **app-wide**. Everything per-window (window, view,
/// surface, renderer, session, link, dock share, temporary point size) is in
/// [`TerminalWindow`]; here are the settings, watch sources, subtitle slots,
/// the measurement ledger, the timed run's recipe and the window list.
pub(crate) struct Ivars {
    /// The timed run's recipe; `None` → the user's own session. The deadline,
    /// the guard, the fixed shell and the report **all** depend on this together.
    run: Option<Run>,
    /// The timed run's measured pane: the one whose counters, `quiet=` and
    /// `teardown=` the report prints ([`AppDelegate::measured_pane`]). Set
    /// when it is born — the first window's pane under [`Workload::Load`],
    /// the second tab's under [`Workload::Smoke`]
    /// ([`AppDelegate::open_measured_tab`]). Held by identity because a
    /// smoke run has two tabs and "the first window's focused pane" would
    /// silently become whichever is selected at the deadline.
    measured: Cell<Option<u64>>,
    /// The smoke run asked for its measured tab — once, by whichever came
    /// first: the background tab's first content frame or the backstop
    /// ([`AppDelegate::open_measured_after_first_frame`]).
    measured_asked: Cell<bool>,
    /// The smoke run's background tab, from the moment it left the screen;
    /// `None` in every other run and before then.
    background: Cell<Option<Hidden>>,
    /// The subtitle's slots; written only by [`AppDelegate::post_notices`].
    /// App-wide, because their sources (settings, theme, font, write) are too:
    /// every window's subtitle shows the same text.
    notices: RefCell<Notices>,
    /// The current settings: [`AppDelegate::load_settings`] writes at startup,
    /// [`AppDelegate::reload_settings`] on save; the appearance applier reads
    /// for `theme_for`, Theme ▸ for the checked item. In a timed run the
    /// defaults, and the appearance applier never reads them (`Inputs::Hermetic`).
    ///
    /// Stored because the appearance change must know which theme to choose
    /// without rereading the file, and the live refresh takes its diff against
    /// this. An unusable save does **not change** it: the next appearance
    /// change chooses with the last good settings.
    settings: RefCell<Settings>,
    /// The shortcuts in effect: the table read against `[keys]` of [`Ivars::settings`], written
    /// by [`AppDelegate::apply_keys`] at launch and on every change of `[keys]`. The menu holds
    /// them as keys, the rest reads them here — the tab bar's hints, the palette's numbers, the
    /// holds that show them — so no surface keeps a modifier of its own.
    keys: RefCell<Rc<Resolved>>,
    /// The setting a preview shows over the file's, while the palette's highlight is on one
    /// ([`AppDelegate::preview_edit`]); then [`Ivars::settings`] holds what is shown and this
    /// holds what the file says.
    preview: RefCell<Option<settings::Preview>>,
    /// The settings directory's sources: the root, `themes/`, `settings.toml`
    /// ([`settings::watched_paths`]). Never set up in a timed run nor when the
    /// home directory cannot be resolved.
    config_watch: RefCell<Option<Watch>>,
    /// The active user theme's file. A separate slot, because its name also
    /// changes with the appearance and an appearance change does not reread
    /// the settings file; if the embedded theme is chosen there is no file and the slot has no source.
    theme_watch: RefCell<Option<Watch>>,
    /// The measurement ledger — `None` and never allocated when the gate is off.
    ///
    /// `bt-gpu`'s type but its owner is here: `DisplayLink` and the completion
    /// block each write a copy, and the one read at shutdown (the report) is this copy.
    stats: Option<Arc<Stats>>,
    /// The open windows, each carrying its tabs. **Owned here**: the window's
    /// delegate property is weak and `TerminalWindow` is held nowhere else.
    /// Windows are created by [`AppDelegate::open_window`], the restore, and
    /// the move of a tab or a pane to a window of its own
    /// ([`AppDelegate::open_window_around`]); a closing window leaves one
    /// turn later ([`AppDelegate::forget_window`]).
    ///
    /// The on-save paths walk this list and, while walking, take a **copy** of
    /// it ([`AppDelegate::windows`]): a call going to a window can come back
    /// and reach here (`sync_geometry` → [`AppDelegate::post_notices`]).
    windows: RefCell<Vec<Retained<TerminalWindow>>>,
    /// The one id counter: windows, tabs and panes draw from it
    /// ([`TerminalWindow::id`], [`TerminalTab::id`], [`TerminalPane::id`] —
    /// one namespace); ids are not reused, so a stale message going to a
    /// closed window, tab or pane cannot find another.
    next_id: Cell<u64>,
    /// The numbers a window, a group and a tab are known by from outside (`w1`, `g1`, `t3`):
    /// counted apart from `next_id`, kept in the session directory so a restart goes on from
    /// them, and held in memory alone when there is no such directory (`Counters`).
    ids: RefCell<ids::Counters>,
    /// Was the last-seen system appearance dark — the gate of
    /// [`AppDelegate::apply_appearance`]. `None`: no change has arrived yet (the first news always passes).
    ///
    /// The gate is a **saving**, not a correctness requirement: the KVO news
    /// also arrives when the appearance's name changes (accent color, high
    /// contrast) and the theme depends only on the light/dark bit; if the bit
    /// is the same there is no reason to reread the theme file and repaint all windows.
    appearance_dark: Cell<Option<bool>>,
    /// The scroll bar's last applied resolved form — the gate of
    /// [`AppDelegate::apply_scrollbar`], the one "the resolved value changed"
    /// point the settings file and the system's preference both reach.
    /// `None`: nothing applied yet (the launch's call always passes).
    scrollbar: Cell<Option<ScrollbarMode>>,
    /// The settings window (bateri ▸ Settings…): born on first open, hidden
    /// when closed and lives for the whole process. **Not** a
    /// terminal window — it does not enter [`Ivars::windows`], i.e. ⌘Q's
    /// confirmation, settings propagation and tab jobs do not see it. Never born in a timed run.
    settings_window: RefCell<Option<Retained<SettingsWindow>>>,
    /// The settings file's state at its last read: the settings
    /// window's lock and line diagnostics come from here. Written at startup
    /// and at every live read, so even if the window opens later it sees the file's state.
    settings_state: RefCell<settings::FileState>,
    /// What plays the vibration and the sounds of the views of the application's panes and what
    /// the application plays itself (`feel`): the trackpad and the speaker are opened when
    /// something is first played.
    feel: Rc<crate::feel::Feel>,
    /// The system's notices of trackpads coming and going and what the Mac's waking says to them:
    /// what `feel` found of the trackpads is looked for again when they change
    /// ([`AppDelegate::observe_trackpads`]).
    trackpads: OnceCell<(crate::feel::Trackpads, Option<crate::feel::Watch>)>,
    /// The programs `[apps] sources` lists, followed on a thread of their own
    /// ([`bt_shell_common::apps`]): started once the settings are read
    /// ([`AppDelegate::start_apps`]), never in a timed run.
    apps: OnceCell<bt_shell_common::apps::Tracker>,
    /// The followed programs that open files and folders, as last read from their folders: read
    /// by the first ⌘-hover over a path, then kept and dropped when the programs change
    /// ([`AppDelegate::openers`]).
    openers: RefCell<Option<Rc<Vec<bt_shell_common::apps::opens::Opener>>>>,
    /// What the last look at the releases of browserpen and the browser engine found, which decides
    /// whether the first click on a web address asks ([`bt_shell_common::web_links::Lookup`]).
    links_lookup: Cell<bt_shell_common::web_links::Lookup>,
    /// The releases are being read now, on a thread of their own.
    links_reading: Cell<bool>,
    /// How long the next read waits after one that the network did not answer: five minutes,
    /// and longer after each, as the check of the programs does.
    links_retry: Cell<std::time::Duration>,
    /// A read of the releases is waiting for its retry's turn: the one chain of retries there is
    /// (a read that is asked for meanwhile, and again finds no answer, does not start another).
    links_retry_pending: Cell<bool>,
    /// When a click last brought back what was said yes to ([`AppDelegate::links_fetching`]): the
    /// next clicks do not check the programs and read the notice again for a while.
    links_fetched: Cell<Option<std::time::Instant>>,
    /// Why kablo could not put browserpen in place on this Mac, from the check of the programs
    /// that last ended (what the first click's card says under browserpen).
    links_install_trouble: RefCell<Option<String>>,
    /// The download of the browser engine ([`EngineJob`]).
    engine_job: RefCell<EngineJob>,
    /// The Shell menu's delegate ([`crate::menu::install`]): the menu holds it
    /// weakly, this is what keeps it alive.
    shell_menu: OnceCell<Retained<ShellMenuDelegate>>,
    /// Sparkle's updater ([`crate::updater`]): "Check for Updates…" holds it
    /// weakly, this is what keeps it alive.
    /// Empty in an unbundled and timed run.
    updater: OnceCell<crate::updater::Updater>,
    /// bateri's ssh masters: one registry for every pane, so two jobs to
    /// one host open one master ([`PaneLaunch::masters`]). `None` in a timed run
    /// (no askpass, no master — the remote jobs take today's argv) and when the
    /// running binary's path is unknown (it is the askpass program).
    masters: Option<Arc<Masters>>,
    /// The folder bateri keeps on this Mac for the files of the views of the programs that run
    /// here to cross through ([`bt_shell_common::stage`]), made as the application opens.
    /// `None` in a timed run, without a home directory, and where the folder could not be made:
    /// the programs get their files in the terminal's stream then.
    stage: Option<bt_shell_common::stage::Folder>,
    /// Who bateri is to its panes ([`launch::Identity`]): its name, its own
    /// executable as the integration's helper, its bundled zsh scripts.
    identity: Rc<Identity>,
    /// The session directory's lock, held from launch to the
    /// save at quit ([`AppDelegate::save_session`] takes it — the one-shot).
    /// `None`: a timed run, an unbundled process, or another instance of the
    /// same bundle holds it — this one neither restores nor saves.
    restore_lock: RefCell<Option<restore::Lock>>,
    /// What the command palette's Recent holds: read from the session directory the first time
    /// the palette opens ([`AppDelegate::palette_recent`]), kept in memory from then on and
    /// written back on a choice ([`AppDelegate::palette_chose`]). `None`: not read yet.
    palette_recent: RefCell<Option<bt_shell_common::palette::Recent>>,
    /// The order the tabs of every window were looked at, the latest first: ⌘P's order
    /// ([`AppDelegate::note_visit`], [`AppDelegate::forget_visit`]). In memory only — after a
    /// restart the tabs are listed in the strip's order until they are looked at.
    visits: RefCell<bt_shell_common::palette::Visits<u64>>,
    /// The directories panes reported in this run, the latest first, and the servers they were
    /// connected to ([`AppDelegate::note_places_of`]): what ⌘O lists beside what is open now.
    /// In memory only.
    folders_seen: RefCell<bt_shell_common::palette::Seen>,
    hosts_seen: RefCell<bt_shell_common::palette::Seen>,
    /// The host names `~/.ssh/config` holds, as the last background read found them
    /// ([`AppDelegate::refresh_ssh_hosts`]).
    ssh_hosts: RefCell<Vec<String>>,
    /// The keys of the ports that were listening when the palette was last opened: what the
    /// root suggests is a port that was not ([`AppDelegate::palette_fresh_ports`]). In memory.
    ports_seen: RefCell<std::collections::HashSet<String>>,
    /// bateri ▸ Quit and End Programs asked for the next quit — consumed by
    /// it ([`AppDelegate::terminate_reply`]), whatever it turns into.
    end_programs: Cell<bool>,
    /// This quit ends the terminals kablo keeps for the panes — the ones of this Mac and the
    /// ones on servers ([`bt_shell_common::kablo::quit::fate`]): set by
    /// [`AppDelegate::terminate_reply`] when the quit closes the panes, taken by
    /// [`AppDelegate::shutdown`], which says so to the service before it signals a pane's
    /// program.
    end_kept: Cell<bool>,
    /// This quit is the update's: the terminals left in the ledger are carried on by the bateri
    /// that starts next ([`AppDelegate::terminate_reply`] sets it, [`AppDelegate::shutdown`]
    /// writes it down).
    leaving_for_update: Cell<bool>,
    /// This quit keeps the programs kablo keeps running (⌘Q under `keep_running = "quit"`): the
    /// reminder that they do is left when the panes close ([`AppDelegate::shutdown`]).
    quit_keeps: Cell<bool>,
    /// The application is going: set first thing in [`AppDelegate::shutdown`], never
    /// cleared. AppKit closes every window **after** `applicationWillTerminate:` returns,
    /// and each close reaches the window's `windowWillClose:` like the user's red button;
    /// this tells the two apart ([`AppDelegate::is_terminating`]) — what becomes of the
    /// terminals on servers at a quit is [`AppDelegate::shutdown`]'s, by `keep_running`.
    terminating: Cell<bool>,
    /// The Mac is logging out, restarting or shutting down
    /// (`NSWorkspaceWillPowerOffNotification`): the programs end with it, so
    /// a quit leaves no reminder that they keep running. Never cleared — a
    /// logout cancelled after bateri saw it costs that reminder only.
    powering_off: Cell<bool>,
    /// Sparkle's install handler while the relaunch waits for the transfers
    /// and the password sheets to end ([`AppDelegate::postpone_update`]).
    postponed_update: RefCell<Option<RcBlock<dyn Fn()>>>,
    /// ⇧ was held when this launch began ([`shift_held_at_launch`]), or the two launches before
    /// it read the session and never settled ([`restore::AttemptMode::GiveUp`]): nothing is
    /// restored.
    skip_restore: Cell<bool>,
    /// The two launches before this one read the session and never settled, and this one gave it
    /// up ([`restore::AttemptMode::GiveUp`]): its saved windows are kept untouched — nothing is
    /// written over them — until the person opens them ([`AppDelegate::open_given_up_windows`]).
    gave_up: Cell<bool>,
    /// The session directory this launch marked as running ([`restore::begin_launch`]): a clean
    /// quit removes the marker there, by the directory alone, because the launch may have let go
    /// of its lock ([`AppDelegate::mark_clean_quit`]).
    attempt_dir: RefCell<Option<PathBuf>>,
    /// The launch before this one read the session and never settled
    /// ([`restore::AttemptMode::Safe`]): what went through a parser then is not read again.
    safe_restore: Cell<bool>,
    /// Window ▸ Pin Hotkey Window: the hotkey window stays where the focus leaves it. In memory
    /// only, gone with the application (a pin is a state of now, `[hotkey_window]
    /// hide_on_click_away = false` is the lasting choice).
    hotkey_pinned: Cell<bool>,
    /// The system's hold on the hotkey window's key: built **only** by an instance that owns the
    /// keys ([`AppDelegate::apply_global_keys`]), never in a timed run, a test or the agent's copy.
    global_keys: RefCell<Option<crate::global_keys::SystemKeys>>,
    /// What the system holds of it, and why it does not when it does not.
    hotkey_registration: RefCell<bt_shell_common::hotkey::Registration>,
    /// This launch is the arrival of an update from the bateri before kablo: its update's
    /// holder was waiting ([`retired_holders::update_waiting`]). The ledger of that bateri does
    /// not say it left to be updated, and this is what does.
    old_update: bool,
    /// The launch settled: the layout goes to disk on its edges
    /// ([`AppDelegate::save_layout_later`]).
    layout_writer: Cell<bool>,
    /// A delayed layout write is in the main queue (at most one).
    layout_save_pending: Cell<bool>,
    /// The ⌘ watch of the tabs' key hints (`tab_bar::watch_command_key`):
    /// the monitor's token, kept for the process's lifetime.
    command_monitor: RefCell<Option<Retained<AnyObject>>>,
    /// The watch of ⌘⌥ with two fingers, a pinch or a wheel over a floating card
    /// (`card_gesture::watch`): the monitor's token, kept for the process's lifetime.
    card_monitor: RefCell<Option<Retained<AnyObject>>>,
    /// What the key watch last saw held ([`Hold`]): only when it was ⌘ or
    /// ⌥⌘ does a release or a key press walk the windows
    /// ([`AppDelegate::hold_changed`]).
    hold: Cell<Hold>,
    /// The source of the tab being carried between windows
    /// ([`tab_drag`](crate::tab_drag)), kept here from the session's start to a
    /// turn after its end: the window the drag began in may close first, and
    /// the session's own hold on its source is not relied on.
    pub(crate) tab_drag: RefCell<Option<Retained<TabDragSource>>>,
    /// What the carried tab's block shows over the panes ([`crate::tab_merge`]).
    pub(crate) tab_merge: RefCell<Option<Merge>>,
    /// Where what is carried was let go on a bar — the window and the decision
    /// ([`Landed`]) — until the session ends and [`AppDelegate::tab_drag_ended`] carries it out:
    /// the windows are not touched inside the drop.
    tab_drop: RefCell<Option<(u64, Landed)>>,
    /// What Undo Move takes back: the last move of panes between tabs and
    /// windows, as a picture of what it changed ([`Record`]). One step, and
    /// dropped by every other change of the tab list
    /// ([`AppDelegate::forget_undo`]) and by what the picture no longer
    /// matches ([`AppDelegate::undo_ready`]).
    undo: RefCell<Option<Record>>,
    /// A press with ⌥⌘ held that is, or may become, a pane's carry
    /// ([`crate::pane_drag`]). One at a time; its monitor lives with it.
    pane_drag: RefCell<Option<Session>>,
    /// The headers are to be asked where the pointer is one turn of the main queue from now
    /// ([`AppDelegate::settle_heads_later`]): one ask for any number of asks until then.
    heads_settling: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject subclassing carries no requirement; AppDelegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriAppDelegate"]
    #[ivars = Ivars]
    pub(crate) struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            let mtm = self.mtm();
            disable_press_and_hold();
            // The fonts that ship with the app are registered for this process first of
            // all: the first pane opens its atlas below and the Font list is taken just
            // after, and a family registered later would not show until the next launch.
            // A timed run goes the same way, so the smoke gate runs on the fonts users get.
            crate::font_options::register_app_fonts();
            // The `PATH` the ssh the application runs gets is the user's
            // shell's, asked first so that it is in before the restored panes
            // dial; a timed run starts no ssh and runs no startup file.
            if self.ivars().run.is_none() {
                crate::child::learn_login_path();
                // The font list the settings window and the palette show takes a fraction
                // of a second the first time: taken now, off the main thread.
                crate::font_options::warm_families();
            }
            // macOS's own tabs are off: every window carries its tabs itself
            // (`window`'s header). Turned off before the menu exists, so AppKit
            // adds no Show Tab Bar / Show All Tabs to View and no tab items
            // to Window — they would act on a tab bar that is not there.
            NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
            // The updater comes **before** the menu: it is its item's target. A
            // timed run does not go out to the network and an update question must not cover the window.
            if self.ivars().run.is_none()
                && let Some(updater) = crate::updater::start()
            {
                let _ = self.ivars().updater.set(updater);
            }
            let shell_menu = crate::menu::install(
                mtm,
                ProtocolObject::from_ref(self),
                self.ivars().updater.get().map(|u| &*u.controller),
            );
            let _ = self.ivars().shell_menu.set(shell_menu);
            // The settings are read **before** the first window: `scrollback` and
            // the theme enter `SessionOptions`, and the font setting also
            // determines the cell size, i.e. the first grid and the first
            // `TIOCSWINSZ` the shell sees. The window no longer needs to be born
            // first for the diagnostics to reach the subtitle: the new window takes
            // its subtitle over from the slots (`open_window`).
            self.load_settings();
            self.start_apps();
            // The menu was built with the table's defaults; the file's `[keys]` go in now.
            self.apply_keys(&self.settings());
            // Quit and End Programs is there only under `keep_running = "quit"`.
            crate::menu::set_end_programs_visible(mtm, self.settings().keep_running);
            NSApplication::sharedApplication(mtm).activate();
            // `"quit"`'s reminder needs the permission to notify: asked now,
            // while bateri is in front, never at the quit itself.
            if self.ivars().run.is_none()
                && leaving::asks_notification_permission(None, self.settings().keep_running)
            {
                crate::uploader::request_notification_permission();
            }
            // The renderer is born with the window and its error
            // lands here. `didFinishLaunching` cannot return an error; a terminal
            // window without Metal or without a shell is an empty box, and formerly
            // the error `run` returned was printed in `main` with the same line and
            // the same exit code. **Only for the first window**: the error of
            // ⌘T/⌘N does not end the process ([`AppDelegate::open_window_or_report`]).
            //
            // The saved session comes back here if there is one; otherwise
            // — or if not a single window of it could be built — today's first
            // window ([`AppDelegate::restore_or_open`]).
            if let Err(e) = self.restore_or_open() {
                eprintln!("bateri: {e}");
                std::process::exit(1);
            }
            // The system's key for the hotkey window: after the session lock is taken, which says
            // whether this is the instance that holds it ([`AppDelegate::apply_global_keys`]).
            self.apply_global_keys(&self.settings());
            // The launch settles a moment after its windows are built
            // ([`AppDelegate::settled`]).
            self.settle_later();
            // The system's Reduce Motion notification is app-wide and once; the
            // window's first value descended to its own link in `start`.
            self.observe_reduce_motion();
            // ⌘ held alone shows the tabs' keys; one watch for every window.
            self.ivars()
                .command_monitor
                .replace(crate::tab_bar::watch_command_key());
            // And ⌘⌥ over a floating card, with two fingers, a pinch or a wheel.
            self.ivars()
                .card_monitor
                .replace(crate::card_gesture::watch());
            // The scroll bar's system preference likewise; the panes were born
            // with the resolved form (their grid's first `TIOCSWINSZ` sees it).
            self.observe_scroller_style();
            // And the person's language and time zone, which a program's view is told.
            self.observe_locale();
            // The light/dark appearance is also app-wide and once; the first
            // window's theme was already chosen from the appearance (`open_window` → `resolve_theme`).
            self.observe_appearance();
            // A quit while the Mac logs out leaves no reminder.
            self.observe_power_off();
            self.observe_wake();
            self.observe_trackpads();

            if let Some(run) = self.ivars().run {
                match run.workload {
                    // One tab: measured from its birth, which was just now.
                    Workload::Load => {
                        let first = self.first_pane().map(|pane| pane.id());
                        self.ivars().measured.set(first);
                        self.arm_deadline(run);
                    }
                    // Two tabs: this one draws first, then goes behind the
                    // measured one ([`AppDelegate::open_measured_tab`]).
                    Workload::Smoke => self.open_measured_after_first_frame(),
                }
            }
        }

        /// After the last window closes the app **stays open**:
        /// macOS's multi-window app convention; the Dock icon and ⌘N open a new
        /// window.
        ///
        /// **In a timed run** `true` and this is a contract: if the smoke recipe
        /// ends before the deadline the report is printed from the `child_exit`
        /// → `terminate:` path (`ShellWake::child_exit`) and the window never
        /// leaves the list on that path; the app must still end with the single closed window.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window(&self, _app: &NSApplication) -> bool {
            self.ivars().run.is_some()
        }

        /// bateri came to the front: what it told the user while it was behind (the terminals
        /// a program on a server opened, [`crate::agent`]) has been seen.
        #[unsafe(method(applicationDidBecomeActive:))]
        fn did_become_active(&self, _notification: &NSNotification) {
            crate::agent::seen();
            // A field of Settings that was listening when bateri went behind listens again.
            Self::hotkey_quiet_later();
            // Over a hotkey window in sight again.
            self.sync_settings_level();
        }

        /// Another application came to the front: the hotkey window, in sight and not pinned,
        /// goes ([`AppDelegate::hotkey_active_lost`]).
        #[unsafe(method(applicationDidResignActive:))]
        fn did_resign_active(&self, _notification: &NSNotification) {
            self.hotkey_active_lost();
            // Nobody listens in a bateri that is behind: its key is the system's again.
            Self::hotkey_quiet_later();
            // A pinned panel stays over the application in front; the Settings window does not.
            self.sync_settings_level();
        }

        /// The Dock icon was clicked. **If there is no window at all** a new
        /// window opens and AppKit's default is skipped; if there is a window
        /// (even minimized) the default stays — AppKit restores the minimized
        /// one, and opening a new one would hide the session the user minimized.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _has_visible_windows: bool) -> bool {
            // No `return`: `define_class!` converts the body's last expression
            // to `Bool`, it does not convert an early `return`'s `bool`.
            //
            // The criterion is only the terminal window list: `has_visible_windows`
            // also counts a non-terminal window like the About panel and an open
            // panel would block the new window (found in code review); the list already
            // covers the minimized ones.
            //
            // **A hotkey window, hidden or not, is no window to come back to**: with only it the
            // click opens a normal window ([`bt_shell_common::hotkey::needs_normal_window`]).
            let default = !self.needs_normal_window();
            if !default {
                self.open_window_or_report(None, Opening::Window);
            }
            default
        }

        /// `bateri://…` was opened (`open`, the browser, another app).
        /// URLs are processed in order, the last one comes to the front.
        ///
        /// **Security invariant: this path only focuses.** Any app can open the
        /// scheme; here not a single byte goes to the shell, no command runs, no
        /// window opens. Arms: `bateri://tab/<id>` and a live pane → its tab to
        /// the front and the keyboard to that pane ([`TerminalWindow::bring_to_front`]);
        /// a recognized but dead id →
        /// only the app to the front; every other form (`block/` included) → nothing.
        ///
        /// On a cold start the list is empty (the URL can arrive before
        /// `applicationDidFinishLaunching:`) and the arm is "dead id"; the first
        /// window opens once by its usual path.
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            for url in urls {
                let Some(text) = url.absoluteString() else {
                    continue;
                };
                let Some(id) = PaneUuid::from_url(&text.to_string()) else {
                    continue;
                };
                match self.pane_by_tab(&id) {
                    Some((window, tab, pane)) => window.bring_to_front(&tab, &pane),
                    None => NSApplication::sharedApplication(self.mtm()).activate(),
                }
            }
        }

        /// ⌘Q, Dock ▸ Quit, logout and restart: should it ask before quitting.
        /// The question is **one** alert for all windows;
        /// `runModal` is synchronous, i.e. the answer returns directly and
        /// `NSTerminateLater` is not needed.
        ///
        /// A timed run passes **on the first line** without touching the process
        /// table: the shell's `exit` arrives here through `child_exit` →
        /// `terminate:` and a headless `runModal` would hang before the guard is set up.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            self.terminate_reply()
        }

        /// AppKit's shutdown path: bateri ▸ Quit (Cmd-Q, `terminate:` from the
        /// menu) and in a timed run the shell that writes `exit` (`child_exit` →
        /// `terminate:`) arrive here; in an interactive session the red button
        /// and `exit` close only that window (`TerminalWindow`'s `windowWillClose:`).
        /// With a running job Cmd-Q asks first (`applicationShouldTerminate:`);
        /// if we arrived here the decision has been made.
        /// The smoke deadline does not come by here, `terminate:` always exits
        /// with 0 and `runDeadline:` must be able to fall red. What is shared is
        /// not the notification but the order: both paths call [`AppDelegate::shutdown`]
        /// and every step to be added to shutdown is added there.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _n: &NSNotification) {
            // The stamp **before** shutdown, for the reason in `runDeadline:`:
            // `shutdown()` can wait up to half a second and if that wait is
            // written into the quiet, the token does not measure what it thinks it measures.
            //
            // The gate is asked **before reading**: `quiet_since` is a clock read
            // (`CACurrentMediaTime`) and in an untimed run this value will be
            // discarded. "Not even a single clock read when the gate is off"
            // holds on the Cmd-Q path too; the `if let` below alone
            // discarded the value but did not prevent the read.
            let quiet = self
                .ivars()
                .run
                .is_some()
                .then(|| self.quiet_since())
                .flatten();
            let teardown = self.shutdown();
            // A smoke run can also end before reaching the deadline: if the shell
            // exits by itself (`BT_RUN_SECONDS` longer than the script's sleep, or
            // a real shell dying at once) `ChildExit` brings it here. Exiting
            // without printing the report would show a run that measured nothing
            // as green with exit 0 to `make smoke` — this was the only way the
            // gate gave a false green.
            if let Some(run) = self.ivars().run {
                self.report_and_exit(run, teardown, quiet);
            }
        }
    }

    unsafe impl NSMenuDelegate for AppDelegate {
        /// Theme ▸ is opening — the delegate is tied only to it (`menu::install`).
        /// The list is built at that moment: a file dropped into `themes/` shows
        /// at the next opening, the directory is not watched for the list. The
        /// checked item is the current setting's `theme`.
        ///
        /// In a timed run and when the home directory cannot be resolved it is
        /// not filled ([`Inputs`]): there is no file for the choice to write.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let Inputs::User {
                config_root: Some(root),
            } = self.inputs()
            else {
                return;
            };
            let embedded = Theme::embedded_groups();
            let user = settings::user_theme_names(&root);
            // The file's theme is the checked one, whatever a preview shows.
            let settings = self.file_settings();
            crate::menu::fill_themes(
                self.mtm(),
                menu,
                &settings.theme,
                &embedded,
                &user,
                &self.keys(),
            );
        }

        /// "Does this menu have a counterpart for this key": no, the theme items
        /// have no shortcut.
        ///
        /// The only reason to define it is cost: if the delegate does not define
        /// it, AppKit fills the menu with `menuNeedsUpdate:` at every Command key
        /// (Cmd-C included) to look for a counterpart — `themes/` would be read
        /// on every key. `objc2-app-kit` does not generate this method (arguments
        /// with pointer returns); the signature is by hand. The two out arguments
        /// (`id *`, `SEL *`) are opaque pointers: `Sel` carries no pointer
        /// encoding and a method that returns `false` never writes to them.
        #[unsafe(method(menuHasKeyEquivalent:forEvent:target:action:))]
        fn menu_has_key_equivalent(
            &self,
            _menu: &NSMenu,
            _event: &NSEvent,
            _target: *mut c_void,
            _action: *mut c_void,
        ) -> bool {
            false
        }
    }

    impl AppDelegate {
        /// KVO: `NSApp.effectiveAppearance` changed — the system's light/dark
        /// appearance ([`AppDelegate::observe_appearance`]). This is the only key
        /// path this class observes, so the path and object are not asked.
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&AnyObject>,
            _context: *mut c_void,
        ) {
            self.apply_appearance();
        }

        /// A watch source gave notice (`notify_settings_changed`, targetless
        /// action): the settings or theme file was saved.
        #[unsafe(method(settingsDidChange:))]
        fn settings_did_change(&self, _sender: Option<&AnyObject>) {
            self.reload_settings();
        }

        /// macOS's accessibility display settings changed; the sender is
        /// `NSWorkspace`'s **own** notification center ([`AppDelegate::observe_reduce_motion`]).
        ///
        /// The notification is not specific to Reduce Motion — contrast,
        /// transparency and color differentiation come from here too. There is
        /// no need to tell them apart: the path below rereads the value and if
        /// it did not change the call going to the link is a no-op anyway
        /// (`Motion::set_reduce`).
        #[unsafe(method(accessibilityDisplayDidChange:))]
        fn accessibility_display_did_change(&self, _note: Option<&AnyObject>) {
            // audit: this path does not **structurally** guarantee the main
            // thread — the `NSNotificationCenter` observer fires synchronously on
            // the posting thread and `NSWorkspace`'s center does not make this a
            // contract (an `/audit` finding). The work underneath assumes the main
            // thread: `settings`'s `RefCell` and the link's `Cell<Motion>`. So
            // the claim stands in the code — if wrong, the symptom is a panic that
            // blows up here, not a silent data race.
            let _mtm = MainThreadMarker::new()
                .expect("accessibility notification expected on the main thread");
            self.apply_reduce_motion();
            // The settings window's motion rows look at the system's answer
            // (`settings_window::motion_override`): if open it must refresh too,
            // otherwise Reduce Motion turned on from the system would not look like it overrides the rows.
            self.refresh_settings_window();
        }

        /// macOS's "Show scroll bars" changed — or its automatic choice did,
        /// a mouse plugged in or out; the sender is the **default** centre
        /// ([`AppDelegate::observe_scroller_style`]). The path rereads the
        /// preference and does nothing if the resolved form stayed the same.
        ///
        /// The centre delivers on the posting thread and Apple documents no
        /// thread for this notification, while the work underneath wants the
        /// main one (the settings' `RefCell`, the panes' geometry). Off the
        /// main thread the change **hops** there rather than being refused —
        /// a panic here could not unwind out of an Objective-C method and
        /// would abort every window.
        #[unsafe(method(preferredScrollerStyleDidChange:))]
        fn preferred_scroller_style_did_change(&self, _note: Option<&AnyObject>) {
            if MainThreadMarker::new().is_some() {
                self.scroller_style_changed();
                return;
            }
            DispatchQueue::main().exec_async(|| {
                if let Some(mtm) = MainThreadMarker::new()
                    && let Some(app) = delegate(mtm)
                {
                    app.scroller_style_changed();
                }
            });
        }

        /// The person's language or time zone changed; the sender is the **default** centre
        /// ([`AppDelegate::observe_locale`]). Every pane with a view is told, which tells the
        /// view in its `context`. Hops to the main queue when the centre posted from another
        /// thread, as the scroll bar's notification does.
        #[unsafe(method(localeDidChange:))]
        fn locale_did_change(&self, _note: Option<&AnyObject>) {
            if MainThreadMarker::new().is_some() {
                self.apply_locale();
                return;
            }
            DispatchQueue::main().exec_async(|| {
                if let Some(mtm) = MainThreadMarker::new()
                    && let Some(app) = delegate(mtm)
                {
                    app.apply_locale();
                }
            });
        }

        /// bateri ▸ Quit and End Programs (⌥⌘Q, only under `keep_running =
        /// "quit"`): today's quit — its question, the programs end, no reminder.
        #[unsafe(method(quitAndEndPrograms:))]
        fn quit_and_end_programs(&self, _sender: Option<&AnyObject>) {
            self.ivars().end_programs.set(true);
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        /// The Mac is logging out, restarting or shutting down; the sender is
        /// `NSWorkspace`'s own notification center
        /// ([`AppDelegate::observe_power_off`]).
        #[unsafe(method(workspaceWillPowerOff:))]
        fn workspace_will_power_off(&self, _note: Option<&AnyObject>) {
            self.ivars().powering_off.set(true);
        }

        /// The Mac woke up; the sender is `NSWorkspace`'s own notification
        /// center ([`AppDelegate::observe_wake`]). The terminals a server keeps
        /// ask whether their connection survived the sleep, and the ones
        /// waiting for their pause try now. Hops to a channel and no further —
        /// the service answers on its own thread, and a pane that changes look
        /// is told on the main queue ([`crate::hold_service`]).
        #[unsafe(method(workspaceDidWake:))]
        fn workspace_did_wake(&self, _note: Option<&AnyObject>) {
            crate::hold_service::wake();
            // Trackpads that were plugged in or taken out while the Mac slept are not told of.
            if let Some((trackpads, _)) = self.ivars().trackpads.get() {
                trackpads.changed();
            }
        }

        /// Shell ▸ New Window (⌘N): a new window in the active window's
        /// directory and with its point-size delta. Here, not
        /// in the window: it must work when there is no window too.
        #[unsafe(method(newWindow:))]
        fn new_window(&self, _sender: Option<&AnyObject>) {
            self.open_from_key_window(Opening::Window);
        }

        /// Shell ▸ Close Tab (⌘W) while a non-terminal window is key (the About
        /// panel): the responder chain brings it here and that window closes by
        /// AppKit's own path. In a terminal window the window's delegate
        /// answers the action first (`TerminalWindow`'s `closeTab:`) — so that
        /// once the menu is separated from `performClose:` ⌘W does not silently
        /// die in panels (found in code review).
        #[unsafe(method(closeTab:))]
        fn close_tab(&self, _sender: Option<&AnyObject>) {
            if let Some(key) = NSApplication::sharedApplication(self.mtm()).keyWindow() {
                key.performClose(None);
            }
        }

        /// The title of ⌘W while a non-terminal window is key: so the "Close"
        /// that a split tab left behind (`TerminalWindow`'s
        /// `validateMenuItem:`) does not stay in the panel. **An
        /// unknown item is `true`** — the behavior before it was defined.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            if item.action() == Some(sel!(closeTab:)) {
                item.setTitle(&NSString::from_str(window::close_title(1)));
            }

            // Shell ▸ Set Up bateri on “{host}”: the key pane's server, usable while the next
            // connection would not set it up (and that is known), whether or not bateri's files
            // are there: Remove's own rule is not this one; locally grey.
            if item.action() == Some(sel!(setUpOnHost:)) {
                let state = self.key_tab().and_then(|tab| {
                    tab.focused_pane()
                        .set_up_state(&|host| self.settings().integration_for(host))
                });
                let model = crate::menu::set_up_menu(
                    state
                        .as_ref()
                        .map(|(host, grey)| (host.as_str(), *grey)),
                );
                item.setTitle(&NSString::from_str(&model.title));
                model.enabled
            } else if item.action() == Some(sel!(removeFromHost:)) {
                // Shell ▸ Remove bateri from “{host}”: the key pane's server, usable when this
                // Mac put bateri on it; locally grey.
                let state = self
                    .key_tab()
                    .and_then(|tab| tab.focused_pane().removal_state());
                let model = crate::menu::removal_menu(
                    state
                        .as_ref()
                        .map(|(host, touched)| (host.as_str(), *touched)),
                );
                item.setTitle(&NSString::from_str(&model.title));
                model.enabled
            } else if let Some(details) = [
                (sel!(tabDetailsOff:), TabDetails::Off),
                (sel!(tabDetailsSmart:), TabDetails::Smart),
                (sel!(tabDetailsAlways:), TabDetails::Always),
            ]
            .into_iter()
            .find_map(|(action, details)| (item.action() == Some(action)).then_some(details))
            {
                // Tab Details ▸: the checked one is the setting's; grey with no file to write,
                // as Tabs ▸ is.
                item.setState(if self.settings().tab_details == details {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                matches!(
                    self.inputs(),
                    Inputs::User {
                        config_root: Some(_)
                    }
                )
            } else if let Some(place) = [
                (sel!(tabsAtTop:), TabPosition::Top),
                (sel!(tabsAtSide:), TabPosition::Side),
            ]
            .into_iter()
            .find_map(|(action, place)| (item.action() == Some(action)).then_some(place))
            {
                // View ▸ Tabs ▸: the checked place is the setting's. With no file for the
                // choice to write (a timed run, no home directory) the items are grey, as
                // Theme ▸ is left empty there.
                item.setState(if self.settings().tab_position == place {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                matches!(
                    self.inputs(),
                    Inputs::User {
                        config_root: Some(_)
                    }
                )
            } else if item.action() == Some(sel!(openAllBackground:)) {
                // Shell ▸ Open All in New Tab: the pane that has the keyboard is on a server
                // kablo keeps terminals on, and some of them run with no pane showing them.
                self.key_server_background()
                    .is_some_and(|(_, waiting)| waiting > 0)
            } else if item.action() == Some(sel!(installProgramsHere:))
                || item.action() == Some(sel!(programsNotHere:))
            {
                // Shell ▸ Install Programs Here, Don't Install Programs Here: the card a new
                // server asks with is up over a pane of the tab the key window shows, and asks
                // (Install wants a box checked).
                let install = item.action() == Some(sel!(installProgramsHere:));
                let asking = self
                    .key_tab()
                    .and_then(|tab| crate::apps_card::asking_in(&tab, install));
                if install {
                    // ⌘Return is the answer of whatever card is up: a notice's has its own name.
                    let answer = asking
                        .as_deref()
                        .and_then(crate::apps_card::notice::answer_of)
                        .unwrap_or("Install Programs Here");
                    item.setTitle(&NSString::from_str(answer));
                }
                asking.is_some()
            } else if item.action() == Some(sel!(openSettingsFile:))
                || item.action() == Some(sel!(openThemesFolder:))
            {
                // They open files of the user's world: nothing to open in a timed run or
                // without a home directory.
                matches!(
                    self.inputs(),
                    Inputs::User {
                        config_root: Some(_)
                    }
                )
            } else if item.action() == Some(sel!(newGroup:))
                || item.action() == Some(sel!(newUngroupedTab:))
            {
                self.key_window().is_some()
            } else if item.action() == Some(sel!(toggleCommandPalette:))
                || item.action() == Some(sel!(goToTab:))
                || item.action() == Some(sel!(goToFolder:))
                || item.action() == Some(sel!(jumpToCommand:))
                || item.action() == Some(sel!(showCommandHistory:))
                || item.action() == Some(sel!(showThemes:))
            {
                // Grey without a terminal window to open it over, and while a question is up
                // on it; open, the same item takes it down (⇧⌘P) or moves it one row on (⌘P,
                // ⌘O).
                self.key_window().is_some_and(|window| {
                    window.root().palette().is_some() || window.palette_may_open()
                })
            } else if item.action() == Some(sel!(quitAndEndPrograms:)) {
                // Hidden but for `keep_running = "quit"`, and a hidden item is not validated:
                // the copy that carries a second key for it is hidden always and would run it.
                crate::menu::shows_end_programs(self.settings().keep_running)
            } else if item.action() == Some(sel!(mergeWindows:)) {
                // Merging needs a second normal window to take tabs from.
                self.can_merge_windows()
            } else if item.action() == Some(sel!(pinHotkeyWindow:)) {
                // Window ▸ Pin Hotkey Window: checked while pinned, and checked and grey while
                // `hide_on_click_away = false` has already said the same for good.
                self.validate_pin_item(item)
            } else if item.action() == Some(sel!(undoMove:)) {
                // Edit ▸ Undo Move: or Undo of a browser that has the keyboard, which is the
                // content's (the item is its Undo and the engine's to run).
                let in_browser = self
                    .key_window()
                    .is_some_and(|window| crate::native_page::keyboard_in_browser(window.ns_window()));
                let ready = !in_browser && self.undo_ready();
                item.setTitle(&NSString::from_str(if ready { "Undo Move" } else { "Undo" }));
                ready || in_browser
            } else {
                true
            }
        }

        /// View ▸ Command Palette… (⇧⌘P): the key window's palette opens, or closes.
        #[unsafe(method(toggleCommandPalette:))]
        fn toggle_command_palette(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.toggle_palette();
            }
        }

        /// Window ▸ Go to Tab… (⌘P): the key window's palette opens on the tabs, the one before
        /// the tab on screen highlighted; open on the tabs already, the highlight goes one on
        /// (⌘P ⏎ is back to the tab before, ⌘P P ⏎ the one before that); open elsewhere, it
        /// comes to the tabs.
        #[unsafe(method(goToTab:))]
        fn go_to_tab(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.go_to_tab();
            }
        }

        /// Edit ▸ Command History…: the key window's palette opens on the commands the panes
        /// ran, ⏎ writing the line; open elsewhere, it comes to them.
        #[unsafe(method(showCommandHistory:))]
        fn show_command_history(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.show_command_history();
            }
        }

        /// View ▸ Themes…: the key window's palette opens on the themes; open elsewhere, it
        /// comes to them.
        #[unsafe(method(showThemes:))]
        fn show_themes(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.show_themes();
            }
        }

        /// Window ▸ Jump to Command…: the key window's palette opens on the command history, ⏎
        /// going to a command's output; open on it already, the highlight goes one on.
        #[unsafe(method(jumpToCommand:))]
        fn jump_to_command(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.jump_to_command();
            }
        }

        /// Shell ▸ Go to Folder… (⌘O): the key window's palette opens on the folders; open on
        /// them already, the highlight goes one on; open elsewhere, it comes to the folders.
        #[unsafe(method(goToFolder:))]
        fn go_to_folder(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                window.go_to_folder();
            }
        }

        /// Edit ▸ Undo Move (⌘Z): the last move of panes between tabs and
        /// windows goes back ([`AppDelegate::undo_move`]).
        #[unsafe(method(undoMove:))]
        fn undo_move_action(&self, _sender: Option<&AnyObject>) {
            // The keyboard in a browser: Undo is the browser's, not the panes'.
            if self
                .key_window()
                .is_some_and(|window| crate::native_page::undo_in_browser(window.ns_window()))
            {
                return;
            }
            self.undo_move();
        }

        /// Shell ▸ New Tab (⌘T): a new tab in the active window, right of the
        /// selected one; a new window if there is no window. If the active tab
        /// is remote the new tab is born with the same ssh/mosh command
        /// ([`initial_line`]).
        #[unsafe(method(newTab:))]
        fn new_tab(&self, _sender: Option<&AnyObject>) {
            self.open_from_key_window(Opening::Tab);
        }

        /// Shell ▸ New Group (⇧⌘N): a new tab in a group of its own, named for the folder the tab
        /// on screen stands in, after the other groups.
        #[unsafe(method(newGroup:))]
        fn new_group(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                self.new_group_in(&window);
            }
        }

        /// Shell ▸ New Ungrouped Tab: a new tab among the ungrouped ones, after the last of them.
        #[unsafe(method(newUngroupedTab:))]
        fn new_ungrouped_tab(&self, _sender: Option<&AnyObject>) {
            if let Some(window) = self.key_window() {
                self.new_tab_seated(window.id(), Seat::Loose);
            }
        }

        /// Window ▸ Merge All Windows: every other window's tabs join the key
        /// window's, at its end; the emptied windows close without ending a
        /// shell. Here, not in the window: it reaches all of them.
        #[unsafe(method(mergeWindows:))]
        fn merge_windows(&self, _sender: Option<&AnyObject>) {
            self.merge_all_windows();
        }

        /// Window ▸ Show Hotkey Window: the same entry the shortcut and `bateri hotkey show` go
        /// through ([`AppDelegate::toggle_hotkey`]); in sight and key already, nothing.
        #[unsafe(method(showHotkeyWindow:))]
        fn show_hotkey_window_action(&self, _sender: Option<&AnyObject>) {
            self.toggle_hotkey(bt_shell_common::hotkey::Verb::Show);
        }

        /// Window ▸ Pin Hotkey Window: the hotkey window stays in sight when the focus leaves it,
        /// or goes again ([`AppDelegate::toggle_hotkey_pin`]).
        #[unsafe(method(pinHotkeyWindow:))]
        fn pin_hotkey_window(&self, _sender: Option<&AnyObject>) {
            self.toggle_hotkey_pin();
        }

        /// Shell ▸ New Local Tab (⌥⌘T): **always** a local tab, even from a
        /// remote tab — ⌘T's escape route; in a local tab the same
        /// as ⌘T.
        #[unsafe(method(newLocalTab:))]
        fn new_local_tab(&self, _sender: Option<&AnyObject>) {
            self.open_from_key_window(Opening::LocalTab);
        }

        /// bateri ▸ Settings… (Cmd-,), from the targetless menu item (`menu`):
        /// opens the settings window or brings it to the front.
        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            self.show_settings_window();
        }

        /// bateri ▸ Open settings.toml: the settings window's button of the same name, from the
        /// menu (and so from the palette).
        #[unsafe(method(openSettingsFile:))]
        fn open_settings_file(&self, _sender: Option<&AnyObject>) {
            self.edit_settings();
        }

        /// View ▸ Theme ▸ Open Themes Folder: `themes/` in Finder, made if it is not there yet.
        #[unsafe(method(openThemesFolder:))]
        fn open_themes_folder(&self, _sender: Option<&AnyObject>) {
            self.show_themes_folder();
        }

        /// View ▸ Theme ▸ {name}: the item's title is the theme's name
        /// (`menu::fill_themes`).
        #[unsafe(method(selectTheme:))]
        fn select_theme(&self, sender: Option<&AnyObject>) {
            let Some(item) = sender.and_then(|sender| sender.downcast_ref::<NSMenuItem>()) else {
                return;
            };
            if let Some(name) = crate::menu::theme_of_item(item) {
                self.save_theme(&name);
            }
        }

        /// Shell ▸ Mark “{host}” as ▸ {mark}: the item's `tag` is
        /// the mark ([`crate::menu::mark_of_tag`]), the host is the active tab's
        /// remote host or its database client's server
        /// ([`AppDelegate::key_mark_target`]). The menu only **writes** — the
        /// path that reads the file applies ([`AppDelegate::save_edit`], the
        /// Theme ▸ precedent); nothing is written to an unparseable file, the
        /// diagnostic goes to the write slot. A no-op if the tab has no such
        /// host any more.
        #[unsafe(method(markHost:))]
        fn mark_host(&self, sender: Option<&AnyObject>) {
            let Some(mark) = sender
                .and_then(|sender| sender.downcast_ref::<NSMenuItem>())
                .and_then(|item| crate::menu::mark_of_tag(item.tag()))
            else {
                return;
            };
            if let Some((host, _, subject)) = self.key_mark_target() {
                self.save_edit(&SettingsEdit::RemoteHostMark {
                    host,
                    mark,
                    subject,
                });
            }
        }

        /// Shell ▸ Set Up bateri on “{host}”: the key pane's server is asked about
        /// (`TerminalPane::set_up_bateri_on_host`), and the answer goes to
        /// [`Self::set_up_host`].
        #[unsafe(method(setUpOnHost:))]
        fn set_up_on_host(&self, _sender: Option<&AnyObject>) {
            if let Some(tab) = self.key_tab() {
                tab.focused_pane()
                    .set_up_bateri_on_host(&|host| self.settings().integration_for(host));
            }
        }

        /// Shell ▸ Remove bateri from “{host}”: the key pane's server is cleaned of everything
        /// bateri put on it, after a question (`TerminalPane::remove_bateri_from_host`).
        #[unsafe(method(removeFromHost:))]
        fn remove_from_host(&self, _sender: Option<&AnyObject>) {
            if let Some(tab) = self.key_tab() {
                tab.focused_pane().remove_bateri_from_host();
            }
        }

        /// Shell ▸ Open All in New Tab: the terminals the server of the pane with the keyboard
        /// keeps and no pane shows, together in a new tab of the key window.
        #[unsafe(method(openAllBackground:))]
        fn open_all_background_item(&self, _sender: Option<&AnyObject>) {
            if let Some((host, _)) = self.key_server_background()
                && let Some(window) = self.key_window()
            {
                self.open_all_background(&window, &host);
            }
        }

        /// Shell ▸ Install Programs Here (⌘Return): the card's Install.
        #[unsafe(method(installProgramsHere:))]
        fn install_programs_here(&self, _sender: Option<&AnyObject>) {
            if let Some(tab) = self.key_tab()
                && let Some(account) = crate::apps_card::asking_in(&tab, true)
            {
                crate::apps_card::chosen(self.mtm(), &account, crate::apps_card::Act::Install);
            }
        }

        /// Shell ▸ Don't Install Programs Here (⌘Escape): the card's Not Here.
        #[unsafe(method(programsNotHere:))]
        fn programs_not_here(&self, _sender: Option<&AnyObject>) {
            if let Some(tab) = self.key_tab()
                && let Some(account) = crate::apps_card::asking_in(&tab, false)
            {
                crate::apps_card::chosen(self.mtm(), &account, crate::apps_card::Act::NotHere);
            }
        }

        /// View ▸ Theme ▸ Match System.
        #[unsafe(method(matchSystemTheme:))]
        fn match_system_theme(&self, _sender: Option<&AnyObject>) {
            self.save_theme(SYSTEM_THEME);
        }

        /// View ▸ Tab Details ▸ Off: a row of the side column is its name.
        #[unsafe(method(tabDetailsOff:))]
        fn tab_details_off(&self, _sender: Option<&AnyObject>) {
            self.save_edit(&SettingsEdit::TabDetails(TabDetails::Off));
        }

        /// View ▸ Tab Details ▸ Smart: details in Activity only.
        #[unsafe(method(tabDetailsSmart:))]
        fn tab_details_smart(&self, _sender: Option<&AnyObject>) {
            self.save_edit(&SettingsEdit::TabDetails(TabDetails::Smart));
        }

        /// View ▸ Tab Details ▸ Always: details in every row with a program to speak of.
        #[unsafe(method(tabDetailsAlways:))]
        fn tab_details_always(&self, _sender: Option<&AnyObject>) {
            self.save_edit(&SettingsEdit::TabDetails(TabDetails::Always));
        }

        /// View ▸ Tabs ▸ Top: the tabs in the title row of every window.
        #[unsafe(method(tabsAtTop:))]
        fn show_tabs_at_top(&self, _sender: Option<&AnyObject>) {
            self.save_edit(&SettingsEdit::TabPosition(TabPosition::Top));
        }

        /// View ▸ Tabs ▸ Side: the tabs in a column down the left edge of every window.
        #[unsafe(method(tabsAtSide:))]
        fn show_tabs_at_side(&self, _sender: Option<&AnyObject>) {
            self.save_edit(&SettingsEdit::TabPosition(TabPosition::Side));
        }

        #[unsafe(method(runDeadline:))]
        fn run_deadline(&self, _arg: Option<&AnyObject>) {
            // The quiet stamp is read **before** shutdown and the order is
            // deliberate: `shutdown()` waits at most `SHUTDOWN_GRACE` (half a
            // second) and in a quarter of the measurement runs it really
            // waits (`teardown=abandoned`). Had it been read after, `quiet=`
            // would be "last frame → end of shutdown" instead of "last frame →
            // deadline" and the shutdown's variability would mix into the gate's
            // floor ([`QUIET_FLOOR`] stands at half of the measured distribution;
            // a half-second shutdown wait alone would eat that margin).
            let quiet = self.quiet_since();
            let teardown = self.shutdown();
            // The timer was set up only while `run` is filled; the `if let` here
            // is not a branch but the reading of that invariant. It is not an
            // `expect`, because this is the report path and a panic at shutdown would swallow the report itself.
            if let Some(run) = self.ivars().run {
                self.report_and_exit(run, teardown, quiet);
            }
        }
    }
);

/// Counters of the smoke **gate** — not the whole line, only as much as
/// [`verdict`] sees.
///
/// A struct, because they are all numbers: if passed positionally, when
/// `cells` and `glyphs` swapped places **it would compile** and since the test
/// uses the same order the two would be wrong together (a code review finding).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counters {
    /// Frames the GPU finished without error.
    frames: u64,
    /// Content frames **decided to be drawn**: the operand of the zero-idle-frame
    /// gate ([`IDLE_FRAME_LIMIT`]). It does not replace `frames`, it comes beside
    /// it — the two answer separate questions and the token prints both.
    content: u64,
    /// Background cells the sink produced in the last frame (cursor excluded).
    cells: usize,
    /// Glyphs drawn in the last frame.
    glyphs: usize,
    /// Underlines / strikeouts drawn in the last frame.
    rules: usize,
    /// Frames drawn because of an unsettled **cursor** animation — not the twin
    /// of `slide` but its complement: only the offset raises the other, only
    /// the cursor raises this and both can rise in one frame.
    ///
    /// `content`'s sibling and in the **opposite direction** at the gate:
    /// `content` has an upper bound, this has a **lower** bound (`> 0`). The
    /// smoke recipe contains a cursor movement (`bt_core::smoke_shell`), so zero
    /// means "the animation never ran" — just as `cells=0` means "no shell output".
    ///
    /// **The hidden tie, now by name:** this requirement depends on the
    /// hermetic run's cursor style being **animated** and that style comes from
    /// `bt_core::Settings::default().cursor_motion`, i.e. from the defaults'
    /// single owner (a timed run does not read the settings file,
    /// [`Inputs::Hermetic`]). If the default one day becomes `CursorMotion::Snap`
    /// this gate silently falls — that change must either pin the hermetic
    /// run's style explicitly in the run or will find this sentence facing it.
    ///
    /// **It does not count blink**: the cursor's blinking lives
    /// outside `bt_gpu::motion`, i.e. `cursor_settled()` never sees it and this
    /// counter does not rise. A blink frame has **no CPU witness at all** —
    /// `requests=` does not rise (`Waker::resume` does not touch the counter),
    /// nor `content=` (that is the design's purpose). The token was
    /// **deliberately not added** (the `cpu_elenen=` precedent, below): since
    /// the default is off it would print zero in every observable run and a
    /// token is not deleted, it is added. No tier of the gate sees a broken
    /// blink; **the protection is not a token but the default itself** and this is written in the set's `teslim.md`.
    motion: u64,
    /// Frames drawn because of an unsettled **slide** (the content's offset).
    ///
    /// `motion`'s sibling and **not in the gate**: the recipe's cursor movement
    /// is guaranteed (`bt_core::smoke_shell`) but whether the slide will be
    /// born there was not measured and an unmeasured number is not written into
    /// the gate. It is in the line for diagnosis: in a red run, read together
    /// with `motion`, it tells which animator did not settle.
    ///
    /// The two are not added up to **give** the drawn frame: both can rise in
    /// the same frame.
    slide: u64,
}

/// The animation's state at the deadline — the gate's half that **needs no measurement**.
///
/// Not a `bool` and the reason is the call site: [`verdict`] already takes
/// five numbers and a bare `true` would not say which question it answered.
/// Not [`Counters`] either, because this is not a number but a **state**: an
/// unsettled animation turns the run red, its existence matters, not its count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionState {
    Settled,
    Unsettled,
}

/// The smoke run's background tab as it left the screen
/// ([`AppDelegate::open_measured_tab`]) — the baseline [`Background`] is
/// counted from.
#[derive(Clone, Copy, Debug)]
struct Hidden {
    /// Its pane (the recipe's tab has one).
    pane: u64,
    /// Its link's main-thread frames then ([`drawn_frames`]).
    frames: u64,
    /// Its link's damage notices then ([`DisplayLink::requests`]).
    wakes: u64,
}

/// What the smoke run's background tab did while hidden, from the moment it
/// left the screen to the deadline — the `back=` and `back_wakes=` tokens.
///
/// **Two numbers, two gates, and neither means anything alone:** `frames`
/// must be zero (a hidden tab draws nothing), `wakes` must not be — without
/// a damage notice arriving while it was hidden, a zero would only say that
/// nothing asked it to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Background {
    /// Content, motion and slide frames — the **main-thread** counters, decided
    /// frames. Not the GPU's finished `frames`: a frame legitimately in flight
    /// as the tab hid finishes afterwards and would read as a hidden frame.
    frames: u64,
    /// Damage notices ([`bt_gpu::Waker::wake`]'s count, which rises before the
    /// visibility gate) — of **any** source: output, a resize's request.
    /// Each is a request a visible tab would have drawn; the one the recipe
    /// guarantees is its second print, and it counts only if it lands after
    /// the baseline, taken once the measured tab is born — a print that
    /// lands earlier makes a false **red**, never a false green.
    wakes: u64,
}

/// A link's main-thread frame counters summed: content, motion and slide —
/// the frames it **decided** to draw ([`Background::frames`]). A frame both
/// animators kept alive counts twice; the gate asks only whether it is zero.
fn drawn_frames(link: &DisplayLink) -> u64 {
    link.content_frames() + link.motion_frames() + link.slide_frames()
}

/// The teardown the report gets ([`AppDelegate::shutdown`]), from every
/// pane's `(id, result)`: the `measured` pane's (the first pane's when there
/// is none) — unless a pane's panicked, and then the first such: a panic must
/// not pass the gate because it happened in the smoke run's background tab,
/// which is not measured.
fn reported_teardown(
    results: &[(u64, Option<Teardown>)],
    measured: Option<u64>,
) -> Option<Teardown> {
    let teardowns = || results.iter().map(|(_, teardown)| *teardown);
    teardowns()
        .find(|teardown| panic_site(*teardown).is_some())
        .or_else(|| match measured {
            Some(measured) => results
                .iter()
                .find(|(pane, _)| *pane == measured)
                .map(|(_, teardown)| *teardown),
            None => teardowns().next(),
        })
        .flatten()
}

/// Where a teardown panicked; `None` if it did not. The gate's
/// [`Verdict::ShutdownPanicked`] and the choice of which pane's teardown the
/// report gets ([`AppDelegate::shutdown`]) read the same answer.
fn panic_site(teardown: Option<Teardown>) -> Option<&'static str> {
    match teardown {
        Some(Teardown::ReaderPanicked) => Some("reader thread"),
        Some(Teardown::Panicked) => Some("teardown thread"),
        _ => None,
    }
}

/// The measurement ledger's summary at shutdown: read from the ring, not yet formatted.
///
/// The counter half (`samples`, `dropped`, `discarded`) is read **before** p95, because
/// [`bt_gpu::Samples::p95_and_worst`] consumes itself — the order is forced by
/// the type, not by the comment.
///
/// # The honest limits of the measurement
///
/// The field docs below state the **scope** limit that falls to their own field.
/// The GPU column is not stable enough to be a floor.
///
struct Measured {
    /// From `main()`'s first line to the first **completed** frame. `None` → no
    /// frame finished; the limit of the two ends is in [`bt_gpu::Stats::startup`].
    startup: Option<Duration>,
    /// The length of the CPU columns. A single number, because the two CPU
    /// columns are written together (`Stats::record_cpu`) and their alignment is bound in the type.
    cpu_samples: usize,
    /// Samples that did not fit the ring and dropped — the highest of the three columns.
    ///
    /// Its rule and rationale are beside the ring ([`bt_gpu::Samples::dropped`]);
    /// here it is only applied, and from the **snapshots in hand**: a fresh
    /// read would not take `samples=` and `dropped=` from the same instant.
    dropped: u64,
    /// The GPU column's length — **can be shorter** than the CPU's.
    gpu_samples: usize,
    /// Frames that could not be written at all because of Metal's zero/NaN
    /// stamp. Without this number an empty GPU column could not be told apart
    /// from "the hardware gives no stamp" and "no frame was drawn".
    gpu_rejected: u64,
    cpu_frame: Option<(Duration, Duration)>,
    cpu_encode: Option<(Duration, Duration)>,
    gpu: Option<(Duration, Duration)>,
    /// The adapter gives GPU timestamps (wgpu's `TIMESTAMP_QUERY`);
    /// `false` → the GPU column's tokens say `unsupported` — the
    /// keys stay (a token is never deleted), the value names the absence.
    gpu_supported: bool,
}

impl Measured {
    /// Reads the ledger. Runs once, at teardown.
    ///
    /// `link.stop()` has already been called, but **not every ring is quiescent**:
    /// this thread writes the two CPU columns (so those are quiescent), while
    /// Metal's completion thread writes the GPU column and a frame still in
    /// flight can land while the report is being read. The result is a one-sample
    /// drift: `frames` and `gpu_samples + gpu_discarded` can therefore differ by
    /// up to one. The `samples=` token makes this visible; whoever interprets the
    /// number must not expect equality.
    fn read(stats: &Stats, gpu_supported: bool) -> Self {
        let cpu_frame = stats.cpu_frame();
        let cpu_encode = stats.cpu_encode();
        let gpu = stats.gpu();
        Self {
            startup: stats.startup(),
            cpu_samples: cpu_frame.nanos.len(),
            dropped: cpu_frame.dropped.max(cpu_encode.dropped).max(gpu.dropped),
            gpu_samples: gpu.nanos.len(),
            gpu_rejected: gpu.rejected,
            cpu_frame: cpu_frame.p95_and_worst(),
            cpu_encode: cpu_encode.p95_and_worst(),
            gpu: gpu.p95_and_worst(),
            gpu_supported,
        }
    }
}

/// The **whole** input of the success line.
///
/// The function that builds the line had to be pure: so it can be tested
/// without a real window and display link. Had it been passed as six separate
/// arguments, it would repeat, one layer up, the mistake `Counters` avoided.
struct Report {
    counters: Counters,
    /// Used/total slots of the atlas's **mask** plane. A counter, **not** a
    /// gate.
    atlas: (usize, usize),
    /// Used/total slots of the atlas's **colour** plane; the reason for having a
    /// second token (`slots2=`) is in the doc of `Atlas::color_occupancy`.
    /// The token was **added, not deleted**: `slots=` stays and its meaning is unchanged.
    color_atlas: (usize, usize),
    workload: Workload,
    /// Frames requested over the run — not drawn ones.
    requests: u64,
    /// Time between the last drawn frame and the deadline; `None` → no frame
    /// was drawn (`quiet=none`). **Gate** ([`QUIET_FLOOR`]): in the smoke load,
    /// both a value below the floor and `None` are red.
    quiet: Option<Duration>,
    /// Outcome of the teardown; `None` → the session was never born.
    teardown: Option<Teardown>,
    /// Measurement ledger; `None` → the gate was closed (`BT_FRAME_STATS` not given).
    measured: Option<Measured>,
    /// The smoke run's background tab while hidden; `None` → there was none
    /// (the measurement load's single tab, or a measured tab that never
    /// opened). **Gate** in the smoke load ([`Verdict::BackgroundUnwoken`],
    /// [`Verdict::BackgroundDrew`]).
    background: Option<Background>,
}

impl Report {
    /// The success line — **pure**, i.e. testable without a real window.
    ///
    /// Token contract: **never deleted, only added.** The old five (`frames`,
    /// `cells`, `glyphs`, `rules`, `slots`) plus `load` and `pipeline=ok` stay in
    /// place; the new ones go in between.
    ///
    /// **Language rule, in one place:** the *keys* are English; the contract is
    /// still "never delete a token, only add". The keys were renamed once, from
    /// Turkish to English (2026-10-01). The *values* are English too, because what
    /// reads them is not a diagnostic text but a `match` arm or a CI grep
    /// (`load=smoke|load` and `pipeline=ok` had set this pattern before this line
    /// existed). The only place still in Turkish is **diagnostic text**: stderr lines and `assert!` messages.
    ///
    /// The line is printed **explicitly** (a `println!` in `report_and_exit`);
    /// no path is left to a buffer that would be flushed in `Drop` —
    /// `process::exit` runs no `Drop`, and the guard's `_exit(70)` skips even
    /// atexit.
    fn token_line(&self) -> String {
        let Counters {
            frames,
            content,
            cells,
            glyphs,
            rules,
            motion,
            slide,
        } = self.counters;
        let (used, total) = self.atlas;
        let (color_used, color_total) = self.color_atlas;
        // `profile=` is printed even with the gate closed: `make smoke` runs
        // **debug**, measurement demands **release**, and mistaking a debug number
        // for a floor becomes impossible only if the line itself states its profile.
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        // The `content`/`motion`/`slide`/`quiet` quartet sits next to `requests=`:
        // all of them are frame **accounting** and whoever reads the line wants
        // them together. `slide` sits next to `motion`, because both answer the
        // same question for two animators. The first four counters must stay in
        // place (`smoke_counts_unchanged`).
        let mut line = format!(
            "frames={frames} cells={cells} glyphs={glyphs} rules={rules} \
slots={used}/{total} slots2={color_used}/{color_total} load={workload} \
requests={requests} content={content} \
motion={motion} slide={slide} quiet={quiet} teardown={teardown} \
profile={profile}",
            workload = self.workload.token(),
            requests = self.requests,
            // **Not `quiet=0`:** zero would mean "frames were flowing at the
            // deadline" and would be confused with a run where no frame was drawn
            // — the same rule as `samples=off`: the absence's own word instead of
            // an invented number.
            quiet = self.quiet.map_or_else(|| "none".to_owned(), ms),
            teardown = teardown_token(self.teardown),
        );
        match &self.measured {
            // The gate was closed. **Not `samples=0`:** zero would look the same as
            // "the gate was open but no samples were collected", and that is exactly
            // the blindness this closes. The measurement tokens are not
            // printed at all either; the contract allows reading a token's absence,
            // not a false value.
            None => line.push_str(" samples=off"),
            Some(m) => {
                // `write!` cannot return an error on a `String`; `let _` makes that
                // visible and leaves no `unwrap` in the report path.
                let _ = write!(
                    line,
                    " samples={} dropped={} gpu_samples={} gpu_discarded={} floor={MIN_SAMPLES}",
                    m.cpu_samples, m.dropped, m.gpu_samples, m.gpu_rejected
                );
                push_span(&mut line, "cpu_frame", m.cpu_frame);
                push_span(&mut line, "cpu_encode", m.cpu_encode);
                if m.gpu_supported {
                    push_span(&mut line, "gpu", m.gpu);
                } else {
                    line.push_str(" gpu_p95=unsupported gpu_max=unsupported");
                }
                // Startup is a single number, not a distribution: it happens once per run.
                let _ = match m.startup {
                    Some(startup) => write!(line, " startup={}", ms(startup)),
                    None => write!(line, " startup=none"),
                };
            }
        }
        // The background tab's pair, last before `pipeline=ok`, so the line's
        // start and the `slots=`/`slots2=` neighbours stay where they were.
        // Without a background tab both say `none` — the `quiet=none` rule:
        // `back=0` would read as "it stayed dark", which nothing measured.
        let _ = match self.background {
            Some(Background { frames, wakes }) => {
                write!(line, " back={frames} back_wakes={wakes}")
            }
            None => write!(line, " back=none back_wakes=none"),
        };
        line.push_str(" pipeline=ok");
        line
    }
}

/// The two tokens of one column.
///
/// Below the floor there is **no** number: `insufficient` is printed and
/// the reason can be read from the `samples=`/`gpu_samples=` and `floor=` pair on
/// the same line. The two fall silent **together**, because both come from the
/// same `Option`: below the floor the p95 is just a copy of the worst anyway, so
/// what would be printed is not two numbers but one number and two names.
fn push_span(line: &mut String, name: &str, span: Option<(Duration, Duration)>) {
    let _ = match span {
        Some((p95, worst)) => write!(line, " {name}_p95={} {name}_max={}", ms(p95), ms(worst)),
        None => write!(line, " {name}_p95=insufficient {name}_max=insufficient"),
    };
}

/// Turns a duration into a token value: milliseconds with two decimals.
///
/// One format, `startup=` included. Two separate precisions would force the
/// reader to memorise a rule per token; the exact opposite of what a machine contract wants.
fn ms(value: Duration) -> String {
    format!("{:.2}ms", value.as_secs_f64() * 1e3)
}

/// The **diagnostic** form of the quiet time: not a token, a phrase read inside a sentence.
///
/// The token line is printed only on a green run ([`Report::token_line`]), so
/// the `quiet` of a failing run was visible nowhere. The `quiet ≥ T` gate, on
/// the other hand, derives from **two** distributions and the second is
/// exactly the failing runs: had a deliberately broken arm not printed its
/// `quiet`, `T` would be derived from one side only, i.e. its lower bound would be an unmeasured number.
///
/// The reason this is a separate function is the token contract: the line's
/// `quiet=` is read by machines and this phrase must **not resemble** it — a
/// CI step grepping for `quiet=` must not read a number from a failing run.
fn quiet_phrase(quiet: Option<Duration>) -> String {
    quiet.map_or_else(
        || "no frames drawn".to_owned(),
        |q| format!("{} of quiet after the last frame", ms(q)),
    )
}

/// Value of the `teardown=` token.
///
/// A run that hit the bound and a reader that ended in a panic used to pass with
/// a **green line**: there was a line on stderr, but no trace in the token.
/// Each outcome is a separate word, because each is a separate fault — with a
/// `bool`, the reader would have to look outside the line to find out which one.
///
/// The values are English and the `kebab-case` form of the variant name; the
/// rule's rationale is in one place, in the doc of [`Report::token_line`].
fn teardown_token(teardown: Option<Teardown>) -> &'static str {
    match teardown {
        // The session was never born: there was nothing to tear down either.
        None => "none",
        Some(Teardown::Clean) => "clean",
        Some(Teardown::ReaderPanicked) => "reader-panicked",
        Some(Teardown::Abandoned) => "abandoned",
        Some(Teardown::Panicked) => "panicked",
        Some(Teardown::Unbounded) => "unbounded",
        Some(Teardown::AlreadyDone) => "already-done",
        Some(Teardown::HungUp) => "hung-up",
    }
}

/// The smoke gate's verdict.
///
/// **Not** a `bool`: the failure path has two separate messages and a `bool`
/// would force re-deriving them outside the gate. The policy would then be
/// scattered over three places (success line, "zero" message, "excess" message)
/// and only one of them would be tested — a run that describes the wrong
/// fault as the gate fails is born exactly like that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    /// One of the counters is zero: a link of the pipeline never ran.
    /// `required` is the requirement half of the message and varies with the load — `Load`
    /// streams plain text, where `cells` and `rules` are structurally zero.
    MissingCounter {
        required: &'static str,
    },
    /// The smoke run's background tab got no damage notice while hidden — or
    /// there was no background tab: the witness never ran, so its zero frames
    /// ([`Verdict::BackgroundDrew`]) would prove nothing. A missing counter of
    /// the second tab, hence right after the first tab's.
    BackgroundUnwoken,
    /// The frame count exceeded the upper bound: zero-frames-at-idle is broken.
    ExcessFrames {
        limit: u64,
    },
    /// The smoke run's background tab drew while hidden: zero frames in a
    /// background tab is broken. Recognised by its count like
    /// [`Verdict::ExcessFrames`], hence right after it; asked only once the
    /// witness is in ([`Verdict::BackgroundUnwoken`]).
    BackgroundDrew,
    /// At the deadline there was an animation that had not settled: its stop condition is broken.
    ///
    /// The **complement** of [`ExcessFrames`](Verdict::ExcessFrames), not a copy:
    /// that one sees frames flowing fast enough to exceed the bound and in a
    /// three-second run catches only what is above ~3 Hz; this one is
    /// **independent** of rate. A 0.2 Hz animation whose stop condition was
    /// forgotten never exceeds any frame bound but is still unsettled at the
    /// deadline, and that is exactly what violates the battery contract.
    ///
    /// Asked only in [`Workload::Smoke`]: the measurement load streams output
    /// until the deadline, so with the last line the cursor changes target and
    /// the deadline lands mid-stream. Tied to that arm, every measurement run
    /// would fall red while the code is right — the same reason
    /// `ExcessFrames` is exempt in the same arm.
    MotionUnsettled,
    /// The quiet between the last frame and the deadline is below the measured floor —
    /// or no frame was drawn at all ([`QUIET_FLOOR`]).
    ///
    /// The **last** of the leak arms (only
    /// [`ShutdownPanicked`](Verdict::ShutdownPanicked) comes after it, and that
    /// one describes the teardown path, not what the run measured): the two
    /// arms above recognise a leak either by its rate (`ExcessFrames`) or by the
    /// motion infrastructure (`MotionUnsettled`); this one recognises a path that
    /// skips both — code that asks for frames too rarely to exceed the bound,
    /// without going through the infrastructure — only by the trace it leaves.
    /// The rationale for the order is in the body of `verdict`, the arms are pinned by `a_short_tail_fails_the_gate`.
    QuietTooShort {
        floor: Duration,
    },
    /// A **panic** happened on the teardown path. The counters may be in place but
    /// the run cannot pass green: the project's "no panics on the PTY and parsing
    /// path" rule is violated, and even if **nobody reads** the `teardown=`
    /// token the gate must see it.
    ///
    /// [`Teardown::Abandoned`] and [`Teardown::Unbounded`] do **not** belong here:
    /// both are recorded debts (the child stuck inside exit; the OS thread
    /// limit) and the first happens in one of the four runs of the measurement
    /// load — tied to the gate, `make smoke` would fall red over a known debt.
    ShutdownPanicked {
        which: &'static str,
    },
}

/// The pure form of the gate — testable without a real display link and window.
///
/// Had the decision stayed in the body of [`AppDelegate::report_and_exit`], the
/// direction of the bound (8 or 180, is `Load` exempt) would be known only to
/// `make smoke` and written down in no test.
fn verdict(
    counters: Counters,
    workload: Workload,
    teardown: Option<Teardown>,
    motion: MotionState,
    quiet: Option<Duration>,
    background: Option<Background>,
) -> Verdict {
    let Counters {
        frames: n,
        content: c,
        cells: k,
        glyphs: g,
        rules: r,
        motion: m,
        // **Not** in the gate, and this is deliberate: whether the recipe
        // produces a slide has not been measured ([`Counters::slide`]). The token is still printed — for diagnosis.
        slide: _,
    } = counters;
    // Panic is asked **last** and the order of these arms is a diagnostic
    // preference, not a gate decision: whichever arm is chosen, the run is red and the exit is 1.
    // The order was set as "the more fundamental fault first" — missing counter
    // (a link never ran) > flowing frames > unsettled animation > short tail >
    // teardown panic. The smoke run's background tab adds one arm to each of
    // the first two classes and takes the second place in both: its missing
    // witness right after the measured tab's missing counters, its drawn
    // frames right after the measured tab's excess — the measured tab's own
    // arms keep their order, and a background tab that drew is asked only
    // once its witness is in (`a_background_tab_must_stay_dark`).
    // The three leak arms are ordered among themselves by
    // **recognising power**: `content` recognises it by its count, the settling
    // question by its infrastructure; the tail only by the trace it leaves, i.e. it says the least.
    // Panic goes last, because the others say that what the run **measured** is
    // broken; panic is about the path after the run ended. When both happen the
    // line writes only the first, but the `teardown=` token already carries the second —
    // `motion_and_panic_report_the_more_fundamental_fault` and
    // `a_short_tail_fails_the_gate` pin this order.
    // Reversing it would also break today's order of `ExcessFrames`.
    let panicked = panic_site(teardown);
    match workload {
        // The measurement load streams plain text: there is **no** background or
        // rule and there will not be. Asking for them would be asking a run that
        // never ran the smoke recipe for that recipe's numbers — the gate would
        // fall on every measurement run. Frame flow is the job itself here: no upper bound either.
        Workload::Load => {
            if n == 0 || g == 0 {
                Verdict::MissingCounter {
                    required: "frames and glyphs must be >0",
                }
            } else if let Some(which) = panicked {
                Verdict::ShutdownPanicked { which }
            } else {
                Verdict::Pass
            }
        }
        // Smoke recipe: all four > 0 **and** the content frames are bounded above.
        //
        // The lower bound is on `frames`, the upper bound on `content`, and this is
        // deliberate: the question "did the pipeline run" is answered by the frame the
        // GPU finished, the question "are frames flowing at idle" by the frame decided
        // to be drawn — motion frames legitimately inflate `frames`.
        Workload::Smoke => {
            // `motion` is the fifth requirement and in the same class as the
            // others: the smoke recipe has a cursor motion (`bt_core::smoke_shell`),
            // so zero means "the animation path never ran". The settling question comes
            // **after** it: an animation that never ran is settled anyway and the
            // reader must not be sent to the wrong fault.
            if n == 0 || k == 0 || g == 0 || r == 0 || m == 0 {
                Verdict::MissingCounter {
                    required: "all five must be >0",
                }
            } else if background.is_none_or(|back| back.wakes == 0) {
                // No background tab is the same answer: nothing was shown to
                // stay dark while hidden.
                Verdict::BackgroundUnwoken
            } else if c > IDLE_FRAME_LIMIT {
                Verdict::ExcessFrames {
                    limit: IDLE_FRAME_LIMIT,
                }
            } else if background.is_some_and(|back| back.frames > 0) {
                Verdict::BackgroundDrew
            } else if motion == MotionState::Unsettled {
                Verdict::MotionUnsettled
            } else if quiet.is_none_or(|q| q < QUIET_FLOOR) {
                // `None` falls here too and is **not** a separate arm: both say
                // "there was no quiet at the end of the run" and the message already
                // says which one it is via `quiet_phrase`. A separate variant would add
                // only a second name to the gate, without adding a second decision.
                // eklerdi.
                Verdict::QuietTooShort { floor: QUIET_FLOOR }
            } else if let Some(which) = panicked {
                Verdict::ShutdownPanicked { which }
            } else {
                Verdict::Pass
            }
        }
    }
}

/// The application's ssh masters: askpass is this very binary, the
/// sockets live in this instance's own directory under the user's cache
/// directory (or `/tmp/bateri-$UID`), named for the session
/// ([`ssh_route::instance_for`]) so a pane's `ssh-hold` that outlived the
/// bateri before finds this one where it found that one. What a dead bateri left
/// behind is swept once, off the main thread. A master ends with the user's
/// last session to its host and on quit ([`AppDelegate::shutdown`]).
/// The saved passwords are the login keychain's ([`crate::keychain`]).
///
/// The flag beside them says this launch is the arrival of an update from the bateri before
/// kablo ([`retired_holders::update_waiting`]), asked here, before the sweep's thread ends the
/// holder that tells.
fn masters() -> Option<(Arc<Masters>, bool)> {
    let session = restore_dir(
        &Inputs::User { config_root: None },
        || {
            NSBundle::mainBundle()
                .bundleIdentifier()
                .map(|id| id.to_string())
        },
        child::home,
    );
    // Before anything that could ask it a question (the launch's restore) or start the
    // service: the terminals kept on servers are written down in the session directory.
    crate::hold_service::open_ledger(session.as_deref().map(restore::ledger_path));
    let askpass = std::env::current_exe().ok()?;
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let bases = ssh_route::socket_bases(child::home().as_deref(), uid);
    let store = Arc::new(crate::keychain::Keychain);
    // The holders of the bateri before kablo are ended once, before the sweep that would
    // remove the directories they listen in ([`retired_holders`]).
    let retiring = NSBundle::mainBundle()
        .bundleIdentifier()
        .is_some()
        .then(|| (bases.clone(), askpass.clone()));
    let old_update = retiring
        .as_ref()
        .is_some_and(|(roots, exe)| retired_holders::update_waiting(roots, exe));
    // Without a session directory (an unbundled process) no pane outlives this one: a fresh name.
    let instance = session
        .as_deref()
        .map_or_else(ssh_route::new_instance, |session| {
            ssh_route::instance_for(&bases, session)
        });
    let masters = Arc::new(Masters::with_instance(askpass, bases, store, instance));
    let sweeper = Arc::clone(&masters);
    crate::hold_service::expect_service();
    let sweeping = std::thread::Builder::new()
        .name("ssh socket sweep".into())
        .spawn(move || {
            // The focus listener in this instance's first directory,
            // **before** the sweep: it runs ssh per dead socket and an outside
            // process asking meanwhile must not wait on it. No directory, no
            // listener — silently; the client then reads `unknown`.
            if let Some(dir) = sweeper.bases().first() {
                let _ = focus::serve(dir, focus_answerer());
                // The panes' `ssh-hold` programs connect here.
                crate::hold_service::serve(
                    dir,
                    sweeper.bases().to_vec(),
                    Some(Arc::clone(&sweeper)),
                );
            }
            crate::hold_service::service_over();
            if let Some((roots, exe)) = retiring {
                let count = retired_holders::end(&roots, &exe);
                if count > 0 {
                    eprintln!(
                        "bateri: ended {count} holder(s) of programs kept by the bateri before"
                    );
                }
            }
            sweeper.sweep();
        });
    if sweeping.is_err() {
        crate::hold_service::service_over();
    }
    Some((masters, old_update))
}

/// This Mac's folder for the files of a view to cross through, for the instance `instance`
/// ([`bt_shell_common::stage::prepare_here`]), made now; the folders of the instances that were
/// never closed are swept once, off the main thread.
fn stage_here(instance: &str) -> Option<bt_shell_common::stage::Folder> {
    use bt_shell_common::stage;
    let home = child::home()?;
    let folder = match stage::prepare_here(&home, instance) {
        Ok(folder) => folder,
        Err(error) => {
            eprintln!("bateri: no folder for the files of a program's view: {error}");
            return None;
        }
    };
    let keep = instance.to_owned();
    let _ = std::thread::Builder::new()
        .name("stage sweep".into())
        .spawn(move || {
            stage::sweep(
                &home,
                &keep,
                std::time::SystemTime::now(),
                stage::STALE_AFTER,
            );
        });
    Some(folder)
}

/// The focus query's answerer: from the listener's thread, one hop to
/// the main queue — the answer is computed from the live state there, at the
/// moment of the question, with no shared copy — waited for at most
/// [`focus::ANSWER_WAIT`]. A busy main thread, or no delegate yet, is `None`
/// (`pane=unknown`); a hop that runs after the wait sends to a dropped
/// receiver and is lost.
fn focus_answerer() -> focus::Answerer {
    Arc::new(|tab: &PaneUuid| {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let tab = tab.clone();
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let _ = sender.send(delegate(mtm).map(|delegate| delegate.focus_answer(&tab)));
        });
        receiver.recv_timeout(focus::ANSWER_WAIT).ok().flatten()
    })
}

/// What a plan's steps hold between them ([`AppDelegate::carry_out`]): the panes
/// and tabs taken out and not yet put in, the windows whose strip lost a tab
/// into another or gained one (their titles are written again once the steps
/// are done), and whether panes failed to land.
#[derive(Default)]
struct Hands {
    panes: Vec<Retained<TerminalPane>>,
    tabs: Vec<Retained<TerminalTab>>,
    retitle: Vec<Retained<TerminalWindow>>,
    failed: bool,
}

/// Where panes fit is the panes' own: their cells and their window's screen
/// set the room ([`TerminalTab::plan_beside`]), and the panes that join are
/// asked wherever they still are. A new tab's id comes from the one counter
/// windows, tabs and panes share.
impl moves::Host for AppDelegate {
    fn beside(&self, tab: u64, side: Direction, incoming: &Tree) -> Option<Tree> {
        let target = self.tab(tab)?;
        let moving: Vec<Retained<TerminalPane>> = incoming
            .leaves()
            .into_iter()
            .filter_map(|pane| self.pane(pane))
            .collect();
        target
            .plan_beside(side, incoming, &moving)
            .map(|placement| placement.tree)
    }

    fn fresh_id(&self) -> u64 {
        self.next_id()
    }
}

impl AppDelegate {
    pub(crate) fn new(mtm: MainThreadMarker, opts: Options, skip_restore: bool) -> Retained<Self> {
        // The ring is allocated **only** when the gate is open: a closed gate must
        // cost an `Option` branch, not an allocation. Deriving the capacity
        // from the run duration is `bt-gpu`'s job too — it is the side that knows the refresh rate.
        // taraf o.
        let stats = opts
            .run
            .and_then(|run| run.stats_since.map(|since| Stats::new(since, run.seconds)))
            .map(Arc::new);
        let (masters, old_update) = match opts.run.is_none().then(masters).flatten() {
            Some((masters, old_update)) => (Some(masters), old_update),
            None => (None, false),
        };
        let stage = masters
            .as_deref()
            .and_then(|masters| stage_here(masters.instance()));
        let this = Self::alloc(mtm).set_ivars(Ivars {
            run: opts.run,
            measured: Cell::new(None),
            measured_asked: Cell::new(false),
            background: Cell::new(None),
            notices: RefCell::new(Notices::default()),
            settings: RefCell::new(Settings::default()),
            keys: RefCell::new(Rc::new(shortcuts::resolve(&Settings::default()))),
            preview: RefCell::new(None),
            config_watch: RefCell::new(None),
            theme_watch: RefCell::new(None),
            stats,
            windows: RefCell::new(Vec::new()),
            next_id: Cell::new(0),
            ids: RefCell::new(ids::Counters::in_memory()),
            appearance_dark: Cell::new(None),
            scrollbar: Cell::new(None),
            settings_window: RefCell::new(None),
            settings_state: RefCell::new(settings::FileState::Missing),
            feel: Rc::new(crate::feel::Feel::new()),
            trackpads: OnceCell::new(),
            apps: OnceCell::new(),
            openers: RefCell::new(None),
            links_lookup: Cell::new(bt_shell_common::web_links::Lookup::UNREAD),
            links_reading: Cell::new(false),
            links_retry: Cell::new(web_links::READ_RETRY),
            links_retry_pending: Cell::new(false),
            links_fetched: Cell::new(None),
            links_install_trouble: RefCell::new(None),
            engine_job: RefCell::new(EngineJob::Idle),
            shell_menu: OnceCell::new(),
            updater: OnceCell::new(),
            masters,
            stage,
            identity: Rc::new(Identity {
                app_name: "bateri".to_owned(),
                helper: std::env::current_exe().ok(),
                zsh_wrapper_dir: child::zsh_wrapper_dir(),
                fish_wrapper_dir: child::fish_wrapper_dir(),
                bash_wrapper_dir: child::bash_wrapper_dir(),
            }),
            restore_lock: RefCell::new(None),
            palette_recent: RefCell::new(None),
            visits: RefCell::new(bt_shell_common::palette::Visits::new()),
            folders_seen: RefCell::new(bt_shell_common::palette::Seen::new(
                bt_shell_common::palette::FOLDER_LIMIT,
            )),
            hosts_seen: RefCell::new(bt_shell_common::palette::Seen::new(
                bt_shell_common::palette::HOST_LIMIT,
            )),
            ssh_hosts: RefCell::new(Vec::new()),
            ports_seen: RefCell::new(std::collections::HashSet::new()),
            end_programs: Cell::new(false),
            end_kept: Cell::new(false),
            leaving_for_update: Cell::new(false),
            quit_keeps: Cell::new(false),
            terminating: Cell::new(false),
            powering_off: Cell::new(false),
            postponed_update: RefCell::new(None),
            skip_restore: Cell::new(skip_restore),
            gave_up: Cell::new(false),
            attempt_dir: RefCell::new(None),
            safe_restore: Cell::new(false),
            hotkey_pinned: Cell::new(false),
            global_keys: RefCell::new(None),
            hotkey_registration: RefCell::new(bt_shell_common::hotkey::Registration::new()),
            old_update,
            layout_writer: Cell::new(false),
            layout_save_pending: Cell::new(false),
            command_monitor: RefCell::new(None),
            card_monitor: RefCell::new(None),
            hold: Cell::new(Hold::Nothing),
            tab_drag: RefCell::new(None),
            tab_merge: RefCell::new(None),
            tab_drop: RefCell::new(None),
            undo: RefCell::new(None),
            pane_drag: RefCell::new(None),
            heads_settling: Cell::new(false),
        });
        // SAFETY: NSObject's init takes no arguments and the ivars have been set.
        unsafe { msg_send![super(this), init] }
    }

    /// What plays the vibration and the sounds of the panes' views.
    pub(crate) fn feel(&self) -> Rc<crate::feel::Feel> {
        Rc::clone(&self.ivars().feel)
    }

    /// Identity of a new window, tab or pane; the counter only goes up.
    pub(crate) fn next_id(&self) -> u64 {
        let id = self.ivars().next_id.get();
        self.ivars().next_id.set(id + 1);
        id
    }

    /// The number a new window, group or tab is known by: `saved`, when it was read from a saved
    /// session (which told the counters so, [`restore::Saved::observe`]), else the next one, on
    /// disk before it is used.
    pub(crate) fn number(&self, kind: ids::Kind, saved: Option<u64>) -> u64 {
        saved.unwrap_or_else(|| self.ivars().ids.borrow_mut().next(kind).number())
    }

    /// A **copy** of the window list — every walking path uses this.
    ///
    /// A copy, because a call into a window can come back and reach here
    /// (`sync_geometry` → [`AppDelegate::post_notices`]) and walking the list
    /// while holding a borrow would end in a panic (`borrow_mut`) on a path
    /// that later mutates the list. The cost is a few `Retained` clones.
    pub(crate) fn windows(&self) -> Vec<Retained<TerminalWindow>> {
        self.ivars().windows.borrow().clone()
    }

    /// The window with identity `id`; `None` if it has left the list — a
    /// tab's way up (`TerminalTab`'s title and closing), the close question
    /// and the search paths.
    pub(crate) fn window(&self, id: u64) -> Option<Retained<TerminalWindow>> {
        self.ivars()
            .windows
            .borrow()
            .iter()
            .find(|window| window.id() == id)
            .cloned()
    }

    /// Every window's tabs, window by window — a copy, like the window list.
    pub(crate) fn tabs(&self) -> Vec<Retained<TerminalTab>> {
        self.windows()
            .iter()
            .flat_map(|window| window.tabs())
            .collect()
    }

    /// The tab with identity `id`; `None` if its window has left the list —
    /// the panes' owner handle (`tab::TabHost`), the close question's pane
    /// arm and the split path.
    pub(crate) fn tab(&self, id: u64) -> Option<Retained<TerminalTab>> {
        self.tabs().into_iter().find(|tab| tab.id() == id)
    }

    /// The pane with identity `id` in the application's windows; `None` if it
    /// is closed. (The jobs that return from the reader thread to the main
    /// queue find their pane through [`embed::pane`], whoever hosts it.)
    ///
    /// Unlike [`AppDelegate::window`], it does **not** find a pane whose
    /// teardown has started ([`find_open`]): the window leaves the list a turn
    /// later and a stale notification arriving in between must not do work on a
    /// closed session. The search covers all panes of all tabs (splits).
    pub(crate) fn pane(&self, id: u64) -> Option<Retained<TerminalPane>> {
        find_open(self.all_panes(), |pane| (pane.id() == id, pane.is_closed()))
    }

    /// The folder of a server's account is made: every pane that shows a terminal of the
    /// account offers it ([`TerminalPane::refresh_stage`]).
    pub(crate) fn stage_ready(&self, account: &str) {
        for pane in self.all_panes() {
            let shows = crate::hold_service::shown(pane.uuid())
                .is_some_and(|shown| shown.account == account);
            if shows {
                pane.refresh_stage();
            }
        }
    }

    /// All panes of all tabs — the list for the walking paths (settings
    /// distribution, Dock icon, lookup by identity); a copy, like the window list.
    pub(crate) fn all_panes(&self) -> Vec<Retained<TerminalPane>> {
        self.tabs().iter().flat_map(|tab| tab.panes()).collect()
    }

    /// The upload bar on the app's Dock icon — the total of all panes
    /// (`uploader::refresh_dock_tile`); the pane's
    /// `PaneHost::uploads_changed` event lands here.
    pub(crate) fn refresh_dock_tile(&self) {
        let panes = self.all_panes();
        let panes: Vec<&TerminalPane> = panes.iter().map(|pane| &**pane).collect();
        crate::uploader::refresh_dock_tile(self.mtm(), &panes);
        self.update_may_go();
    }

    /// What an update's relaunch waits for across every pane:
    /// the unfinished transfers — their bytes pass through
    /// bateri — and whether a password question is open (its answer does
    /// too) — a background tab's parked one counts the same: its slot holds
    /// the job's reply until it opens (`crate::sheets`).
    fn update_waits_for(&self) -> UpdateWait {
        let panes = self.all_panes();
        UpdateWait {
            transfers: panes.iter().map(|pane| pane.upload_unfinished()).sum(),
            sheet: panes.iter().any(|pane| pane.password().borrow().is_some()),
        }
    }

    /// Sparkle asks whether the relaunch should wait
    /// (`updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:`):
    /// `true` and `install` kept while something is waited for — the panes'
    /// lines say so — `false` (install now) otherwise.
    pub(crate) fn postpone_update(&self, install: RcBlock<dyn Fn()>) -> bool {
        let wait = self.update_waits_for();
        if !wait.holds() {
            return false;
        }
        self.ivars().postponed_update.replace(Some(install));
        self.show_update_wait(Some(wait.transfers));
        true
    }

    /// The update was aborted: the kept handler is let go, the lines lose
    /// their lead.
    pub(crate) fn drop_postponed_update(&self) {
        if self.ivars().postponed_update.take().is_some() {
            self.show_update_wait(None);
        }
    }

    /// Something the relaunch waits for changed (a transfer ended or was
    /// cancelled — ⌘. —, a sheet closed, a pane closed): with nothing left
    /// the kept handler runs, once, **on the next main-queue turn** — this
    /// is called from inside a pane's close and upload paths, and the
    /// handler quits for the install (a pane must not be halfway through its own
    /// close); otherwise the lines' count follows.
    fn update_may_go(&self) {
        if self.ivars().postponed_update.borrow().is_none() {
            return;
        }
        let wait = self.update_waits_for();
        if wait.holds() {
            self.show_update_wait(Some(wait.transfers));
            return;
        }
        DispatchQueue::main().exec_async(|| {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = delegate(mtm) {
                app.install_postponed_update();
            }
        });
    }

    /// The deferred half of [`Self::update_may_go`]: asks again (a transfer
    /// may have started in between) and runs the kept handler once.
    fn install_postponed_update(&self) {
        let wait = self.update_waits_for();
        if wait.holds() {
            self.show_update_wait(Some(wait.transfers));
            return;
        }
        let install = self.ivars().postponed_update.take();
        if let Some(install) = install {
            self.show_update_wait(None);
            install.call(());
        }
    }

    /// Every pane's line leads with the update's wait, or stops.
    fn show_update_wait(&self, left: Option<usize>) {
        for pane in self.all_panes() {
            pane.set_update_waits(left);
        }
    }

    /// The pane with persistent identity `id`, its tab and its window; `None` if
    /// closed (`bateri://tab/`, `application:openURLs:`): bringing to the
    /// front a pane whose teardown has started but which has not yet left the
    /// list would put a sessionless window on screen ([`find_open`]). The
    /// identity is per pane — a tab holds several (`TerminalTab`'s header).
    fn pane_by_tab(
        &self,
        id: &PaneUuid,
    ) -> Option<(
        Retained<TerminalWindow>,
        Retained<TerminalTab>,
        Retained<TerminalPane>,
    )> {
        self.windows().into_iter().find_map(|window| {
            window.tabs().into_iter().find_map(|tab| {
                let pane = find_open(tab.panes(), |pane| (pane.uuid() == id, pane.is_closed()))?;
                Some((window.clone(), tab, pane))
            })
        })
    }

    /// The open pane with persistent identity `id` — for the news that comes
    /// from outside the pane's own tree (the kablo bridge's connection).
    pub(crate) fn pane_with_uuid(&self, id: &PaneUuid) -> Option<Retained<TerminalPane>> {
        self.pane_by_tab(id).map(|(_, _, pane)| pane)
    }

    /// Brings the tab of pane `id` to the front and the keyboard to the pane: a
    /// question another pane's ⏎ would have asked is already open there. `false`
    /// if the pane is gone.
    pub(crate) fn raise_pane(&self, id: &PaneUuid) -> bool {
        let Some((window, tab, pane)) = self.pane_by_tab(id) else {
            return false;
        };
        window.bring_to_front(&tab, &pane);
        true
    }

    /// The focus query's answer for pane `id`: `pane=none` if no
    /// open pane has it ([`Self::pane_by_tab`] — a closing pane is none);
    /// otherwise `focused` — bateri active, the pane active (its window key
    /// **and** its tab the one on screen, `TerminalPane::is_active`) **and**
    /// the tab's focused pane this one (the search field included,
    /// [`TerminalTab::focused_pane`]) — and the whole seconds since its last
    /// input. Main thread, at the moment of the question.
    /// The pane a process is in — the one whose pseudo-terminal is the process's
    /// controlling terminal, the kernel's record and nothing the process says —
    /// for the `ssh-hold` service: the pane's identity and the local block of the
    /// command that is running in it (the `ssh`). The decision is
    /// [`bt_shell_common::kablo::service::locate`]'s; this gathers what it reads: a pane whose
    /// program is not known yet, or a kept terminal of this Mac no pane carries, may still be the
    /// process's, and the answer is then "not known yet", never "no pane".
    pub(crate) fn pane_of_process(&self, pid: u32) -> bt_shell_common::kablo::service::PaneFound {
        use bt_shell_common::kablo::service::{Located, PaneFound, PaneInfo, PaneTerminal, locate};
        let device = jobs::controlling_terminal(pid);
        // A closed pane is no pane, even if it matches: the pane's window leaves the list one
        // turn later, and a stale request must not find it.
        let panes: Vec<_> = self
            .all_panes()
            .into_iter()
            .filter(|pane| !pane.is_closed())
            .collect();
        // The pane's own PTY master where it has one, the kernel's record of its program's
        // terminal where its shell runs in a terminal kablo keeps: either way a number the
        // kernel gave, equal to `device` exactly when the process is in that pane.
        let terminals: Vec<PaneTerminal> = panes
            .iter()
            .map(|pane| pane.terminal_for_lookup())
            .collect();
        let carried: Vec<PaneUuid> = panes
            .iter()
            .filter(|pane| pane.keeps_local_terminal())
            .map(|pane| pane.uuid().clone())
            .collect();
        let uncarried = crate::hold_service::uncarried_local(&carried);
        let pane = match locate(device, &terminals, uncarried) {
            Located::Pane(at) => &panes[at],
            Located::Coming => return PaneFound::Coming,
            Located::Nowhere => return PaneFound::Nowhere,
        };
        // The program a click opened the pane for, and the folder it starts in: the terminal the
        // pipe asks for runs that and not a shell.
        let program = pane.program_start();
        PaneFound::In(PaneInfo {
            tab: Some(pane.uuid().clone()),
            rows: pane.has_dock(),
            // A pane's own first program is the `ssh` that stood in for the command the shell
            // never ran: the block it printed is the parent of the remote blocks, there
            // being no shell block to read ([`bt_core::FIRST_BLOCK`]).
            block: pane.session().and_then(|session| {
                if session.child_pid() == Some(pid) {
                    Some(bt_core::FIRST_BLOCK)
                } else {
                    session.last_local_block()
                }
            }),
            // The folder a pane opened from a pane on a server asks to start in,
            // once ([`crate::hold_service::expect_directory`]).
            directory: program
                .as_ref()
                .and_then(|program| program.directory.clone())
                .or_else(|| crate::hold_service::take_directory(pane.id())),
            program: program.map(|program| program.argv),
        })
    }

    fn focus_answer(&self, id: &PaneUuid) -> focus::Answer {
        let Some((_, tab, pane)) = self.pane_by_tab(id) else {
            return focus::Answer::None;
        };
        let focused = NSApplication::sharedApplication(self.mtm()).isActive()
            && pane.is_active()
            && tab.focused_pane().id() == pane.id();
        focus::Answer::Live {
            focused,
            idle_secs: focus::idle_secs(pane.input_stamp().get(), focus::Moment::now()),
        }
    }

    /// The active window: `NSApp.keyWindow` is looked up in the list — a
    /// key sheet stands for the window it sits on, and a tab's sheet owner
    /// for its terminal window (`TerminalWindow::owns`), so ⌘T while a
    /// question is open reaches that window (and its selection guard)
    /// instead of opening a window of its own. `None` if the settings window
    /// or a panel is key, and the new window is born at home. The source of
    /// inheritance is its selected tab's **focused pane**
    /// (`TerminalTab::focused_pane`).
    pub(crate) fn key_window(&self) -> Option<Retained<TerminalWindow>> {
        let key = NSApplication::sharedApplication(self.mtm()).keyWindow()?;
        let key = key.sheetParent().unwrap_or(key);
        self.window_owning(&key)
    }

    /// The active tab: the key window's selected tab.
    pub(crate) fn key_tab(&self) -> Option<Retained<TerminalTab>> {
        Some(self.key_window()?.selected_tab())
    }

    /// The menu bar asks its items again (`validateMenuItem:`): what they say of the key pane
    /// was not known when it was last asked.
    pub(crate) fn refresh_menu_bar(&self) {
        if let Some(menu) = NSApplication::sharedApplication(self.mtm()).mainMenu() {
            // `update` validates the items of the menu it is sent to, not those of its submenus:
            // each of the bar's menus is asked.
            for item in menu.itemArray() {
                if let Some(submenu) = item.submenu() {
                    submenu.update();
                }
            }
            menu.update();
        }
    }

    /// The active tab's remote host and its resolved mark; `None` in a local tab or
    /// when no terminal window is key — the input of Shell ▸ Mark … as ▸.
    pub(crate) fn key_remote_mark(&self) -> Option<(String, HostMark)> {
        self.key_tab()?.remote_mark()
    }

    /// The active tab's markable host — its remote host, else the server
    /// its database client is connected to — and its resolved mark; `None`
    /// when there is neither or no terminal window is key. The input of
    /// Shell ▸ Mark … as ▸ (`TerminalTab::mark_target`).
    pub(crate) fn key_mark_target(&self) -> Option<(String, HostMark, MarkSubject)> {
        self.key_tab()?.mark_target()
    }

    /// The tabs a split of the key window's selected tab can be moved to
    /// (id, title): the list Window ▸ Move Split to Tab ▸ is filled with on
    /// opening; empty when no terminal window is key or it has one tab.
    pub(crate) fn key_move_targets(&self) -> Vec<(u64, String)> {
        self.key_window()
            .map(|window| window.move_targets())
            .unwrap_or_default()
    }

    /// The groups of the key window and whether its tab on screen is in each — the list Window ▸
    /// Move Tab to Group ▸ is filled with on opening; empty when no terminal window is key or it
    /// has no group.
    pub(crate) fn key_group_targets(&self) -> Vec<(isize, String, bool)> {
        self.key_window()
            .map(|window| window.group_targets(window.try_selected_tab().map(|tab| tab.id())))
            .unwrap_or_default()
    }

    /// What the page of the kit up in the key tab's focused pane can be told to do now: the input
    /// of View ▸ Page Commands ▸ (and so of the palette); empty with no page or no key window.
    pub(crate) fn key_page_commands(&self) -> Vec<bt_shell_common::native_view::Command> {
        self.key_tab()
            .map(|tab| tab.focused_pane().page_commands())
            .unwrap_or_default()
    }

    /// The ports of the key tab's focused pane — its programs' and, in a
    /// remote session, the server's: the input of Shell ▸ Open Port ▸; empty
    /// when no terminal window is key.
    pub(crate) fn key_ports(&self) -> crate::footer::PortsModel {
        self.key_tab()
            .map(|tab| tab.focused_pane().ports_model())
            .unwrap_or_default()
    }

    /// The yes of the question Shell ▸ Set Up bateri on “{host}” asks. It is a yes for **the
    /// server the pane's `ssh` reaches** — this user at this address and port — and is kept under
    /// that server's key (`ssh_wrap::choose`: `ssh -G` and the state file, on a thread of its
    /// own; not in a timed run), with what kept its `ssh` a plain one forgotten: the one way back
    /// for a server branded by mistake, removed from or answered *Plain ssh* for. The settings
    /// name a host without its port, so an entry there would set up every server reached through
    /// that name without asking; it is written only where the settings themselves say no for the
    /// host (`off`, or its own entry), since that no is the host's and nothing else turns it —
    /// the Mark … as ▸ path (`SettingsEdit::RemoteHostIntegration`: the menu only writes, nothing
    /// is written to an unparseable file, and the next `ssh` reads the file). `argv` is the `ssh`
    /// of the pane that was asked, as it was then: the key tab may be another by now. The
    /// terminal open now is not touched.
    pub(crate) fn set_up_host(&self, host: String, argv: Vec<String>) {
        use bt_shell_common::ssh_wrap::{self, SetUpKept};
        let kept = ssh_wrap::set_up_kept(self.file_settings().integration_for(&host));
        if kept == SetUpKept::Host {
            self.save_edit(&SettingsEdit::RemoteHostIntegration { host, on: true });
        }
        if self.ivars().run.is_some() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("remote plain".into())
            .spawn(move || {
                let Some(home) = crate::child::home() else {
                    return;
                };
                let _ = ssh_wrap::set_up(
                    kept,
                    &crate::ssh_route::SystemSsh,
                    &argv,
                    &crate::remote_hosts_path(&home),
                    ssh_wrap::unix_now(),
                );
            });
    }

    /// The terminal window whose `NSWindow` is `window`; `None` if not in the list
    /// (panel, settings window, closed window).
    pub(crate) fn window_owning(&self, window: &NSWindow) -> Option<Retained<TerminalWindow>> {
        self.ivars()
            .windows
            .borrow()
            .iter()
            .find(|candidate| candidate.owns(window))
            .cloned()
    }

    /// Body of `applicationShouldTerminate:`.
    ///
    /// The settings borrow is released **before** `runModal`: the modal loop spins
    /// the run loop and a save arriving in the meantime (`reload_settings`) could
    /// not `replace` with an open borrow. The app is brought to the front first: the
    /// modal of a background app can stay behind the windows and Dock ▸ Quit is exactly that path.
    fn terminate_reply(&self) -> NSApplicationTerminateReply {
        let timed = self.ivars().run.is_some();
        if timed {
            return NSApplicationTerminateReply::TerminateNow;
        }
        // Consumed by this quit whatever it turns into.
        let relaunch = crate::updater::take_relaunch();
        let kind = QuitKind::of(relaunch, self.ivars().end_programs.take());
        self.ivars()
            .leaving_for_update
            .set(kind == QuitKind::Relaunch);
        self.ivars().end_kept.set(false);
        let windows = self.windows();
        if windows.is_empty() {
            return NSApplicationTerminateReply::TerminateNow;
        }
        // What becomes of the programs (`keep_running`) is kablo's table
        // ([`quit::fate`]): the terminals the panes show outlive this process or end with it
        // by the setting and the kind of quit. The panes whose terminals kablo keeps are shown
        // again from the ledger by the bateri that starts next, whichever way this one goes;
        // an ordinary pane (kablo could not be had for it) ends with the quit, after the
        // question.
        let keep = self.settings().keep_running;
        self.ivars()
            .quit_keeps
            .set(kind == QuitKind::Quit && quit::fate(keep, kind.event()) == quit::Fate::Keeps);
        let confirm = self.settings().confirm_close;
        // The terminals on servers end with this quit by the one table
        // ([`quit::fate`]), and the question speaks of them only then: a quit that
        // leaves them alone has nothing to ask about their jobs.
        let ends_kept = quit::fate(keep, kind.event()) == quit::Fate::Ends;
        // The question collects the running job from the panes.
        let panes = self.all_panes();
        let unit = window::unit_for(panes.len(), self.tabs().len());
        let asked: Vec<_> = panes
            .iter()
            .filter(|pane| {
                ends_kept || !(pane.shows_kept_terminal() || pane.keeps_local_terminal())
            })
            .cloned()
            .collect();
        // The quit takes everything: a program a pane holds alone is asked about too.
        let Some(foregrounds) =
            window::foregrounds_to_ask(timed, confirm, window::Takes::Many, &asked)
        else {
            self.ivars().end_kept.set(ends_kept);
            return NSApplicationTerminateReply::TerminateNow;
        };
        let mtm = self.mtm();
        NSApplication::sharedApplication(mtm).activate();
        let alert = window::alert(mtm, &window::prompt(CloseScope::Quit, unit, &foregrounds));
        if alert.runModal() == NSAlertFirstButtonReturn {
            self.ivars().end_kept.set(ends_kept);
            NSApplicationTerminateReply::TerminateNow
        } else {
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    /// A layout edge (a window, a tab, a split, the focus, a directory, a
    /// close): the disk gets the layout once the burst settles
    /// ([`AppDelegate::save_layout_later`]).
    pub(crate) fn layout_changed(&self) {
        self.save_layout_later();
        // The readers of `bateri events` are told what moved.
        crate::agent::scene_moved();
        // What a layout edge moves under a still pointer sends no mouse event: the headers ask.
        self.settle_heads_later();
    }

    /// Has every pane header ask the pointer where it is ([`PaneHead::settle_pointer`]), one turn
    /// of the main queue from now — the edge that asks is still writing the state the headers
    /// read — and once for any number of asks until then: a tab or a window that goes, a window
    /// or the application that stops being in front, a carry that ends, a pane that can or can no
    /// longer be carried send no `mouseExited:` to the header the pointer was on.
    pub(crate) fn settle_heads_later(&self) {
        if self.ivars().heads_settling.replace(true) {
            return;
        }
        DispatchQueue::main().exec_async(|| {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = delegate(mtm) {
                app.ivars().heads_settling.set(false);
                for tab in app.windows().iter().flat_map(|window| window.tabs()) {
                    tab.container().settle_heads();
                }
            }
        });
    }

    /// Schedules [`AppDelegate::settled`] [`SETTLE_DELAY`] after the first
    /// windows are built — never in a timed run, which neither restores nor
    /// saves.
    fn settle_later(&self) {
        if self.ivars().run.is_some() {
            return;
        }
        self.settle_after(0);
    }

    /// [`AppDelegate::settle_later`]'s clock, `tries` delays in: a pane that still reads the past
    /// of its terminal can still crash the launch with it, and is waited for, at most
    /// [`SETTLE_TRIES`] delays.
    fn settle_after(&self, tries: u32) {
        let Ok(when) = DispatchTime::try_from(SETTLE_DELAY) else {
            self.settled();
            return;
        };
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = delegate(mtm) {
                let replaying = app
                    .all_panes()
                    .iter()
                    .any(|pane| pane.session().is_some_and(|session| session.replaying()));
                if replaying && tries + 1 < SETTLE_TRIES {
                    app.settle_after(tries + 1);
                } else {
                    app.settled();
                }
            }
        });
    }

    /// The launch settled: what it restored did not crash it, so the attempt marker's count goes
    /// (the marker stays, saying the launch is running, until a clean quit removes it) and the
    /// layout starts going to disk on its edges — written once now, so a crash before the next
    /// edge still finds it. Not before: the layout file stays as the launch read it until now,
    /// and writing it during a restore that crashes would bring that restore back; the marker
    /// is what makes the launch after such a crash read less of it ([`restore::attempt_mode`]).
    fn settled(&self) {
        if let Some(lock) = self.ivars().restore_lock.borrow().as_ref() {
            restore::settle_attempt(lock);
        }
        self.ivars().layout_writer.set(true);
        self.save_layout();
    }

    /// Whether some pane's program lives in a terminal kablo keeps on this Mac: it runs past this
    /// process unless something ends it, and the windows it is shown in are the layout's to say.
    fn any_kept_terminal(&self) -> bool {
        self.all_panes()
            .iter()
            .any(|pane| pane.keeps_local_terminal())
    }

    /// A layout edge's disk write, once the burst settles
    /// ([`leaving::LAYOUT_DELAY`]) — only once the launch settled.
    fn save_layout_later(&self) {
        if !self.ivars().layout_writer.get() || self.ivars().layout_save_pending.replace(true) {
            return;
        }
        let Ok(when) = DispatchTime::try_from(leaving::LAYOUT_DELAY) else {
            self.ivars().layout_save_pending.set(false);
            return;
        };
        let _ = DispatchQueue::main().after(when, || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = delegate(mtm) {
                app.ivars().layout_save_pending.set(false);
                app.save_layout();
            }
        });
    }

    /// The live windows' layout to disk without histories
    /// ([`restore::save_layout`]) — the way back after a crash that left no
    /// saved session (and after a power cut). `restore_windows = "off"` writes nothing; neither does a
    /// process without the session directory's lock, nor one that quits —
    /// the quit's save took the lock and writes the whole session.
    fn save_layout(&self) {
        if self.settings().restore_windows == RestoreWindows::Off && !self.any_kept_terminal() {
            return;
        }
        let lock = self.ivars().restore_lock.borrow();
        let Some(lock) = lock.as_ref() else {
            return;
        };
        let (saved, _) = self.saved_session(false);
        if let Err(error) = restore::save_layout(lock, &saved) {
            eprintln!("bateri: could not save the window layout: {error}");
        }
    }

    /// Removes the closing window from the list — the job one turn after
    /// `windowWillClose:`. The object is dropped here, on the main thread and after
    /// the borrow is released: lest the `Drop` of the dropped window come back and
    /// reach the list and leave `borrow_mut` open.
    pub(crate) fn forget_window(&self, id: u64) {
        let removed = {
            let mut windows = self.ivars().windows.borrow_mut();
            windows
                .iter()
                .position(|window| window.id() == id)
                .map(|index| windows.remove(index))
        };
        // The window's tabs end with it: none keeps a place among the tabs looked at.
        for tab in removed.iter().flat_map(|window| window.tabs()) {
            self.forget_visit(tab.id());
        }
        drop(removed);
        self.forget_undo_of(id);
        self.layout_changed();
    }

    /// Every screen's visible area (no menu bar, no Dock) as frames — what a window frame is
    /// clamped onto ([`clamp_frame`]).
    fn visible_frames(&self) -> Vec<Frame> {
        NSScreen::screens(self.mtm())
            .iter()
            .map(|screen| {
                let rect = screen.visibleFrame();
                Frame {
                    x: rect.origin.x,
                    y: rect.origin.y,
                    width: rect.size.width,
                    height: rect.size.height,
                }
            })
            .collect()
    }

    /// Takes window `id` out of the list at once; its closing is the caller's.
    fn unlist_window(&self, id: u64) {
        let removed = {
            let mut windows = self.ivars().windows.borrow_mut();
            windows
                .iter()
                .position(|window| window.id() == id)
                .map(|index| windows.remove(index))
        };
        // Dropped after the borrow is released, like `forget_window`'s.
        drop(removed);
    }

    /// Opens a new window — the **only** path that spawns windows: the
    /// launch's first window (`from = None`), ⌘N, a tab request without a
    /// window and the Dock icon. A new tab in an existing window is
    /// [`AppDelegate::open_tab`]'s.
    ///
    /// `from` is the active window; the new shell starts in its OSC 7 directory (home
    /// if none), the temporary point-size delta comes from it and the theme from its
    /// session — all windows share the same theme; without `from` the theme is
    /// resolved from settings. The shell's first input comes from `opening` and
    /// `from`'s remote target ([`initial_line`]).
    ///
    /// Order: point size, notice and chrome before the window is visible, the list before placement
    /// (so geometry events find the window in the list), the session **after**
    /// placement — the shell must see its first `TIOCSWINSZ` at the final size.
    ///
    /// The error returns to the caller; if the session could not be born, the window is closed.
    fn open_window(
        &self,
        from: Option<&TerminalWindow>,
        opening: Opening,
    ) -> Result<Retained<TerminalWindow>, String> {
        // Inheritance comes from the active window's selected tab's **focused pane**.
        let source = from.map(|from| from.selected_tab().focused_pane());
        self.open_window_as(from, source.as_deref(), opening, None, true, None)
    }

    /// [`Self::open_window`] for a window a program on a server asked for (`bateri window`): its
    /// only pane is `pane`, grown from `source` (the pane that asked) and showing the terminal
    /// `start` names, and the window comes up in front of bateri's others **without taking the
    /// keyboard** unless `keys` says the person is not typing anywhere it would be taken from.
    pub(crate) fn open_window_for(
        &self,
        from: Option<&TerminalWindow>,
        source: &TerminalPane,
        start: &Start,
        pane: u64,
        keys: bool,
    ) -> Result<Retained<TerminalWindow>, String> {
        self.open_window_as(
            from,
            Some(source),
            Opening::Window,
            Some((start, pane)),
            keys,
            None,
        )
    }

    /// [`Self::open_window`]'s body. `born` is the start and the id of the pane for a window whose
    /// pane was decided before it was made; `keys` is whether the window takes the keyboard.
    fn open_window_as(
        &self,
        from: Option<&TerminalWindow>,
        source: Option<&TerminalPane>,
        opening: Opening,
        born: Option<(&Start, u64)>,
        keys: bool,
        hotkey: Option<(&str, NSRect)>,
    ) -> Result<Retained<TerminalWindow>, String> {
        let mtm = self.mtm();
        let id = self.next_id();
        let tab = self.next_id();
        let (launch, theme) = match born {
            Some((start, pane)) => self.pane_launch_as(tab, source, opening, Some(start), pane),
            None => self.pane_launch(tab, source, opening, None),
        };
        let window = TerminalWindow::new(mtm, id, tab, launch, hotkey.map(|(name, _)| name))
            .map_err(|e| e.to_string())?;
        // The side column is as wide as the one the window opens from: a width the user chose
        // is the user's, not one window's accident.
        if let Some(from) = from {
            window.set_side_width(from.side_width());
        }
        window.set_notice(&self.ivars().notices.borrow().subtitle());
        self.ivars().windows.borrow_mut().push(window.clone());
        // Chrome **before** the window is visible: if painted afterwards, every ⌘N
        // would show the system's grey title bar for a frame. The separator's colour
        // comes from the same theme too (the first form of `TerminalWindow::set_theme`).
        window.set_theme(theme);
        // The top edge's mode beside it, for the container's line: the pane
        // already has it from its birth settings, the same slot.
        let edge = self.settings().content_edge;
        window.set_content_edge(edge);
        if let Some((_, frame)) = hotkey {
            // At its final size and out of sight: the shells see that size first, and the
            // caller slides it in ([`AppDelegate::open_hotkey_window`]).
            window.place_hidden(frame);
        } else if keys {
            window.show_after(from);
        } else {
            window.show_apart(from);
        }
        // Timed run: the smoke gate must not depend on which app is in front
        // (`TerminalWindow::float_for_timed_run`).
        if self.ivars().run.is_some() && hotkey.is_none() {
            window.float_for_timed_run();
        }
        if let Err(e) = window.start(mtm) {
            window.close();
            return Err(format!("failed to start the shell: {e}"));
        }
        Ok(window)
    }

    /// Opens a new tab in `window`, right of its selected tab
    /// (`TerminalWindow::add_tab`, the window's applier) — ⌘T, ⌥⌘T, the
    /// bar's `+` and ⌘N under the system's "Prefer tabs". Inheritance as
    /// [`AppDelegate::open_window`]'s, from the window's selected tab; the
    /// theme and top edge are the window's.
    ///
    /// While the window holds a sheet nothing is born: a beep, the
    /// selection guard's (`TerminalWindow::selection_free`) — the new tab
    /// would come up under the question. If the session cannot be born the
    /// tab closes again and the error returns.
    fn open_tab(
        &self,
        window: &TerminalWindow,
        opening: Opening,
        seat: &Seat,
        start: Option<&Start>,
    ) -> Result<(), String> {
        if !window.selection_free() {
            crate::sheets::beep();
            return Ok(());
        }
        let mtm = self.mtm();
        let tab_id = self.next_id();
        let source = window.selected_tab().focused_pane();
        let (launch, theme) = self.pane_launch(tab_id, Some(&source), opening, start);
        let pane =
            embed::open(mtm, crate::window::initial_rect(), launch).map_err(|e| e.to_string())?;
        let tab = TerminalTab::new(mtm, tab_id, window.id(), &pane, None);
        let edge = self.settings().content_edge;
        window.add_tab_seated(&tab, (theme, edge), seat);
        // After the container is attached and sized: the geometry is built
        // from the final frame (`TerminalWindow::with_pane`'s order).
        pane.observe_frame();
        if let Err(e) = tab.start(mtm) {
            window.close_tab_now(tab.id());
            return Err(format!("failed to start the shell: {e}"));
        }
        window.refresh_title();
        Ok(())
    }

    /// **A pane or a tab moves** to another tab or becomes one, in its own window
    /// or another ([`Move`]): what it comes to is the planner's ([`moves::plan`])
    /// — which panes and tabs leave, what is selected and focused after, what
    /// Undo Move keeps — and it is carried out here ([`Self::carry_out`]). A
    /// refusal beeps when the user asked for something that cannot be done now (a
    /// window holds a question of its own, the panes do not fit). `true` if the
    /// move was made.
    pub(crate) fn make_move(&self, wanted: Move) -> bool {
        self.make_move_raising(wanted, true)
    }

    /// [`Self::make_move`] where the window the move comes to is brought forward only if `raise`
    /// says so: a move a program on a server asked for does not take the keyboard to the window
    /// ([`bt_shell_common::agent::arrange`]).
    pub(crate) fn make_move_raising(&self, wanted: Move, raise: bool) -> bool {
        // A move to the hotkey window with no window there and no screen to make one on would
        // take the tabs out of their window and have nowhere to put them: a beep, nothing moved.
        if matches!(
            wanted,
            Move::TabToHotkeyWindow { .. }
                | Move::PaneToHotkeyWindow { .. }
                | Move::TabsToHotkeyWindow { .. }
                | Move::GroupToHotkeyWindow { .. }
        ) && !self.hotkey_window_can_be_made()
        {
            crate::sheets::beep();
            return false;
        }
        let world = self.world();
        match moves::plan(&world, wanted, self) {
            Ok(mut plan) => {
                if !raise {
                    plan.after
                        .retain(|step| !matches!(step, Step::Raise { .. }));
                }
                self.carry_out(plan)
            }
            Err(Refusal::Beep | Refusal::Stale) => {
                crate::sheets::beep();
                false
            }
            Err(Refusal::Quiet) => false,
        }
    }

    /// Every window as a move sees it ([`TerminalWindow::picture`]).
    fn world(&self) -> Vec<moves::Window> {
        self.windows()
            .iter()
            .map(|window| window.picture())
            .collect()
    }

    /// **The applier of a plan.** Its steps go through the window appliers in
    /// order, the panes and tabs a step takes out held here until a later step
    /// puts them in, so nothing closes on the way; then — unless panes failed to
    /// land — the steps that follow, the record Undo Move keeps (last: a tab
    /// leaving its window drops the one there was) and a layout edge. `true` if
    /// the move was made.
    fn carry_out(&self, plan: Plan) -> bool {
        let mut hands = Hands::default();
        for step in plan.steps {
            if !self.take_step(step, &mut hands) {
                return false;
            }
        }
        for window in &hands.retitle {
            window.refresh_title();
        }
        if hands.failed {
            return false;
        }
        debug_assert!(
            hands.panes.is_empty() && hands.tabs.is_empty(),
            "every pane and tab a plan takes out it puts somewhere"
        );
        for step in plan.after {
            self.take_step(step, &mut hands);
        }
        if let Some(record) = plan.undo {
            self.remember_undo(record);
        }
        self.layout_changed();
        true
    }

    /// One step of a plan ([`Step`]) through its applier; `false` if what it
    /// names is gone and the plan cannot go on.
    fn take_step(&self, step: Step, hands: &mut Hands) -> bool {
        match step {
            Step::ReleasePane { window, tab, pane } => {
                let released = self
                    .window(window)
                    .and_then(|window| window.release_pane(tab, pane));
                hands.panes.extend(released.clone());
                released.is_some()
            }
            Step::ReleaseTab { window, tab } => {
                let released = self
                    .window(window)
                    .and_then(|window| window.release_tab(tab));
                hands.tabs.extend(released.clone());
                released.is_some()
            }
            Step::Unpack { window, tab } => {
                let Some(index) = hands.tabs.iter().position(|held| held.id() == tab) else {
                    return false;
                };
                let unpacked = hands.tabs.remove(index);
                hands.panes.extend(unpacked.drain());
                if let Some(window) = self.window(window) {
                    window.retire(unpacked);
                }
                true
            }
            Step::Fold { window, tab, into } => {
                let Some(window) = self.window(window) else {
                    return false;
                };
                let Some(taken) = window.fold_tab(tab, into) else {
                    return false;
                };
                hands.panes.extend(taken);
                hands.retitle.push(window);
                true
            }
            Step::AdoptPanes { window, tab, tree } => {
                let (Some(window), Some(into)) = (self.window(window), self.tab(tab)) else {
                    return false;
                };
                let panes = std::mem::take(&mut hands.panes);
                let landed = window.adopt_pane(&into, &panes, tree);
                debug_assert!(
                    landed,
                    "the planned tree holds the target's panes and these"
                );
                hands.failed |= !landed;
                true
            }
            Step::NewTab { window, tab, gap } => {
                let (Some(window), Some(pane)) = (self.window(window), hands.panes.pop()) else {
                    return false;
                };
                window.new_tab_of(&pane, tab, gap);
                true
            }
            Step::Wrap { window, tab } => {
                let Some(pane) = hands.panes.pop() else {
                    return false;
                };
                let edge = self.settings().content_edge;
                hands.tabs.push(TerminalTab::around(
                    self.mtm(),
                    tab,
                    window,
                    &pane,
                    Some(edge),
                ));
                true
            }
            Step::AdoptTab { window, tab, slot } => {
                let Some(index) = hands.tabs.iter().position(|held| held.id() == tab) else {
                    return false;
                };
                let Some(window) = self.window(window) else {
                    return false;
                };
                let placement = match slot {
                    Slot::At(gap) => Placement::At(gap),
                    Slot::End => Placement::End,
                };
                window.adopt_tab(&hands.tabs.remove(index), placement);
                hands.retitle.push(window);
                true
            }
            Step::OpenWindow {
                window,
                from,
                tab,
                at,
            } => {
                let Some(index) = hands.tabs.iter().position(|held| held.id() == tab) else {
                    return false;
                };
                let Some(from) = self.window(from) else {
                    return false;
                };
                let at = at.map(|(x, y)| NSPoint::new(x, y));
                self.open_window_around(&from, hands.tabs.remove(index), at, window);
                true
            }
            Step::OpenHotkeyWindow { window, from, tab } => {
                let Some(index) = hands.tabs.iter().position(|held| held.id() == tab) else {
                    return false;
                };
                let Some(from) = self.window(from) else {
                    return false;
                };
                self.open_hotkey_window_around(&from, hands.tabs.remove(index), window);
                true
            }
            Step::MoveTab { window, tab, index } => {
                if let Some(window) = self.window(window) {
                    window.move_tab(tab, index);
                }
                true
            }
            Step::Dissolve { window, tab } => {
                let Some(taken) = self
                    .window(window)
                    .and_then(|window| window.dissolve_tab(tab))
                else {
                    return false;
                };
                hands.panes.extend(taken);
                true
            }
            Step::Reshape {
                window,
                tab,
                tree,
                name,
                cards,
            } => {
                if let Some(window) = self.window(window) {
                    let layers = bt_shell_common::floating::Layers { flat: tree, cards };
                    window.reshape_tab(tab, layers, name, &mut hands.panes);
                }
                true
            }
            Step::PutStrip {
                window,
                order,
                groups,
            } => {
                if let Some(window) = self.window(window) {
                    window.put_strip(order, groups);
                }
                true
            }
            Step::Regroup {
                window,
                tabs,
                target,
            } => {
                if let Some(window) = self.window(window) {
                    window.regroup(&tabs, target);
                }
                true
            }
            Step::MoveGroup { window, group, to } => {
                if let Some(window) = self.window(window) {
                    window.move_group(group, to);
                }
                true
            }
            Step::Fit { window, tab } => {
                if let Some(window) = self.window(window) {
                    window.fit_tab(tab);
                }
                true
            }
            Step::Undone { window } => {
                if let Some(window) = self.window(window) {
                    window.undone();
                }
                true
            }
            Step::CloseIfEmptied { window } => {
                if let Some(window) = self.window(window) {
                    self.close_if_emptied(&window);
                }
                true
            }
            Step::Raise { window } => {
                if let Some(window) = self.window(window) {
                    window.select();
                }
                true
            }
            Step::Select { window, tab } => {
                if let Some(window) = self.window(window) {
                    window.select_tab(tab);
                }
                true
            }
            Step::Focus { window, tab, pane } => {
                if let Some(window) = self.window(window)
                    && let Some(into) = window.tab(tab)
                    && let Some(focused) = into.container().pane(pane)
                {
                    if window.is_selected(tab) {
                        into.focus_pane(&focused);
                    } else {
                        into.pane_focused(pane);
                    }
                }
                true
            }
            Step::Pulse { window, tab } => {
                if let Some(window) = self.window(window) {
                    window.bar().pulse(tab);
                }
                true
            }
        }
    }

    /// The terminal window that is under the screen point `screen`, the one in front
    /// where several are: what a carried pane or tab is over when it has left its own
    /// window. A window of ours with a panel or the Settings window above it is still
    /// the answer (those are not drop targets and do not hide one).
    pub(crate) fn window_at(&self, screen: NSPoint) -> Option<Retained<TerminalWindow>> {
        let numbers = NSWindow::windowNumbersWithOptions(NSWindowNumberListOptions(0), self.mtm())?;
        let windows = self.windows();
        numbers.iter().find_map(|number| {
            windows
                .iter()
                .find(|window| window.ns_window().windowNumber() == number.integerValue())
                .filter(|window| {
                    let ns = window.ns_window();
                    ns.isVisible() && crate::tab_bar::contains(ns.frame(), screen)
                })
                .cloned()
        })
    }

    /// [`Self::window_at`] for a carried pane or tab that **lands**: the hotkey window takes
    /// what is let go on it while it is in sight — a window of the screen like any other, and
    /// the move is the one every way into it comes to ([`moves::Move::TabToHotkeyWindow`]) —
    /// and not while it is on its way out or away (a window that slides out is still ordered
    /// in for the length of the slide, and what went there would be where nobody looks). The
    /// window the carry started in is always the answer: inside it everything works as in any
    /// window.
    pub(crate) fn drop_window_at(
        &self,
        screen: NSPoint,
        from: u64,
    ) -> Option<Retained<TerminalWindow>> {
        self.window_at(screen)
            .filter(|window| window.takes_drop_from(from))
    }

    /// **The applier: a window around a tab** ([`moves::Step::OpenWindow`]):
    /// window `id` around `moved`, a tab that has left `from` — the size and
    /// place `from` has, or those of ⌘N when `from` is the hotkey window (or, with `at`, its
    /// title row under that screen point), `from`'s side column width, the theme of its focused pane, shown and brought up
    /// ([`TerminalWindow::show_arrived`]). No shell is started or told to end.
    /// A layout edge.
    fn open_window_around(
        &self,
        from: &TerminalWindow,
        moved: Retained<TerminalTab>,
        at: Option<NSPoint>,
        id: u64,
    ) {
        let theme = moved
            .focused_pane()
            .session()
            .map_or_else(|| self.resolve_theme(), |session| session.theme());
        // A window cascades from the one it left. The hotkey window's corner is no place to
        // start from (it may be a strip along the bottom or the right of a screen): from the
        // front normal window, or the middle of the screen when there is none.
        let front = from
            .is_hotkey()
            .then(|| self.first_normal_window())
            .flatten();
        let after = if from.is_hotkey() {
            front.as_deref()
        } else {
            Some(from)
        };
        // The hotkey window's size and place are a strip along the edge of a screen (or the middle
        // of one): not what a normal window is born with. **A tab that leaves it gets what ⌘N
        // gives** — the first size and the cascade — and, dragged out, its title row under the
        // pointer ([`moves::Move::TabToNewWindow`]).
        let source = if from.is_hotkey() {
            window::initial_rect()
        } else {
            from.ns_window().frame()
        };
        let frame = match at {
            Some(at) => {
                // The pointer lands in the middle of the title row, the window's one copy of it;
                // with the tabs at the side, on the middle of the column's first row, the tab it
                // carries.
                let row = from.title_row();
                let (grab_x, grab_y) = if window::tabs_at_side(self.mtm()) {
                    // The first row's own place in the column's layout, not a copy of it.
                    let column = tabs::Side {
                        width: from.column_width(),
                        height: source.size.height,
                        top: row,
                        count: 1,
                        scroll: 0.0,
                        warning: false,
                        tally: false,
                        corner: 0.0,
                        lights: true,
                    }
                    .layout();
                    column
                        .rows
                        .first()
                        .map_or((column.width / 2.0, row), |first| {
                            (first.x + first.width / 2.0, first.y + first.height / 2.0)
                        })
                } else {
                    (source.size.width / 2.0, row / 2.0)
                };
                let wanted = Frame {
                    x: at.x - grab_x,
                    y: at.y + grab_y - source.size.height,
                    width: source.size.width,
                    height: source.size.height,
                };
                let placed = clamp_frame(wanted, &self.visible_frames());
                Some(NSRect::new(
                    NSPoint::new(placed.x, placed.y),
                    NSSize::new(placed.width, placed.height),
                ))
            }
            None if from.is_hotkey() => None,
            None => Some(source),
        };
        let window = TerminalWindow::with_tab(
            self.mtm(),
            id,
            (None, None),
            from.run(),
            moved,
            frame,
            from.side_width(),
        );
        window.set_notice(&self.ivars().notices.borrow().subtitle());
        self.ivars().windows.borrow_mut().push(window.clone());
        window.set_theme(theme);
        window.set_content_edge(self.settings().content_edge);
        match (at, frame) {
            (Some(_), Some(frame)) => window.show_at(frame),
            _ => window.show_after(after),
        }
        if self.ivars().run.is_some() {
            window.float_for_timed_run();
        }
        window.show_arrived();
        self.layout_changed();
    }

    /// A move is done and can be taken back: this is the one step Undo Move
    /// has ([`Record`]), replacing the last. Written by the move that ends,
    /// after its last layout edge.
    pub(crate) fn remember_undo(&self, record: Record) {
        self.ivars().undo.replace(Some(record));
    }

    /// The tab list changed in a way the record does not know — adding,
    /// closing, naming, reordering, a tab leaving or joining a window (not
    /// selecting: the picture carries the selection and puts it back):
    /// the record is no longer a picture of what is there, and Undo Move
    /// goes grey. (A pane that closed or was born since is found out by the
    /// record's own question, [`Self::undo_ready`], since nothing of the tab
    /// list announces it.)
    pub(crate) fn forget_undo(&self) {
        self.ivars().undo.replace(None);
    }

    /// The group `group` of window `window` was named `name` in the field it was born with
    /// ([`TerminalWindow::name_new_group`]): the record of the move that made it carries the
    /// name where an earlier picture knew the group ([`Record::named`]) and stands.
    pub(crate) fn name_in_undo(&self, window: u64, group: crate::groups::GroupId, name: &str) {
        if let Some(record) = self.ivars().undo.borrow_mut().as_mut() {
            record.named(window, group, name);
        }
    }

    /// Window `id` is gone: a record that names it is dropped.
    fn forget_undo_of(&self, id: u64) {
        let named = self
            .ivars()
            .undo
            .borrow()
            .as_ref()
            .is_some_and(|record| record.involves(id));
        if named {
            self.forget_undo();
        }
    }

    /// Whether Undo Move can act: there is a record, the key window is one of
    /// the windows it names and not editing text, and the picture is still true. A record whose
    /// picture is not (a pane closed or was born since) is dropped here, the
    /// first time anyone asks.
    fn undo_ready(&self) -> bool {
        let Some(key) = self.key_window() else {
            return false;
        };
        // A field being edited (the search panel, a tab's name) has ⌘Z to
        // itself: typing never moves a split. So has a program's view that has the
        // keyboard, and an editor of a page that has it: Undo is Edit's, and Edit is
        // the content's. Where the keyboard is, not which pane is focused: a pane that
        // shows a view while the keyboard is elsewhere (the tab bar, a field of the
        // window) has no ⌘Z of its own to keep.
        let window = key.ns_window();
        let editing = window
            .firstResponder()
            .is_some_and(|responder| responder.isKindOfClass(NSText::class()));
        // Whether Undo is the content's is the shortcut table's word, as for every key the
        // view is kept from.
        let content =
            bt_shell_common::shortcuts::by_id("undoMove").is_some_and(|command| command.content);
        let in_content = crate::pencere_view::keyboard_in_view(window)
            || crate::native_page::keyboard_in_page_editor(window);
        if undo_is_not_ours(editing, content && in_content) {
            return false;
        }
        let stale = match self.ivars().undo.borrow().as_ref() {
            None => return false,
            Some(record) if moves::standing(&self.world(), record) => {
                return record.involves(key.id());
            }
            Some(_) => true,
        };
        if stale {
            self.forget_undo();
        }
        false
    }

    /// Edit ▸ Undo Move: the picture of the last move goes back, as one step
    /// with one layout edge — what that comes to is the planner's
    /// ([`Move::Undo`]), carried out through the appliers the moves are made
    /// of. There is no redo: the record is taken, and what follows is a new
    /// layout. A picture no longer true beeps and goes; nothing moves while a
    /// window of the record holds a question of its own (a beep, like a
    /// selection would), and the record stays.
    fn undo_move(&self) {
        let Some(record) = self.ivars().undo.take() else {
            return;
        };
        let wanted = Move::Undo {
            record: record.clone(),
        };
        match moves::plan(&self.world(), wanted, self) {
            Ok(plan) => {
                self.carry_out(plan);
            }
            Err(Refusal::Beep) => {
                crate::sheets::beep();
                self.ivars().undo.replace(Some(record));
            }
            Err(Refusal::Stale) => crate::sheets::beep(),
            Err(Refusal::Quiet) => {}
        }
    }

    /// The window that holds tab `tab` now.
    pub(crate) fn window_holding(&self, tab: u64) -> Option<Retained<TerminalWindow>> {
        self.windows()
            .into_iter()
            .find(|window| window.index_of(tab).is_some())
    }

    /// A tab carried out of its strip is in a session ([`crate::tab_drag`]); its source is kept
    /// until the session's end is carried out ([`AppDelegate::tab_drag_ended`]).
    pub(crate) fn hold_tab_drag(&self, source: Retained<TabDragSource>) {
        self.ivars().tab_drag.replace(Some(source));
    }

    /// What is carried was let go on window `onto`'s bar with the decision `landed`
    /// ([`Landed`]); carried out when the session ends ([`AppDelegate::tab_drag_ended`]).
    pub(crate) fn tab_dropped(&self, onto: u64, landed: Landed) {
        self.ivars().tab_drop.replace(Some((onto, landed)));
    }

    /// The carried tabs' or group's session ended at screen point `at` with `operation`,
    /// `taken_back` if the user ended it with Esc ([`crate::tab_drag::TabDragSource`]). Carried
    /// out one main-queue turn later, outside AppKit's teardown of the session: a drop on a bar
    /// lands what was carried where it was let go ([`AppDelegate::land`]); a drop on nothing
    /// makes it a window there; what is taken back stays where it is.
    pub(crate) fn tab_drag_ended(
        &self,
        carried: Carried,
        at: NSPoint,
        operation: NSDragOperation,
        taken_back: bool,
    ) {
        let dropped = self.ivars().tab_drop.take();
        let detach = dropped.is_none() && operation == NSDragOperation::None && !taken_back;
        // The state is taken a turn later with the rest.
        DispatchQueue::main().exec_async(move || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            let Some(app) = delegate(mtm) else {
                return;
            };
            // The session is over; its source may go.
            drop(app.ivars().tab_drag.take());
            // Over panes, a drop on nothing is the block's — of one tab: several
            // tabs and a group have no block to merge. The block lands where the pointer let go,
            // as the regions it showed were read.
            let merge = app.tab_merge_take();
            let sprung = merge.as_ref().map(Merge::elsewhere).unwrap_or_default();
            let end = match carried.lone() {
                Some(tab) => app.tab_merge_end(merge, tab, NSEvent::mouseLocation(), detach),
                None => End::Free,
            };
            // A carry that came to nothing puts back what a wait on a chip opened in another
            // window (its own window's is the carried tab again, `tab_merge_end`'s).
            if dropped.is_none() && end != End::Merged && !(detach && end == End::Free) {
                for (window, before) in sprung {
                    if let Some(window) = app.window(window)
                        && window.index_of(before).is_some()
                    {
                        window.select_tab(before);
                    }
                }
            }
            if let Some(from) = app.window(carried.window()) {
                from.bar().drag_ended();
            }
            match dropped {
                Some((onto, landed)) => {
                    if let Some(onto) = app.window(onto) {
                        app.land(&carried, &onto, landed);
                    }
                }
                None if detach && end == End::Free => app.detach(&carried, at),
                None => {}
            }
            // The room a carried tab made on a bar closes, and the line that marked a place goes —
            // where it landed the window already took it in, and where it did not (a refusal, a
            // vow taken back) this does.
            for window in app.windows() {
                window.bar().clear_drop();
            }
        });
    }

    /// What was carried lands on window `onto` as `landed` says
    /// ([`Landed`]): the planner's moves ([`Move::TabToTab`], [`Move::TabsToWindow`],
    /// [`Move::RegroupTabs`], [`Move::GroupToWindow`], [`Move::MoveGroup`]), each undone with
    /// Undo Move.
    fn land(&self, carried: &Carried, onto: &TerminalWindow, landed: Landed) {
        match (carried, landed) {
            (Carried::Tabs { tabs, .. }, Landed::Merge(into)) => {
                if let [tab] = tabs.as_slice() {
                    self.make_move(Move::TabToTab {
                        tab: *tab,
                        into,
                        place: Joins::Beside(Direction::Right),
                    });
                }
            }
            (Carried::Tabs { tabs, .. }, Landed::Strip(landing)) => {
                if let [tab] = tabs.as_slice() {
                    self.land_tab(*tab, onto, landing);
                }
            }
            (Carried::Tabs { window, tabs }, Landed::Tabs(target)) => {
                let moved = self.make_move(Move::TabsToWindow {
                    window: *window,
                    tabs: tabs.clone(),
                    into: onto.id(),
                    target,
                });
                // Rows picked together were carried: they have been put, and are picked no more.
                if let Some(from) = moved.then(|| self.window(*window)).flatten() {
                    from.bar().drop_picks();
                }
            }
            (Carried::Group { window, group }, Landed::Group(to)) => {
                self.make_move(Move::GroupToWindow {
                    window: *window,
                    group: *group,
                    into: onto.id(),
                    to,
                });
            }
            // A bar decides what it takes of what is carried; the others are no landing.
            _ => {}
        }
    }

    /// What was carried was let go over nothing of ours, at screen point `at`: it becomes a window
    /// there — a tab as it is, several tabs and a group as [`Move::TabsToNewWindow`] and
    /// [`Move::GroupToNewWindow`] say (the group under its name).
    fn detach(&self, carried: &Carried, at: NSPoint) {
        let at = Some((at.x, at.y));
        match carried {
            Carried::Tabs { tabs, .. } if tabs.len() == 1 => {
                self.make_move(Move::TabToNewWindow { tab: tabs[0], at });
            }
            Carried::Tabs { window, tabs } => {
                let moved = self.make_move(Move::TabsToNewWindow {
                    window: *window,
                    tabs: tabs.clone(),
                    at,
                });
                if let Some(from) = moved.then(|| self.window(*window)).flatten() {
                    from.bar().drop_picks();
                }
            }
            Carried::Group { window, group } => {
                self.make_move(Move::GroupToNewWindow {
                    window: *window,
                    group: *group,
                    at,
                });
            }
        }
    }

    /// A carried tab lands on window `onto`'s strip ([`crate::tabs::Landing`]): in its own
    /// window it takes its place, in another it leaves its window as itself and joins at the
    /// place, and the window it left closes if that was its last tab — what that comes to is
    /// the planner's ([`Move::TabToStrip`]). Nothing moves between windows while either holds
    /// a question of its own (a beep).
    fn land_tab(&self, tab: u64, onto: &TerminalWindow, landing: Landing) {
        let Some(from) = self.window_holding(tab) else {
            return;
        };
        let (window, index) = match landing {
            Landing::Reorder(index) => (from.id(), index),
            Landing::Join(index) if from.id() != onto.id() => (onto.id(), index),
            // A join on its own window is a reorder; the bar says so, not this.
            Landing::Join(_) => return,
        };
        self.make_move(Move::TabToStrip { tab, window, index });
    }

    /// A window a move left without a tab closes, out of the list first as in
    /// [`Self::merge_all_windows`]: it holds no tab, so no shell ends with it. `true` if it
    /// closed.
    fn close_if_emptied(&self, window: &TerminalWindow) -> bool {
        if window.tab_count() > 0 {
            return false;
        }
        // A hotkey window whose only tab went to another window of bateri: that window is where
        // the person goes, not back to the application they came from.
        window.hotkey_forget_previous();
        self.unlist_window(window.id());
        window.close();
        true
    }

    /// Merge All Windows: every other terminal window's tabs, in strip order,
    /// join the key window's at its end, the key window's selection staying
    /// where it was; each emptied window closes — it holds no tab, so no shell
    /// ends with it ([`Move::MergeAllWindows`]). Nothing moves if any of the
    /// windows holds a question of its own (a beep).
    pub(crate) fn merge_all_windows(&self) {
        // The target is a normal window: the hotkey window is neither merged into nor from.
        let Some(into) = self
            .key_window()
            .filter(|window| !window.is_hotkey())
            .or_else(|| {
                self.front_terminal_window()
                    .and_then(|window| self.window_owning(&window))
            })
        else {
            return;
        };
        self.make_move(Move::MergeAllWindows { into: into.id() });
    }

    /// The bar's `+` in window `window` (`tab_bar::TabBar`): ⌘T's job there.
    pub(crate) fn new_tab_in(&self, window: u64) {
        if let Some(window) = self.window(window) {
            self.open_window_or_report(Some(&window), Opening::Tab);
        }
    }

    /// A new tab in a group of its own in `window`, named for the folder the tab on screen stands
    /// in, after the other groups: Shell ▸ New Group and the group list's last row.
    pub(crate) fn new_group_in(&self, window: &TerminalWindow) {
        let name = window.new_group_name(None);
        self.new_tab_seated(window.id(), Seat::New(name));
        // Born with its name field open, to be said better than the folder's.
        window.rename_shown_group();
    }

    /// A new tab in window `window` at `seat` among its groups — ⌘T's job (the tab inherits from
    /// the one on screen, a remote host included) with the place named: the `+` of a group's
    /// header, Shell ▸ New Ungrouped Tab, ⌃⌘0 with no ungrouped tab, Shell ▸ New Group.
    pub(crate) fn new_tab_seated(&self, window: u64, seat: Seat) {
        self.new_tab_started(window, seat, None);
    }

    /// [`Self::new_tab_seated`] with where the shell starts and what waits on its line chosen
    /// ([`Start`]; the palette's folders and servers): a local tab, beside the one on screen
    /// when `seat` says so.
    pub(crate) fn new_tab_started(&self, window: u64, seat: Seat, start: Option<&Start>) {
        let Some(window) = self.window(window) else {
            return;
        };
        if let Err(e) = self.open_tab(&window, Opening::Tab, &seat, start) {
            eprintln!("bateri: {e}");
        }
    }

    /// The new pane's birth package and its theme — the single source
    /// for both the window-spawning path and splitting. All inputs are here, the pane
    /// does not reach into `AppDelegate`. The pane identity comes from the same counter as
    /// windows' and tabs' (one namespace); its owner is tab `tab`'s [`TabHost`].
    ///
    /// `from` is the source of inheritance (the focused pane): the OSC 7 directory (home
    /// if none), the point-size delta, the theme and the remote line ([`initial_line`]);
    /// without `from` the theme is resolved from settings. `start` names a folder and a line the
    /// palette chose instead ([`Start`]). The integration is asked **once**
    /// and gives both answers at once (environment + dock share).
    fn pane_launch(
        &self,
        tab: u64,
        from: Option<&TerminalPane>,
        opening: Opening,
        start: Option<&Start>,
    ) -> (embed::Config, Theme) {
        self.pane_launch_as(tab, from, opening, start, self.next_id())
    }

    /// [`Self::pane_launch`] for a pane whose id is already chosen: a pane whose place was decided
    /// before it was born (the tree it joins names it).
    pub(crate) fn pane_launch_as(
        &self,
        tab: u64,
        from: Option<&TerminalPane>,
        opening: Opening,
        start: Option<&Start>,
        id: u64,
    ) -> (embed::Config, Theme) {
        let session = from.and_then(|from| from.session());
        let theme = session.map_or_else(|| self.resolve_theme(), |session| session.theme());
        let dir = start
            .and_then(|start| start.directory.clone())
            .or_else(|| session.and_then(|session| session.working_directory()))
            .or_else(child::working_directory);
        let runs = start.map_or_else(PaneRuns::default, |start| start.runs.clone());
        let integration = launch::integration_for(&runs, |shell| self.shell_integration_of(shell));
        // A pane that shows a terminal a server keeps: the new pane's first program is
        // the same `ssh`, and the terminal it asks for starts in the same folder there.
        let served = from.and_then(TerminalPane::server_target);
        let held = held_start(
            opening,
            start,
            served.is_some(),
            served.as_ref().map(|(_, target, _)| target),
            &integration.env,
        );
        let initial = if let Some(held) = &held {
            // A terminal that exists starts where it is; only a new one is asked for a folder.
            // A program's pane has its folder with it ([`ProgramStart::directory`]).
            if held.resume.is_none()
                && start.is_none_or(|start| start.program.is_none())
                && let Some(dir) =
                    session.and_then(|session| start_directory(session.remote_link_directory()))
            {
                crate::hold_service::expect_directory(id, dir);
            }
            None
        } else {
            first_input(
                opening,
                session.and_then(|session| session.remote_line()),
                start,
            )
            .0
        };
        let config = embed::Config {
            id,
            host: Rc::new(TabHost::new(tab)),
            identity: self.ivars().identity.clone(),
            settings: self.settings().clone(),
            theme,
            working_directory: dir,
            initial_input: initial,
            uuid: start.and_then(|start| start.uuid.clone()),
            replay: None,
            zoom: from.map_or_else(Zoom::default, TerminalPane::zoom),
            masters: self.ivars().masters.clone(),
            integration,
            reduce_motion: self.reduce_motion(),
            smooth_scroll: self.smooth_scroll(),
            scrollbar: self.scrollbar_mode(),
            run: self.ivars().run,
            stats: self.stats(),
            held,
            env: launch::shell_env(&runs),
            runs,
            program: start.and_then(|start| start.program.clone()),
            tool: start.and_then(|start| start.tool),
        };
        (config, theme)
    }

    /// ⌘D / ⇧⌘D (`TerminalWindow`'s `splitRight:`/`splitDown:`, through
    /// [`TerminalTab::split`]): a new pane next to `from` in `tab`, with
    /// `from`'s inheritance ([`Opening::Split`]). The error goes to
    /// stderr; the tab stays open — the other panes' shells must not die because a new one
    /// could not be born.
    pub(crate) fn open_split(
        &self,
        tab: &TerminalTab,
        from: &TerminalPane,
        axis: Axis,
        start: Option<&Start>,
    ) {
        let (launch, _) = self.pane_launch(tab.id(), Some(from), Opening::Split, start);
        if let Err(e) = tab.add_pane(self.mtm(), launch, from.id(), axis) {
            eprintln!("bateri: {e}");
        }
    }

    /// Window ▸ New Floating Pane (`TerminalWindow`'s `newFloatingPane:`, through
    /// [`TerminalTab::new_floating`]): a new pane floating in `tab`, with `from`'s inheritance
    /// ([`Opening::Split`]) as a split has. The error goes to stderr; the tab stays open.
    pub(crate) fn open_floating(&self, tab: &TerminalTab, from: &TerminalPane) {
        let (launch, _) = self.pane_launch(tab.id(), Some(from), Opening::Split, None);
        if let Err(e) = tab.add_floating(self.mtm(), launch, None, None) {
            eprintln!("bateri: {e}");
        }
    }

    /// A new window or tab derived from the active window (⌘N, ⌘T, ⌥⌘T).
    fn open_from_key_window(&self, opening: Opening) {
        let from = self.key_window();
        self.open_window_or_report(from.as_deref(), opening);
    }

    /// A new tab ([`AppDelegate::open_tab`]) or window
    /// ([`AppDelegate::open_window`]), with the error to stderr — the path of
    /// ⌘N/⌘T/`+`/Dock. A tab request with a window is a tab in it, and so
    /// is ⌘N when the system prefers tabs ([`prefers_tabs`]); otherwise a
    /// window. The process does **not** exit: the other windows' shells must
    /// not die because a new one could not be born (only the first window
    /// exits, `didFinishLaunching`).
    fn open_window_or_report(&self, from: Option<&TerminalWindow>, opening: Opening) {
        let result = match from {
            Some(from) if opening != Opening::Window || prefers_tabs(self.mtm(), from) => {
                self.open_tab(from, opening, &Seat::Beside, None)
            }
            _ => self.open_window(from, opening).map(drop),
        };
        if let Err(e) = result {
            eprintln!("bateri: {e}");
        }
    }

    /// Launch's first windows: the saved session if at least one of its
    /// windows comes back, otherwise today's single window. The gate order is
    /// [`AppDelegate::take_saved`]'s.
    ///
    /// A launch with ⇧ held ([`shift_held_at_launch`]) skips it: the saved
    /// session is not read, and while terminals wait to be shown it is not written
    /// over either (the next launch shows them); otherwise the directory's lock
    /// is taken for the save at quit.
    fn restore_or_open(&self) -> Result<(), String> {
        let opened = self.restore_or_open_windows();
        let skipping = self.ivars().skip_restore.get();
        // The first windows are built and every pane of them has asked for its terminal. What
        // the bateri before left on this Mac and none of them shows is a program the user did not
        // close: once this Mac's account is there it is shown again, in tabs of its own
        // ([`AppDelegate::show_unshown_terminals`]) — never ended, whatever became of the layout
        // that named it. Not when this launch skipped the save (⇧ at launch leaves the terminals
        // for the next), and not in a bateri that does not hold the session directory (a second
        // instance of the bundle: the first one's terminals are its own).
        if opened.is_ok() && !skipping && self.ivars().restore_lock.borrow().is_some() {
            self.show_unshown_when_ready();
        }
        opened
    }

    /// [`AppDelegate::show_unshown_terminals`], once this Mac's account is there.
    fn show_unshown_when_ready(&self) {
        crate::hold_service::when_local(|ready| {
            if !ready {
                return;
            }
            DispatchQueue::main().exec_async(|| {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(app) = delegate(mtm) {
                    app.show_unshown_terminals();
                }
            });
        });
    }

    /// The terminals of this Mac that are meant to live and that no pane shows now
    /// ([`crate::hold_service::unshown_local`]) come back as tabs of the front window, one each,
    /// with what runs in them as it is: a pane is born for each, its terminal named to it in the
    /// ledger first, so that the pane finds the terminal instead of making one. What leaves a
    /// terminal like that is a layout that was lost or could not be read, a tab that could not be
    /// built, and a pane that came back before this Mac's account was there and is an ordinary
    /// shell — that pane stays, and the terminal it did not get is shown beside it. The first of
    /// them is selected, so that what came back is seen.
    fn show_unshown_terminals(&self) {
        if self.is_terminating() || self.ivars().restore_lock.borrow().is_none() {
            return;
        }
        let shown: Vec<PaneUuid> = self
            .all_panes()
            .iter()
            .filter(|pane| pane.keeps_local_terminal())
            .map(|pane| pane.uuid().clone())
            .collect();
        let terminals = crate::hold_service::unshown_local(&shown);
        if terminals.is_empty() {
            return;
        }
        // A pane that is open keeps what it shows: one that came back as an ordinary shell runs a
        // pipe of its own to the server's terminal its old terminal of this Mac showed.
        let open: Vec<PaneUuid> = self
            .all_panes()
            .iter()
            .filter(|pane| !pane.is_closed())
            .map(|pane| pane.uuid().clone())
            .collect();
        let panes = terminals
            .iter()
            .map(|terminal| {
                let uuid = crate::pane::new_pane_uuid();
                // What the pane that did not come back carried goes with its terminal of this
                // Mac: the server's terminal the pipe in it shows is the new pane's to show.
                if let Some(before) = crate::hold_service::local_pane_of(terminal)
                    && !open.contains(&before)
                {
                    crate::hold_service::rehome(&before, &uuid);
                }
                crate::hold_service::register_local(&uuid, terminal);
                SavedPane {
                    uuid,
                    dir: None,
                    zoom_steps: 0,
                    remote_line: None,
                    kept: None,
                    history: false,
                    runs: PaneRuns::UserShell,
                }
            })
            .collect();
        let app = NSApplication::sharedApplication(self.mtm());
        let into = app
            .keyWindow()
            .into_iter()
            .chain(app.mainWindow())
            .find_map(|window| self.window_owning(&window))
            .or_else(|| {
                self.front_terminal_window()
                    .and_then(|window| self.window_owning(&window))
            })
            .or_else(|| self.pane_window())
            .or_else(|| self.open_window(None, Opening::Window).ok());
        let frame = into.as_ref().map_or(
            Frame {
                x: 0.0,
                y: 0.0,
                width: 900.0,
                height: 600.0,
            },
            |window| {
                let rect = window.ns_window().frame();
                Frame {
                    x: rect.origin.x,
                    y: rect.origin.y,
                    width: rect.size.width,
                    height: rect.size.height,
                }
            },
        );
        let Some(saved) = SavedWindow::of_panes(panes, frame) else {
            return;
        };
        let screens = self.visible_frames();
        let Some((window, tabs)) = self.restore_window(&saved, &screens, into) else {
            return;
        };
        if let Some(&(_, first)) = tabs.first() {
            window.select_tab(first);
        }
        eprintln!(
            "bateri: {} of {} terminal(s) of this Mac that no pane showed came back as tabs",
            tabs.len(),
            terminals.len()
        );
    }

    /// [`AppDelegate::restore_or_open`]'s body: the windows.
    fn restore_or_open_windows(&self) -> Result<(), String> {
        // The session directory's lock is the first instance of the bundle's: a second one
        // shares the ledger but owns nothing of it, and decides nothing about what the bateri
        // before left.
        let lock = self.restore_lock();
        // The numbers of windows, groups and tabs ([`ids`]) live in the same directory and go on
        // from where the launches before stopped, whether or not this launch reads the layout.
        // An instance without the lock owns nothing there and counts in memory.
        if let Some(lock) = lock.as_ref() {
            self.ivars().ids.replace(ids::Counters::open(lock.dir()));
        }
        // A launch is marked as running until it quits cleanly, and one that reads the session is
        // counted until it settles: the launches before it that read it and never settled say
        // how much of it is read again, and a marker still running says that the bateri before
        // did not quit at all.
        let mut unexpected = false;
        if let Some(lock) = lock.as_ref() {
            let counted = !self.ivars().skip_restore.get();
            let before = restore::begin_launch(lock, counted);
            self.ivars()
                .attempt_dir
                .replace(Some(lock.dir().to_owned()));
            unexpected = before.unexpected;
            if counted {
                match restore::attempt_mode(before.count) {
                    restore::AttemptMode::Normal => {}
                    restore::AttemptMode::Safe => {
                        eprintln!(
                            "bateri: the launch before did not settle; its terminals come back \
                             without their past"
                        );
                        self.ivars().safe_restore.set(true);
                        crate::hold_service::without_past();
                    }
                    restore::AttemptMode::GiveUp => {
                        eprintln!(
                            "bateri: the two launches before did not settle; the saved windows \
                             wait for the person to open them"
                        );
                        // Nothing of the session is read, so nothing of it can crash this launch:
                        // the next one reads it all again, its views behind their cards (or the
                        // person opens it now: `open_given_up_windows`).
                        restore::settle_attempt(lock);
                        self.ivars().skip_restore.set(true);
                        self.ivars().gave_up.set(true);
                    }
                }
            }
        }
        // `keep_running = "update"`: a crash leaves the terminals kablo keeps behind and this
        // launch ends them, unless the programs came over (an update's relaunch, which wrote
        // that it was, or the update of the bateri before kablo, whose holder was waiting):
        // those are still shown, not left. An update's relaunch is no unexpected quit either.
        let by_update =
            lock.is_some() && (crate::hold_service::arrived_by_update() || self.ivars().old_update);
        if lock.is_some() && quit::ends_leftovers(self.settings().keep_running, by_update) {
            crate::hold_service::end_leftovers();
        }
        // Said before the first pane is made: the views that were open wait for the person when
        // the bateri before did not quit cleanly.
        crate::hold_service::set_unexpected_launch(restore::follows_unexpected_quit(
            unexpected, by_update,
        ));
        if self.ivars().skip_restore.get() {
            // The terminals that wait to be shown are named by the saved session, which this
            // launch does not read: it must not write a session of its own over it, or the
            // next launch would find them nobody's. A launch that gave the session up never
            // writes one, whatever it runs (a session of server terminals has none of this Mac's
            // in the ledger, and was written over by the empty window): the person opens it.
            let lock =
                lock.filter(|_| !self.ivars().gave_up.get() && !crate::hold_service::keeps_local());
            self.ivars().restore_lock.replace(lock);
            let window = self.open_window(None, Opening::Window);
            if self.ivars().gave_up.get()
                && let Ok(window) = &window
            {
                crate::apps_card::notice::want(
                    window.selected_tab().focused_pane().id(),
                    crate::apps_card::notice::Kind::Windows,
                    bt_shell_common::apps::card::Card::for_given_up_windows(),
                );
            }
            return window.map(drop);
        }
        if let Some(lock) = lock
            && let Some(saved) = self.take_saved(lock)
            && self.restore_saved(&saved)
        {
            // A session of only the hotkey window (out of sight) shows nothing: a normal window
            // opens beside it, as the Dock's click would ([`AppDelegate::needs_normal_window`]).
            if self.needs_normal_window() {
                return self.open_window(None, Opening::Window).map(drop);
            }
            return Ok(());
        }
        self.open_window(None, Opening::Window).map(drop)
    }

    /// The session directory's lock ([`restore_dir`], [`restore::lock`]);
    /// `None` in a timed run, an unbundled process, without a home, or while
    /// another instance holds it.
    fn restore_lock(&self) -> Option<restore::Lock> {
        restore_dir(
            &self.inputs(),
            || {
                NSBundle::mainBundle()
                    .bundleIdentifier()
                    .map(|id| id.to_string())
            },
            child::home,
        )
        .and_then(|dir| {
            let lock = restore::lock(&dir);
            if lock.is_none() {
                // Said, because what follows is otherwise silent: no saved window comes back,
                // nothing of this one is saved, and the terminals the save names wait.
                eprintln!(
                    "bateri: {} is held by another bateri or could not be locked; no saved \
                     window comes back and none of these is saved",
                    dir.display()
                );
            }
            lock
        })
    }

    /// Takes the saved layout, under the directory's `lock` (a timed run, an
    /// unbundled process, an unresolvable home and the lock held by another
    /// instance have none: [`AppDelegate::restore_lock`]). Gates in order, each
    /// falling to today's single window: `restore_windows = "off"` — which also
    /// deletes what is left; no or an unreadable layout ([`restore::take`]
    /// deletes it before anything is replayed). Under `"layout"` the layout
    /// comes back but an earlier `"all"` save's histories are deleted unread.
    /// The lock stays in [`Ivars::restore_lock`] for the save at quit.
    fn take_saved(&self, lock: restore::Lock) -> Option<Saved> {
        let saved = match self.settings().restore_windows {
            // The windows of terminals kablo kept running come back whatever the setting says:
            // they need a window to be shown in ([`AppDelegate::save_session`]).
            RestoreWindows::Off if crate::hold_service::keeps_local() => {
                restore::take(&lock, false)
            }
            RestoreWindows::Off => {
                // "off writes nothing and deletes what was saved": the palette's Recent too.
                let _ = restore::clear(&lock);
                let _ = restore::clear_recent(&lock);
                None
            }
            // The histories went through a parser in the launch that did not settle.
            RestoreWindows::All => restore::take(&lock, !self.ivars().safe_restore.get()),
            RestoreWindows::Layout => restore::take(&lock, false),
        };
        self.ivars().restore_lock.replace(Some(lock));
        saved
    }

    /// Builds the saved windows ([`AppDelegate::restore_windows`]) and
    /// selects, last, the key window. `true` if at least one window came
    /// back.
    fn restore_saved(&self, saved: &Saved) -> bool {
        let (restored, key) = self.restore_windows(saved);
        if let Some(key) = key {
            key.select();
        }
        restored
    }

    /// The saved windows: per window the first tab that can be built at
    /// its frame (clamped onto a visible screen, [`clamp_frame`]) and the
    /// rest joining it as tabs, in order — each placed before its shells
    /// start ([`TerminalWindow::restore`], [`TerminalWindow::restore_tab`]);
    /// then every window's saved selected tab. A tab that cannot be built is
    /// skipped (its error to stderr). `true` if at least one window came
    /// back, and the key window for the caller to bring forward last.
    ///
    /// A save from the time a window's tabs were macOS's own reads the same:
    /// its tab group was already one saved window, and it comes back as one
    /// window with those tabs.
    fn restore_windows(&self, saved: &Saved) -> (bool, Option<Retained<TerminalWindow>>) {
        // A number the session holds is in use: nothing made while it comes back, nor after,
        // is given it again.
        saved.observe(&mut self.ivars().ids.borrow_mut());
        let screens = self.visible_frames();
        let mut key = None;
        let mut restored = false;
        for window in &saved.windows {
            let Some((built, tabs)) = self.restore_window(window, &screens, None) else {
                continue;
            };
            let selected = tabs
                .iter()
                .find(|(index, _)| *index == window.selected)
                .or_else(|| tabs.first())
                .map(|(_, tab)| *tab);
            // The groups before the selection, so the tab the window comes up on is also the
            // one its group was last left on.
            built.restore_groups(window.parts(&tabs));
            if let Some(selected) = selected {
                built.select_tab(selected);
            }
            restored = true;
            if window.key {
                key = Some(built);
            }
        }
        (restored, key)
    }

    /// One saved window: its tabs built in order into one window — `into` when it is given, a
    /// window of its own otherwise; the
    /// return pairs each built tab's id with its index in `window.tabs`. A
    /// pane that does not come back ([`AppDelegate::restored_pane_launch`]'s
    /// `None`) leaves its tab without it ([`restore::SavedTab::retain`]), a
    /// tab left with none is not built; `None` if no tab was and no window was given.
    fn restore_window(
        &self,
        window: &SavedWindow,
        screens: &[Frame],
        into: Option<Retained<TerminalWindow>>,
    ) -> Option<RestoredWindow> {
        let mtm = self.mtm();
        let frame = clamp_frame(window.frame, screens);
        let frame = NSRect::new(
            NSPoint::new(frame.x, frame.y),
            NSSize::new(frame.width, frame.height),
        );
        // Tabs that join a window that is there take its frame and chrome; a window of their own
        // is built at the first tab that can be.
        let mut built = into;
        let mut tabs: Vec<(usize, u64)> = Vec::new();
        for (index, tab) in window.tabs.iter().enumerate() {
            let tab_id = self.next_id();
            let mut theme = None;
            let launches: Vec<Option<embed::Config>> = tab
                .panes
                .iter()
                .map(|pane| {
                    let (launch, pane_theme) = self.restored_pane_launch(tab_id, pane)?;
                    theme.get_or_insert(pane_theme);
                    Some(launch)
                })
                .collect();
            let keep: Vec<bool> = launches.iter().map(Option::is_some).collect();
            let Some(tab) = tab.retain(&keep) else {
                continue;
            };
            let launches: Vec<embed::Config> = launches.into_iter().flatten().collect();
            let theme = theme.unwrap_or_else(|| self.resolve_theme());
            let edge = self.settings().content_edge;
            let result = match built.clone() {
                Some(window) => window
                    .restore_tab(mtm, tab_id, &tab, launches, (theme, edge))
                    .map(|_| ()),
                None => {
                    let id = self.next_id();
                    let hotkey = window.hotkey.as_deref();
                    TerminalWindow::restore(
                        mtm,
                        id,
                        (window.id, hotkey),
                        tab_id,
                        &tab,
                        launches,
                        |this| {
                            // `open_window`'s order: notice, list, chrome, then shown.
                            this.set_notice(&self.ivars().notices.borrow().subtitle());
                            self.ivars().windows.borrow_mut().push(this.clone());
                            this.set_theme(theme);
                            this.set_content_edge(edge);
                            if let Some(side) = window.side_width {
                                this.set_side_width(side);
                            }
                            if window.column_hidden {
                                this.set_column_hidden(true);
                            }
                            if window.activity {
                                this.set_activity(true);
                            }
                            if hotkey.is_some() {
                                // The hotkey window comes back out of sight, at the size it will
                                // slide in at (its frame is the settings', not the saved one).
                                this.place_hidden(self.hotkey_frame_now().unwrap_or(frame));
                            } else {
                                this.show_at(frame);
                            }
                        },
                    )
                    .map(|this| built = Some(this))
                }
            };
            match result {
                Ok(()) => tabs.push((index, tab_id)),
                Err(e) => eprintln!("bateri: could not restore a tab: {e}"),
            }
        }
        built.map(|window| (window, tabs))
    }

    /// A saved pane's birth package: [`AppDelegate::pane_launch`]'s without a
    /// `from` ([`Opening::Restore`]), with the save's start
    /// ([`restored_launch`]: directory, identity, ready remote line, history
    /// read and deleted here) and point-size step. `None`: the pane does not
    /// come back — a pane a program on a server asked for, whose terminal is gone
    /// ([`gone_with_its_terminal`]).
    fn restored_pane_launch(&self, tab: u64, pane: &SavedPane) -> Option<(embed::Config, Theme)> {
        // The pipe to a terminal on a server needs the shell integration's environment, as ⌘T's
        // does ([`held_start`]); without it the pane is a shell, and says what became of the
        // terminal.
        let piped = pipe_installed(&self.shell_integration().env);
        let replay = if pane.history {
            self.ivars()
                .restore_lock
                .borrow()
                .as_ref()
                .and_then(|lock| restore::history(lock, &pane.uuid))
        } else {
            None
        };
        let mut start = restored_launch(pane, replay, |kept| {
            piped && crate::hold_service::keeps(&kept.account, &kept.terminal)
        });
        let terminal_here = crate::hold_service::local_terminal(&pane.uuid).is_some();
        if gone_with_its_terminal(pane, &start, terminal_here) {
            return None;
        }
        start.runs = pane.runs.after_restart(terminal_here, Path::exists);
        let (launch, theme) = self.pane_launch(tab, None, Opening::Restore, None);
        let mut launch = launch.with_launch(start);
        if launch.runs != PaneRuns::UserShell {
            launch.integration =
                launch::integration_for(&launch.runs, |shell| self.shell_integration_of(shell));
        }
        launch.zoom = Zoom::from_steps(pane.zoom_steps, &launch.settings.font);
        Some((launch, theme))
    }

    /// The attempt marker of this launch goes ([`restore::clear_attempt_in`]): the launch after
    /// this one is told that the bateri before it quit cleanly. After the save, so that a quit that
    /// dies in it is no clean one.
    ///
    /// **Not by a launch that gave the windows up and was not asked to open them**: it quits with
    /// them as unread as it found them, so the launch after it follows what the ones before did and
    /// holds the views behind their cards, as it would have the launch before this one.
    fn mark_clean_quit(&self) {
        if let Some(dir) = self.ivars().attempt_dir.take()
            && !self.ivars().gave_up.get()
        {
            restore::clear_attempt_in(&dir);
        }
    }

    /// **Open Them** on the card of a launch that gave the windows up: it is a launch like any
    /// that reads the session — counted until it settles (the count the giving up reset is none, so
    /// it reads everything as a first attempt does), read, its windows opened (the views in
    /// them wait for the person, as they do after any unexpected quit) — and from here the
    /// layout is written again, once it settles. Nothing happens where another bateri holds the
    /// session's lock.
    pub(crate) fn open_given_up_windows(&self) {
        if !self.ivars().gave_up.replace(false) {
            return;
        }
        // The launch never held the lock past its first window: it is taken here, by one handle.
        drop(self.ivars().restore_lock.take());
        let Some(lock) = self.restore_lock() else {
            self.ivars().gave_up.set(true);
            return;
        };
        restore::begin_launch(&lock, true);
        self.ivars()
            .attempt_dir
            .replace(Some(lock.dir().to_owned()));
        // The launch that gave up settled, and so the layout was let go to disk: what these windows
        // are is not settled until they are.
        self.ivars().layout_writer.set(false);
        self.ivars().skip_restore.set(false);
        let opened = self
            .take_saved(lock)
            .is_some_and(|saved| self.restore_saved(&saved));
        if !opened {
            eprintln!("bateri: the saved windows could not be opened");
        }
        self.show_unshown_when_ready();
        // The session lock was not held when the launch asked who owns the system's key
        // ([`AppDelegate::apply_global_keys`]); it is now, and the key is this instance's.
        self.apply_global_keys(&self.settings());
        // It is a launch like the others: what it opened settles, or the next one reads less.
        self.settle_later();
    }

    /// Session restore's save, at the head of
    /// [`AppDelegate::shutdown`], before any pane closes. **One-shot**: it
    /// takes the lock — a second `shutdown` would find sessionless panes and
    /// overwrite the save with nothing. `restore_windows = "off"` deletes what
    /// is left; `"layout"` saves without scrollback; `"all"` with it. No
    /// window → nothing to restore, deleted ([`restore::save`]). Without a lock
    /// (timed run, unbundled, another instance) nothing is touched.
    fn save_session(&self) {
        let Some(lock) = self.ivars().restore_lock.take() else {
            return;
        };
        // `"off"` is no windows coming back — but the terminals this quit keeps running need
        // windows to be shown in: their layout is saved, without scrollback.
        let keeps = !self.ivars().end_kept.get() && self.any_kept_terminal();
        let setting = match self.settings().restore_windows {
            RestoreWindows::Off if keeps => RestoreWindows::Layout,
            setting => setting,
        };
        let result = match setting {
            RestoreWindows::Off => restore::clear(&lock),
            RestoreWindows::All | RestoreWindows::Layout => {
                let (saved, histories) = self.saved_session(setting == RestoreWindows::All);
                if saved.windows.is_empty() {
                    eprintln!(
                        "bateri: no window could be saved at quit ({} open); the saved windows \
                         are cleared",
                        self.windows().len()
                    );
                }
                restore::save(&lock, &saved, &histories)
            }
        };
        if let Err(e) = result {
            eprintln!("bateri: could not save the session: {e}");
        }
    }

    /// The frontmost of our windows on the current space (z-order from
    /// `windowNumbersWithOptions:`), for [`AppDelegate::saved_session`] when
    /// neither the key nor the main window is ours.
    fn front_terminal_window(&self) -> Option<Retained<NSWindow>> {
        let numbers = NSWindow::windowNumbersWithOptions(NSWindowNumberListOptions(0), self.mtm())?;
        let windows = self.windows();
        numbers.iter().find_map(|number| {
            windows
                .iter()
                // The hotkey window is never "the front window": a session must not come back
                // with it in front, and what means the window the person works in is a normal one.
                .filter(|window| !window.is_hotkey())
                .find(|window| window.ns_window().windowNumber() == number.integerValue())
                .map(|window| window.ns_window().retain())
        })
    }

    /// The live windows as the save's model: one saved window per window,
    /// in the window list's order; its tabs in strip order, its selected tab
    /// and whether it is the front terminal window (`keyWindow`, else
    /// `mainWindow` — the first of them that is ours —, else our frontmost
    /// window, [`AppDelegate::front_terminal_window`]: ⌘Q's alert can leave
    /// no key window and the Settings window can be key and main). A tab
    /// with nothing live to save is left out, a window without tabs too
    /// ([`TerminalTab::saved_tab`]).
    fn saved_session(&self, with_history: bool) -> (Saved, Histories) {
        let app = NSApplication::sharedApplication(self.mtm());
        let key = app
            .keyWindow()
            .into_iter()
            .chain(app.mainWindow())
            .find(|window| {
                self.window_owning(window)
                    .is_some_and(|owner| !owner.is_hotkey())
            })
            .or_else(|| self.front_terminal_window());
        let mut windows = Vec::new();
        let mut histories = Vec::new();
        for window in self.windows() {
            // A window that gave up its last tab and is closing has none.
            let Some(selected) = window.try_selected_tab().map(|tab| tab.id()) else {
                continue;
            };
            let mut tabs = Vec::new();
            let mut saved_ids = Vec::new();
            let mut selected_index = 0;
            for live in window.tabs() {
                let Some((tab, tab_histories)) = live.saved_tab(with_history) else {
                    continue;
                };
                if live.id() == selected {
                    selected_index = tabs.len();
                }
                histories.extend(tab_histories);
                tabs.push(tab);
                saved_ids.push(live.id());
            }
            if tabs.is_empty() {
                continue;
            }
            // The groups over the tabs that are saved: a tab left out leaves the rest as
            // they were, and a group it emptied is not written.
            let (groups, grouped) = restore::saved_groups(&window.groups(), &saved_ids);
            for (tab, group) in tabs.iter_mut().zip(grouped) {
                tab.group = group;
            }
            let rect = window.ns_window().frame();
            windows.push(SavedWindow {
                frame: Frame {
                    x: rect.origin.x,
                    y: rect.origin.y,
                    width: rect.size.width,
                    height: rect.size.height,
                },
                tabs,
                selected: selected_index,
                key: !window.is_hotkey() && key.as_deref().is_some_and(|key| window.owns(key)),
                // A column at the default is written as none: the layout then stays in the
                // version before widths.
                side_width: Some(window.side_width()).filter(|&side| side != tabs::SIDE_WIDTH),
                column_hidden: window.column_hidden(),
                activity: window.activity(),
                groups,
                id: Some(window.number()),
                hotkey: window.hotkey_name().map(str::to_owned),
            });
        }
        (Saved { windows }, histories)
    }

    /// The quiet stamp of the timed run's measured pane (`quiet=`).
    fn quiet_since(&self) -> Option<Duration> {
        self.measured_pane()
            .and_then(|pane| pane.link().and_then(DisplayLink::quiet_since))
    }

    /// The first window's selected tab's focused pane — the launch's only
    /// pane in a timed run, before the smoke run's second tab.
    fn first_pane(&self) -> Option<Retained<TerminalPane>> {
        self.first_normal_window()
            .map(|window| window.selected_tab().focused_pane())
    }

    /// The pane with id `id`, **closing or not**: the report reads its
    /// counters after shutdown has begun every pane's closing, which
    /// [`AppDelegate::pane`] would skip.
    fn timed_pane(&self, id: u64) -> Option<Retained<TerminalPane>> {
        self.all_panes().into_iter().find(|pane| pane.id() == id)
    }

    /// The timed run's measured pane ([`Ivars::measured`]); `None` before
    /// it is born — or if it never was, and then the report's counters are
    /// zero and the gate says `MissingCounter`.
    fn measured_pane(&self) -> Option<Retained<TerminalPane>> {
        self.timed_pane(self.ivars().measured.get()?)
    }

    /// Arms the timed run's deadline (`runDeadline:`), `run.seconds` from
    /// now — when the measured pane is born, so its timeline to the deadline
    /// is the same in both workloads.
    fn arm_deadline(&self, run: Run) {
        // The timer is not a block but `performSelector`: the selector is
        // in this class and needs no cancelling.
        // SAFETY: `runDeadline:` is defined in this class and takes a single
        // Option<&AnyObject> argument. Delegate properties are weak
        // references; what keeps self alive is the `Retained` in `run()`,
        // which outlives `app.run()`. The timer also holds its target itself.
        // Common modes: live resizing puts the run loop in tracking mode,
        // a timer set up in the default mode would be postponed there.
        unsafe {
            self.performSelector_withObject_afterDelay_inModes(
                sel!(runDeadline:),
                None,
                run.seconds as f64,
                &NSArray::from_slice(&[NSRunLoopCommonModes]),
            );
        }
    }

    /// The smoke run's first step: the launch's tab — the background one —
    /// draws its first content frame **selected**, and only then does the
    /// measured tab open over it ([`AppDelegate::open_measured_tab`]). After
    /// that frame the background tab's zero is its hiding's doing, not a
    /// link that never ran.
    ///
    /// The notifier only queues the opening: it is told from inside that
    /// link's tick, and the opening hides that very link.
    ///
    /// **A backstop bounds the run:** a link that never draws (a surface
    /// never sized, a window occluded from birth) never tells, and the
    /// deadline is armed only when the measured tab opens — so the opening
    /// also comes `run.seconds` after launch, whichever is first, and the
    /// run stays within twice its seconds instead of waiting on the recipe's
    /// shell to exit. A pane without a link (no session) opens at once.
    fn open_measured_after_first_frame(&self) {
        let Some(run) = self.ivars().run else {
            return;
        };
        let pane = self.first_pane();
        let Some(link) = pane.as_deref().and_then(TerminalPane::link) else {
            self.open_measured_tab();
            return;
        };
        let open = || {
            // audit: a block running on the main queue is on the main thread by definition.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(app) = delegate(mtm) {
                app.open_measured_tab();
            }
        };
        link.on_first_content_frame(Box::new(move || DispatchQueue::main().exec_async(open)));
        if let Ok(when) = DispatchTime::try_from(Duration::from_secs(run.seconds)) {
            let _ = DispatchQueue::main().after(when, open);
        }
    }

    /// The smoke run's second step: the measured tab opens by ⌘T's own path
    /// (the bar's `+`, [`AppDelegate::new_tab_in`]) and the launch's tab
    /// goes behind it, hidden; its main-thread frames and damage notices
    /// are noted at that moment ([`Hidden`]) — **after** the switch, so the
    /// notice its own focus change plants while leaving the screen is not
    /// its witness. The deadline counts from here, the measured tab's birth:
    /// its timeline to the deadline is the single tab's of before. The
    /// measured tab is never hidden.
    ///
    /// If the tab could not open, nothing is measured: the counters read
    /// zero and the gate says `MissingCounter` at the same deadline.
    fn open_measured_tab(&self) {
        let Some(run) = self.ivars().run else {
            return;
        };
        if self.ivars().measured_asked.replace(true) {
            return;
        }
        let window = self.first_normal_window();
        let opened = window.is_some_and(|window| {
            let background = window.selected_tab().focused_pane();
            self.new_tab_in(window.id());
            let measured = window.selected_tab().focused_pane();
            if measured.id() == background.id() {
                return false;
            }
            self.ivars().measured.set(Some(measured.id()));
            let hidden = background.link().map(|link| Hidden {
                pane: background.id(),
                frames: drawn_frames(link),
                wakes: link.requests(),
            });
            self.ivars().background.set(hidden);
            true
        });
        // The counters will read zero and say only that; this says why.
        if !opened {
            eprintln!("bateri: the smoke run's measured tab did not open");
        }
        self.arm_deadline(run);
    }

    /// The ids the command palette chose last, the latest first ([`bt_shell_common::palette::Recent`]).
    /// The file is read once, from the session directory's lock this process holds; without one
    /// (a timed run, an unbundled process, another instance holds it) or under
    /// `restore_windows = "off"` Recent lives in memory only.
    pub(crate) fn palette_recent(&self) -> Vec<String> {
        let mut slot = self.ivars().palette_recent.borrow_mut();
        let recent = slot.get_or_insert_with(|| {
            let kept = self.settings().restore_windows != RestoreWindows::Off;
            let text = kept
                .then(|| {
                    self.ivars()
                        .restore_lock
                        .borrow()
                        .as_ref()
                        .and_then(restore::read_recent)
                })
                .flatten();
            text.map(|text| bt_shell_common::palette::Recent::decode(&text))
                .unwrap_or_default()
        });
        recent.ids().to_vec()
    }

    /// The palette ran the row `id`: Recent keeps it if it is one of the kinds Recent keeps, and
    /// the file is written when `restore_windows` lets anything be.
    pub(crate) fn palette_chose(&self, id: &str) {
        // Reads the file first if it was not read yet, so a first choice does not replace the
        // saved ones.
        let _ = self.palette_recent();
        let mut slot = self.ivars().palette_recent.borrow_mut();
        let Some(recent) = slot.as_mut() else {
            return;
        };
        if !recent.choose(id) || self.settings().restore_windows == RestoreWindows::Off {
            return;
        }
        let text = recent.encode();
        if let Some(lock) = self.ivars().restore_lock.borrow().as_ref()
            && let Err(error) = restore::write_recent(lock, &text)
        {
            eprintln!("bateri: could not save the palette's recent commands: {error}");
        }
    }

    /// Tab `tab` is on screen in the window the user is in: it is the one looked at last
    /// ([`TerminalWindow::switch`], a window becoming key).
    pub(crate) fn note_visit(&self, tab: u64) {
        self.ivars().visits.borrow_mut().visit(tab);
    }

    /// Tab `tab` is at its end: it keeps no place. A tab that only moves to another window keeps
    /// its identity and so its place, and is not forgotten.
    pub(crate) fn forget_visit(&self, tab: u64) {
        self.ivars().visits.borrow_mut().forget(&tab);
    }

    /// The tabs and groups of every window as the palette lists them: the key window's first
    /// (with the digits that reach its own), the tabs in the order they were looked at, the one
    /// on screen last ([`bt_shell_common::palette::listing_order`]).
    pub(crate) fn palette_places(&self) -> bt_shell_common::palette::Places {
        use bt_shell_common::palette as rules;
        let windows = self.windows();
        let key = self.key_window().map(|window| window.id());
        // The key window first, the others in the order they were opened.
        let mut walk: Vec<(usize, Retained<TerminalWindow>)> = windows
            .iter()
            .cloned()
            .enumerate()
            .map(|(at, window)| (at + 1, window))
            .collect();
        walk.sort_by_key(|(_, window)| Some(window.id()) != key);
        let mut by_tab = std::collections::HashMap::new();
        let mut strip = Vec::new();
        let mut places = rules::Places::default();
        for (number, window) in &walk {
            let (tabs, groups) = window.palette_facts(Some(window.id()) == key, *number);
            for facts in tabs {
                strip.push(facts.tab);
                by_tab.insert(facts.tab, facts);
            }
            places.groups.extend(groups);
        }
        let here = walk
            .iter()
            .find(|(_, window)| Some(window.id()) == key)
            .and_then(|(_, window)| window.try_selected_tab())
            .map(|tab| tab.id());
        let order = rules::listing_order(&self.ivars().visits.borrow(), &strip, here);
        places.tabs = order
            .into_iter()
            .filter_map(|tab| by_tab.remove(&tab))
            .collect();
        places
    }

    /// A pane's news said where it is: the local directory its shell reported, or the server it
    /// is connected to. The palette's folders and servers list what was seen, newest first
    /// ([`Self::palette_targets`]). Called from the pane's title news ([`crate::tab::TabHost`]),
    /// which also says a directory moved.
    pub(crate) fn note_places_of(&self, pane: &TerminalPane) {
        let Some(session) = pane.session() else {
            return;
        };
        if let Some((host, _)) = session.remote_mark() {
            if bt_shell_common::ssh_hosts::is_typeable(&host) {
                self.ivars().hosts_seen.borrow_mut().note(&host);
            }
        } else if let Some(dir) = session.working_directory() {
            self.ivars()
                .folders_seen
                .borrow_mut()
                .note(&dir.to_string_lossy());
        }
    }

    /// The folders, servers and ports as the palette lists them, from every window's panes, what
    /// was seen this run and `~/.ssh/config` as the last background read found it
    /// ([`Self::refresh_ssh_hosts`]). Folders and servers of a **remote** pane are not folders of
    /// this Mac: its directory is the one it left, so it counts as open nowhere.
    pub(crate) fn palette_targets(&self) -> bt_shell_common::palette::Targets {
        use bt_shell_common::palette as rules;
        let home = child::home()
            .map(|home| home.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut open_folders = Vec::new();
        let mut open_hosts = Vec::new();
        let mut ports: Vec<rules::PortFacts> = Vec::new();
        for tab in self.tabs() {
            let title = tab.session_title();
            if let Some(session) = tab.focused_pane().session()
                && session.remote_mark().is_none()
                && let Some(dir) = session.working_directory()
            {
                open_folders.push(rules::OpenFolder {
                    path: dir.to_string_lossy().into_owned(),
                    branch: session.branch(),
                });
            }
            for pane in tab.panes() {
                if let Some((host, _)) = pane.session().and_then(|session| session.remote_mark()) {
                    open_hosts.push(host);
                }
                for fact in crate::footer::port_facts(&pane.ports_model(), title.as_deref()) {
                    if !ports.iter().any(|known| known.key == fact.key) {
                        ports.push(fact);
                    }
                }
            }
        }
        {
            let mut seen = self.ivars().folders_seen.borrow_mut();
            for folder in &open_folders {
                seen.note_unseen(&folder.path);
            }
        }
        let folders = rules::folder_facts(&self.ivars().folders_seen.borrow(), &open_folders);
        let settings = self.settings();
        let hosts = rules::host_facts(
            &self.ivars().hosts_seen.borrow(),
            &open_hosts,
            &self.ivars().ssh_hosts.borrow(),
            |name| bt_core::host_mark(&settings.remote_hosts, name),
        );
        rules::Targets {
            home,
            folders,
            hosts,
            ports,
            servers: self.palette_servers(),
        }
    }

    /// The servers kablo keeps terminals on, as the palette lists them: the panes of this Mac on
    /// each (in the order the tabs are listed) and the terminals it keeps that no pane shows (the
    /// service's cache — [`crate::hold_service::background_all`] — which is read, not waited for).
    /// A server nobody here shows a terminal of and that keeps none is not among them, and a
    /// plain `ssh` never is.
    fn palette_servers(&self) -> Vec<bt_shell_common::palette::ServerFacts> {
        use bt_shell_common::palette::{BackgroundFacts, ServerPane};
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut servers: Vec<bt_shell_common::palette::ServerFacts> = Vec::new();
        for facts in self.palette_places().tabs {
            let Some(tab) = self.tab(facts.tab) else {
                continue;
            };
            for pane in tab.panes() {
                // A server the service cannot name (its account was dropped) has no page.
                let Some(shown) =
                    crate::hold_service::shown(pane.uuid()).filter(|shown| !shown.host.is_empty())
                else {
                    continue;
                };
                let directory = pane
                    .session()
                    .map(|session| session.remote_link_directory())
                    .filter(|directory| !directory.is_empty());
                server_slot(&mut servers, &shown.host)
                    .panes
                    .push(ServerPane {
                        tab: facts.tab,
                        pane: pane.id(),
                        title: directory
                            .or(shown.program)
                            .unwrap_or_else(|| "terminal".to_owned()),
                        tab_title: facts.title.clone(),
                        key: facts.key.clone(),
                    });
            }
        }
        for background in crate::hold_service::background_all() {
            server_slot(&mut servers, &background.host)
                .background
                .push(BackgroundFacts::of(&background, now));
        }
        for elsewhere in crate::hold_service::elsewhere_all() {
            server_slot(&mut servers, &elsewhere.host)
                .elsewhere
                .push(BackgroundFacts::of(&elsewhere, now));
        }
        servers
    }

    /// Reads `~/.ssh/config` (and what it includes) off the main thread; when the answer differs
    /// from the last one it is kept and any open palette lists the servers afresh. Asked each time
    /// the palette opens, so the file's edits show without a restart; a timed run reads no file of
    /// the user's.
    pub(crate) fn refresh_ssh_hosts(&self) {
        if matches!(self.inputs(), Inputs::Hermetic) {
            return;
        }
        static QUEUE: std::sync::OnceLock<dispatch2::DispatchRetained<DispatchQueue>> =
            std::sync::OnceLock::new();
        let queue = QUEUE.get_or_init(|| DispatchQueue::new("dev.bateri.ssh-hosts", None));
        queue.exec_async(|| {
            let Some(home) = child::home() else {
                return;
            };
            let hosts = bt_shell_common::ssh_hosts::read_hosts(&home);
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(app) = delegate(mtm) {
                    app.ssh_hosts_read(hosts);
                }
            });
        });
    }

    fn ssh_hosts_read(&self, hosts: Vec<String>) {
        if *self.ivars().ssh_hosts.borrow() == hosts {
            return;
        }
        *self.ivars().ssh_hosts.borrow_mut() = hosts;
        for window in self.windows() {
            crate::palette::retarget(&window, self.palette_targets());
        }
    }

    /// What choosing a folder or a server row, or ⌥⏎ or ⌘⏎ on a folder, comes to
    /// ([`bt_shell_common::palette::go`]) in window `window`, the palette's; the palette is down
    /// and the keyboard back with the tab on screen. A folder opens a tab *in* it and ⌥⏎ pastes
    /// `cd '…'` on the line, where Enter is the user's; a server opens a local tab (⌥⏎: a split
    /// beside the pane on screen) whose shell runs `ssh host` first — the choice was to connect,
    /// and that shell is a new one, so the line cannot land anywhere else.
    pub(crate) fn palette_go(&self, window: u64, go: bt_shell_common::palette::Go) {
        use bt_shell_common::palette::{self as rules, Go};
        // The palette's own window: it was the key window when a row was chosen.
        let Some(window) = self.window(window) else {
            return;
        };
        let beside = matches!(go, Go::SplitHost(_) | Go::SplitBackground { .. });
        match go {
            Go::OpenFolder(path) => {
                let start = Start {
                    directory: Some(PathBuf::from(path)),
                    line: None,
                    run: false,
                    held: None,
                    uuid: None,
                    runs: PaneRuns::UserShell,
                    program: None,
                    tool: None,
                };
                self.new_tab_started(window.id(), Seat::Beside, Some(&start));
            }
            Go::OpenHost(name) | Go::SplitHost(name) => {
                let Some(line) = rules::ssh_line(&name) else {
                    crate::sheets::beep();
                    return;
                };
                let start = Start {
                    directory: None,
                    line: Some(line),
                    run: true,
                    held: None,
                    uuid: None,
                    runs: PaneRuns::UserShell,
                    program: None,
                    tool: None,
                };
                let split = beside
                    && window
                        .try_selected_tab()
                        .is_some_and(|tab| tab.split_with_line(&start));
                if !split {
                    self.new_tab_started(window.id(), Seat::Beside, Some(&start));
                }
            }
            Go::TypeCd(path) => {
                let pane = window.try_selected_tab().map(|tab| tab.focused_pane());
                let free = pane.as_ref().is_some_and(|pane| Self::takes_a_line(pane));
                match (
                    pane.as_ref().and_then(|pane| pane.session()),
                    free,
                    rules::cd_line(&path),
                ) {
                    (Some(session), true, Some(line)) => session.paste(line.into_bytes()),
                    // A program or a server holds the line: `cd` there would go to it. The folder
                    // opens in a tab of its own instead.
                    _ => self.palette_go(window.id(), Go::OpenFolder(path)),
                }
            }
            Go::ShowFolder(path) => crate::hyperlink::show_folder(std::path::Path::new(&path)),
            // A port runs where the palette's card chose it (it holds the address).
            Go::OpenPort(_) | Go::CopyPort(_) => {}
            // A terminal a server keeps that no pane shows: a new tab that is that terminal
            // (⌥⏎: beside the pane on screen, by the rule of a server's own ⌥⏎). It is taken
            // as it is when this runs, not as the row was listed: one that ended meanwhile, or
            // that a pane shows by now, is beeped at.
            Go::OpenBackground { account, terminal }
            | Go::SplitBackground { account, terminal } => {
                let found = crate::hold_service::background_all()
                    .into_iter()
                    .find(|found| found.account == account && found.terminal.as_str() == terminal);
                let Some(start) = found.as_ref().and_then(|found| self.held_background(found))
                else {
                    crate::sheets::beep();
                    return;
                };
                if let Some(found) = &found {
                    crate::hold_service::claim(&found.account, &found.terminal);
                }
                let split = beside
                    && window
                        .try_selected_tab()
                        .is_some_and(|tab| tab.split_with_line(&start));
                if !split {
                    self.new_tab_started(window.id(), Seat::Beside, Some(&start));
                }
            }
            // A terminal another Mac has open: a new tab that is that terminal, taken from that
            // Mac, whose pane goes dim. As above it is the terminal as it stands when this runs
            // — one the other Mac let go of since is in the background by now, and is taken from
            // nobody (it is not on this list any more, so it is beeped at, not moved).
            Go::MoveHere { account, terminal } => {
                let found = crate::hold_service::elsewhere_all()
                    .into_iter()
                    .find(|found| found.account == account && found.terminal.as_str() == terminal);
                let Some(start) = found.as_ref().and_then(|found| self.held_background(found))
                else {
                    crate::sheets::beep();
                    return;
                };
                if let Some(found) = &found {
                    crate::hold_service::claim(&found.account, &found.terminal);
                    crate::hold_service::take_over(&found.account, &found.terminal);
                }
                self.new_tab_started(window.id(), Seat::Beside, Some(&start));
            }
            Go::OpenAllBackground(host) => self.open_all_background(&window, &host),
            // The big view over the window, with the server selected in its list of machines.
            Go::SeeAll(host) => window.overview_on(&host),
            // A pane of the server's page: its tab comes forward and the pane has the keyboard;
            // nothing moves.
            Go::FocusPane { tab, pane } => {
                if let Some(tab) = self.tab(tab)
                    && let Some(window) = tab.window()
                    && let Some(pane) = tab.panes().into_iter().find(|p| p.id() == pane)
                {
                    window.bring_to_front(&tab, &pane);
                }
            }
        }
    }

    /// The start of a pane that shows the terminal `found`, which the server keeps and no pane
    /// shows: the pipe to it, asked for by name, as a restored pane's is. `None` when this
    /// process has no pipe to start (no package, a timed run) or the terminal's server is not
    /// named by arguments — a pane that could not show it must not be opened as a plain shell.
    fn held_background(&self, found: &bt_shell_common::kablo::roster::Background) -> Option<Start> {
        if !pipe_installed(&self.shell_integration().env) {
            return None;
        }
        let args = found
            .argv
            .get(1..)
            .filter(|args| !args.is_empty())?
            .to_vec();
        Some(Start {
            directory: None,
            line: None,
            run: false,
            // The user opens it: the pane is the user's, and the shell follows the terminal.
            held: Some(Held {
                args,
                close_at_end: false,
                resume: Some(Resume {
                    account: found.account.clone(),
                    terminal: found.terminal.as_str().to_owned(),
                }),
                opener: None,
            }),
            uuid: None,
            runs: PaneRuns::UserShell,
            program: None,
            tool: None,
        })
    }

    /// Open All in New Tab: every terminal the server `host` keeps that no pane shows, together
    /// in a new tab of `window` ([`bt_shell_common::split::arrange`]: two side by side, three
    /// with one tall, four as a grid, six at most; the rest in the next tab), the one that wrote
    /// last at the top left with the keyboard. What is opened is what the service knows now.
    pub(crate) fn open_all_background(&self, window: &TerminalWindow, host: &str) {
        let wanted = bt_core::bare_host(host);
        let found: Vec<_> = crate::hold_service::background_all()
            .into_iter()
            .filter(|found| bt_core::bare_host(&found.host) == wanted)
            .collect();
        // Only what a pane could show: the claim below lets go of nothing else.
        let (found, starts): (Vec<_>, Vec<Start>) = found
            .into_iter()
            .filter_map(|found| self.held_background(&found).map(|start| (found, start)))
            .unzip();
        if starts.is_empty() || !window.selection_free() {
            crate::sheets::beep();
            return;
        }
        for found in &found {
            crate::hold_service::claim(&found.account, &found.terminal);
        }
        if let Err(e) = self.open_background_tabs(window, &starts) {
            eprintln!("bateri: {e}");
        }
    }

    /// The tabs [`Self::open_all_background`] opens: `starts` laid out in tabs that hold as
    /// many as fit with every pane at its smallest size or above. The tab with the first start
    /// is on screen when it is done, its first pane focused.
    fn open_background_tabs(
        &self,
        window: &TerminalWindow,
        starts: &[Start],
    ) -> Result<(), String> {
        use bt_shell_common::restore::Shape;
        let mtm = self.mtm();
        let tab_on_screen = window.selected_tab();
        let source = tab_on_screen.focused_pane();
        let min = source
            .min_size()
            .map_or(crate::split::Size::new(0.0, 0.0), |min| {
                crate::split::Size::new(min.width, min.height)
            });
        // The panes are not born yet: the arrangement is of their places in `starts`.
        let places: Vec<u64> = (0..starts.len() as u64).collect();
        let edge = self.settings().content_edge;
        let mut on_screen = None;
        for tree in tab_on_screen.arranged(&places, min) {
            let order = tree.leaves();
            let tab = self.next_id();
            let mut launches = Vec::new();
            let mut theme = None;
            for place in &order {
                let (launch, look) = self.pane_launch(
                    tab,
                    Some(&source),
                    Opening::Tab,
                    starts.get(usize::try_from(*place).unwrap_or(usize::MAX)),
                );
                theme.get_or_insert(look);
                launches.push(launch);
            }
            let ids: Vec<u64> = launches.iter().map(|launch| launch.id).collect();
            let (Some(tree), Some(theme)) = (
                Shape::from_tree(&tree, &order).and_then(|shape| shape.to_tree(&ids)),
                theme,
            ) else {
                return Err("the arranged panes do not match their tree".to_owned());
            };
            let opened = window.open_arranged_tab(mtm, tab, tree, launches, (theme, edge))?;
            on_screen.get_or_insert(opened.id());
        }
        if let Some(first) = on_screen {
            window.select_tab(first);
        }
        window.refresh_title();
        Ok(())
    }

    /// The server of the pane that has the keyboard, when kablo keeps its terminals, and how
    /// many it keeps that no pane shows: Shell ▸ Open All in New Tab's target.
    fn key_server_background(&self) -> Option<(String, usize)> {
        let pane = self.key_tab()?.focused_pane();
        let host = crate::hold_service::shown(pane.uuid())?.host;
        let wanted = bt_core::bare_host(&host).to_owned();
        let count = crate::hold_service::background_all()
            .iter()
            .filter(|found| bt_core::bare_host(&found.host) == wanted)
            .count();
        Some((host, count))
    }

    /// What a server keeps in the background is not what it was (the service heard it): an
    /// open palette and an open server card list it afresh.
    pub(crate) fn background_changed(&self) {
        for window in self.windows() {
            crate::palette::retarget(&window, self.palette_targets());
        }
        // An open server card lists the same terminals.
        for pane in self.all_panes() {
            pane.refresh_server_card();
        }
    }

    /// The folder this Mac offers the programs that run on it, for the files of their views to
    /// cross through, and the way to it; `None` where there is none ([`Ivars::stage`]).
    pub(crate) fn stage_here(&self) -> Option<bt_shell_common::stage::Offered> {
        bt_shell_common::stage::Offered::here(self.ivars().stage.as_ref()?)
    }

    /// The palette is about to show the list: every server is asked for its terminals again, and
    /// the answer reaches [`Self::background_changed`].
    pub(crate) fn refresh_background(&self) {
        if matches!(self.inputs(), Inputs::Hermetic) {
            return;
        }
        crate::hold_service::refresh_background();
    }

    /// What choosing a tab's or a group's row, or an action of its menu, comes to
    /// ([`bt_shell_common::palette::act`]); the palette is down and the keyboard back with the
    /// tab on screen. What shows the user something (a name field, a question) brings its window
    /// forward first.
    pub(crate) fn palette_act(&self, act: bt_shell_common::palette::Act) {
        use crate::groups::Target;
        use crate::moves::Move;
        use bt_shell_common::palette::Act;
        let tab_window = |tab: u64| self.tab(tab).and_then(|tab| tab.window().map(|w| (tab, w)));
        match act {
            Act::GoToTab(id) => {
                if let Some((tab, window)) = tab_window(id) {
                    window.bring_to_front(&tab, &tab.focused_pane());
                }
            }
            Act::GoToGroup { window, group } => {
                let Some(window) = self.window(window) else {
                    return;
                };
                let of = group.and_then(|number| window.group_numbered(number));
                if group.is_some() && of.is_none() {
                    return;
                }
                window.reach_cluster(of);
                window.raise();
            }
            Act::RenameTab(id) => {
                if let Some((_, window)) = tab_window(id) {
                    window.raise();
                    if window.select_tab(id) {
                        window.bar().begin_rename(id);
                    }
                }
            }
            Act::MoveTabToGroup { tab, group } => {
                if let Some((_, window)) = tab_window(tab)
                    && let Some(group) = window.group_numbered(group)
                {
                    window.regroup_tab(
                        tab,
                        Target::Group {
                            group,
                            before: None,
                        },
                    );
                }
            }
            Act::MoveTabToNewGroup(id) => {
                if let Some((_, window)) = tab_window(id) {
                    window.raise();
                    window.move_to_new_group(id);
                }
            }
            Act::RemoveTabFromGroup(id) => {
                if let Some((_, window)) = tab_window(id) {
                    window.regroup_tab(id, Target::Loose { before: None });
                }
            }
            Act::MoveTabToNewWindow(id) => {
                self.make_move(Move::TabToNewWindow { tab: id, at: None });
            }
            Act::MoveTabToHotkeyWindow(id) => {
                self.make_move(Move::TabToHotkeyWindow { tab: id });
            }
            Act::CloseTab(id) => {
                if let Some((_, window)) = tab_window(id) {
                    window.raise();
                    window.close_tab_asking(id);
                }
            }
            Act::NewTabInGroup { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    target.raise();
                    self.new_tab_seated(window, Seat::Group(group));
                }
            }
            Act::RenameGroup { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    target.reach_cluster(Some(group));
                    target.raise();
                    target.bar().begin_group_rename(group, false);
                }
            }
            Act::Ungroup { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    target.ungroup(group);
                }
            }
            Act::MoveGroupToNewWindow { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    target.move_group_to_new_window(group);
                }
            }
            Act::MoveGroupToHotkeyWindow { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    self.make_move(Move::GroupToHotkeyWindow { window, group });
                }
            }
            Act::CloseGroup { window, group } => {
                if let Some(target) = self.window(window)
                    && let Some(group) = target.group_numbered(group)
                {
                    target.raise();
                    target.close_group(group);
                }
            }
            Act::ChangeShortcut(command) => self.show_shortcut(command),
        }
    }

    /// Settings ▸ Keyboard, on the command named `command` (a name of the shortcut table) and
    /// listening for its new shortcut: the palette's Change Shortcut….
    pub(crate) fn show_shortcut(&self, command: &'static str) {
        self.show_settings_window();
        let window = self.ivars().settings_window.borrow().clone();
        if let Some(window) = window {
            window.show_shortcut(command);
        }
    }

    /// The commands the open panes ran, as the palette lists them, with where each ran
    /// ([`Origin`]): every window's tabs and every pane of them, the key window's first. Whether
    /// the pane on screen is idle ([`Commands::free`](bt_shell_common::palette::Commands)) is read
    /// here and again when a choice is made.
    pub(crate) fn palette_commands(&self) -> (bt_shell_common::palette::Commands, Vec<Origin>) {
        use bt_core::RecordState;
        use bt_shell_common::palette as rules;
        let key = self.key_window().map(|window| window.id());
        let mut walk: Vec<(usize, Retained<TerminalWindow>)> = self
            .windows()
            .iter()
            .cloned()
            .enumerate()
            .map(|(at, window)| (at + 1, window))
            .collect();
        walk.sort_by_key(|(_, window)| Some(window.id()) != key);
        let here = walk
            .iter()
            .find(|(_, window)| Some(window.id()) == key)
            .and_then(|(_, window)| window.try_selected_tab());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut commands = rules::Commands {
            now,
            free: here
                .as_ref()
                .is_some_and(|tab| Self::takes_a_line(&tab.focused_pane())),
            ..rules::Commands::default()
        };
        let mut origins = Vec::new();
        for (number, window) in &walk {
            let is_key = Some(window.id()) == key;
            for tab in window.tabs() {
                let title = tab.session_title().unwrap_or_else(|| "bateri".to_owned());
                let on_screen = is_key && here.as_ref().is_some_and(|here| here.id() == tab.id());
                for pane in tab.panes() {
                    let Some(session) = pane.session() else {
                        continue;
                    };
                    let records = session.command_records();
                    if session.on_alternate_screen() {
                        let program = records
                            .iter()
                            .find(|record| matches!(record.state, RecordState::Running(_)))
                            .and_then(|record| rules::program_of(&record.text));
                        commands.full_screen.push(rules::FullScreen {
                            tab: tab.id(),
                            program,
                        });
                    }
                    for record in records {
                        commands.items.push(rules::CommandFacts {
                            tab: tab.id(),
                            text: record.text.clone(),
                            remote: record.remote,
                            standing: record.state,
                            started: record.started.map(u64::from),
                            can_show: record.depth.is_some(),
                            can_copy: record.readable,
                            tab_title: title.clone(),
                            other_window: (!is_key).then_some(*number),
                            here: on_screen,
                        });
                        origins.push(Origin {
                            tab: tab.id(),
                            pane: pane.id(),
                            id: record.id,
                            line: rules::write_line(&record.text),
                            text: record.text,
                            directory: record.directory,
                            remote: record.remote,
                        });
                    }
                }
            }
        }
        (commands, origins)
    }

    /// Whether `pane` can take a line written to its prompt: a local shell with nothing running
    /// and no program on the whole screen. The same test ⌥⏎ on a folder makes.
    fn takes_a_line(pane: &TerminalPane) -> bool {
        pane.session().is_some_and(|session| {
            session.remote_mark().is_none()
                && session.running_command().is_none()
                && !session.on_alternate_screen()
        })
    }

    /// The ports of `ports` that were not listening when the palette was last opened, which is
    /// now: the baseline moves to what listens now.
    pub(crate) fn palette_fresh_ports(
        &self,
        ports: &[bt_shell_common::palette::PortFacts],
    ) -> Vec<String> {
        let mut seen = self.ivars().ports_seen.borrow_mut();
        let fresh = ports
            .iter()
            .filter(|port| !seen.contains(&port.key))
            .map(|port| port.key.clone())
            .collect();
        *seen = ports.iter().map(|port| port.key.clone()).collect();
        fresh
    }

    /// What choosing a command, or an action of its menu, comes to
    /// ([`bt_shell_common::palette::history_run`]) in window `window`, the palette's; the palette
    /// is down and the keyboard back with the tab on screen. **The line is left on a prompt, never
    /// run**: written to the idle pane on screen, to a new local tab's, or to a split's — and
    /// the idle test is made again here, because the pane may have started something since the
    /// palette was drawn.
    pub(crate) fn palette_history(
        &self,
        window: u64,
        how: bt_shell_common::palette::Use,
        origin: &Origin,
    ) {
        use bt_shell_common::palette::Use;
        let Some(window) = self.window(window) else {
            return;
        };
        let pasteboard = || objc2_app_kit::NSPasteboard::generalPasteboard();
        let on_screen = window.try_selected_tab();
        // A line that cannot be left on a prompt (it has a control character in it) is copied.
        let how =
            if origin.line.is_none() && matches!(how, Use::Write | Use::NewTab | Use::SplitRight) {
                Use::CopyCommand
            } else {
                how
            };
        // What a write comes to when the pane on screen does not take it.
        let how = match how {
            Use::Write
                if on_screen
                    .as_ref()
                    .is_some_and(|tab| Self::takes_a_line(&tab.focused_pane())) =>
            {
                Use::Write
            }
            Use::Write if origin.remote => Use::CopyCommand,
            Use::Write => Use::NewTab,
            other => other,
        };
        let start = || {
            origin.line.clone().map(|line| Start {
                directory: origin.directory.clone().filter(|dir| dir.is_dir()),
                line: Some(line),
                run: false,
                held: None,
                uuid: None,
                runs: PaneRuns::UserShell,
                program: None,
                tool: None,
            })
        };
        match how {
            Use::Write => {
                if let (Some(tab), Some(line)) = (on_screen, origin.line.clone()) {
                    if let Some(session) = tab.focused_pane().session() {
                        session.paste(line.into_bytes());
                    }
                } else {
                    crate::sheets::beep();
                }
            }
            Use::NewTab => match start() {
                Some(start) => self.new_tab_started(window.id(), Seat::Beside, Some(&start)),
                None => crate::sheets::beep(),
            },
            Use::SplitRight => {
                let (Some(tab), Some(start)) = (on_screen, start()) else {
                    crate::sheets::beep();
                    return;
                };
                if !tab.split_with_line(&start) {
                    self.new_tab_started(window.id(), Seat::Beside, Some(&start));
                }
            }
            Use::ShowOutput => {
                let found = self.tab(origin.tab).and_then(|tab| {
                    let pane = tab
                        .panes()
                        .into_iter()
                        .find(|pane| pane.id() == origin.pane)?;
                    let window = tab.window()?;
                    Some((tab, pane, window))
                });
                match found {
                    Some((tab, pane, window)) => {
                        window.bring_to_front(&tab, &pane);
                        if !pane.show_command(origin.id) {
                            crate::sheets::beep();
                        }
                    }
                    None => crate::sheets::beep(),
                }
            }
            Use::CopyCommand => {
                crate::clipboard::copy(&pasteboard(), Some(origin.text.clone()));
            }
            Use::CopyOutput => {
                let output = self
                    .tab(origin.tab)
                    .and_then(|tab| tab.panes().into_iter().find(|p| p.id() == origin.pane))
                    .and_then(|pane| pane.session()?.command_output(origin.id));
                match output {
                    Some(text) if !text.is_empty() => {
                        crate::clipboard::copy(&pasteboard(), Some(text));
                    }
                    _ => crate::sheets::beep(),
                }
            }
        }
    }

    /// The themes the palette lists, with their colours: the embedded ones and the files in
    /// `themes/`. A timed run has no user's themes to list.
    pub(crate) fn palette_themes(&self) -> Vec<bt_shell_common::palette::ThemeEntry> {
        let root = match self.inputs() {
            Inputs::User { config_root } => config_root,
            Inputs::Hermetic => None,
        };
        bt_shell_common::palette::theme_entries(root.as_deref())
    }

    /// Why the palette's settings rows cannot be written, in the words of the settings window's
    /// subtitle: the file cannot be read or parsed (`None` when it can), or there is no file to
    /// write at all (a timed run).
    pub(crate) fn palette_lock(&self) -> Option<String> {
        if !matches!(
            self.inputs(),
            Inputs::User {
                config_root: Some(_)
            }
        ) {
            return Some(format!("{} is not available", settings::FILE_NAME));
        }
        match &*self.ivars().settings_state.borrow() {
            settings::FileState::Locked(reason) => Some(reason.clone()),
            _ => None,
        }
    }

    /// The current settings — the path windows read. The borrow must be kept short:
    /// while the save-time path writes (`replace`), an open borrow ends in a panic.
    pub(crate) fn settings(&self) -> Ref<'_, Settings> {
        self.ivars().settings.borrow()
    }

    /// Whether the application is going ([`Ivars::terminating`]): a window that closes now
    /// is closed by the quit — AppKit closes them all after `applicationWillTerminate:` —
    /// and not by the user.
    pub(crate) fn is_terminating(&self) -> bool {
        self.ivars().terminating.get()
    }

    /// The shortcuts in effect ([`Ivars::keys`]): the table read against the file's `[keys]`.
    pub(crate) fn keys(&self) -> Rc<Resolved> {
        self.ivars().keys.borrow().clone()
    }

    /// A modifier was pressed twice, quickly and alone (`tab_bar::watch_command_key`): runs the
    /// command that has that double press, as its menu item would run on a key
    /// (`crate::menu::keys::run`). A command shares no key with the menu, so the first in the
    /// menu's order runs, as for a chord two commands share. Nothing runs while a field of
    /// Settings ▸ Keyboard listens — it hears the double press as one to give — and fn never
    /// does: macOS keeps it. A command whose double press is the Hotkey Window's does not run
    /// either ([`Resolved::held_by_hotkey`]): the tap that shows the window hears it first, and
    /// the same two taps would also run the command.
    pub(crate) fn double_pressed(&self, tapped: Tapped) {
        let Tapped::Modifier(modifier) = tapped else {
            return;
        };
        if crate::settings_window::is_recording(self.mtm()) {
            return;
        }
        let keys = self.keys();
        if let Some(command) = keys.owner_of_twice(modifier, "")
            && !keys
                .held_by_hotkey()
                .iter()
                .any(|held| held.name == command.name)
        {
            crate::menu::keys::run(self.mtm(), command.id);
        }
    }

    /// Reads `settings`' `[keys]` against the table and writes the result to the menu bar: the
    /// items' keys, the second keys' hidden copies, the keys of the menus the shell fills as they
    /// open (on their next opening, [`crate::menu::fill_themes`]). The tab bar's hints, the
    /// palette's numbers and the holds that show them read [`AppDelegate::keys`] when they next
    /// draw. What is wrong with the file (a name no command has, a key two commands share) is
    /// reported with the file's other problems (`Loaded::state`), not here.
    pub(crate) fn apply_keys(&self, settings: &Settings) {
        let resolved = Rc::new(shortcuts::resolve(settings));
        self.ivars().keys.replace(resolved.clone());
        if let Some(bar) = NSApplication::sharedApplication(self.mtm()).mainMenu() {
            crate::menu::keys::apply(self.mtm(), &bar, &resolved);
        }
        // The groups' keys sit in the bar's own model: it is given afresh, with the keys of now.
        for window in self.windows() {
            window.refresh_bar();
        }
    }

    /// The copy of the measurement ledger that goes to the window (the link).
    pub(crate) fn stats(&self) -> Option<Arc<Stats>> {
        self.ivars().stats.clone()
    }

    /// The new session's shell integration: the environment to add to the child **and** the dock
    /// share, from a single question ([`shell_integration_env`] behind the timed
    /// run's gate, then [`launch::with_dock`]).
    ///
    /// Both keys from **one borrow**: a reload falling between separate `borrow()`s
    /// could read the two from different files.
    pub(crate) fn shell_integration(&self) -> Integration {
        self.shell_integration_of(None)
    }

    /// [`Self::shell_integration`] for the shell at `shell`; `None` is the user's own. The same
    /// decision whichever it is: a shell with no script, or a bash too old, has none and no dock.
    fn shell_integration_of(&self, shell: Option<&Path>) -> Integration {
        let (setting, completion_list) = {
            let settings = self.ivars().settings.borrow();
            (settings.shell_integration, settings.shell_completion_list)
        };
        let identity = &self.ivars().identity;
        let wrapper = shell_integration_env(
            &self.inputs(),
            setting,
            completion_list,
            || shell.map(Path::to_path_buf).or_else(child::shell),
            |kind| identity.script_dir(kind),
            child::bash_version,
            ProcessEnv::current(),
        );
        launch::with_dock(
            identity,
            setting,
            wrapper,
            self.ivars().masters.as_deref().map(Masters::instance),
        )
    }

    /// Reads the settings at launch, writes them to [`Ivars::settings`] and hands the diagnostics
    /// to the subtitle source by source. The first window resolves the theme
    /// ([`AppDelegate::resolve_theme`]).
    ///
    /// In a timed run the loader is **never called** ([`Inputs::Hermetic`]) and the
    /// theme is the embedded `bateri`, without reading the appearance: `Settings::default()` is now
    /// `"system"` and had it been resolved to that, smoke would be affected by the machine's light mode.
    /// The font also stays at the renderer's launch value, i.e. `FontOptions::default()`
    /// — `cells=8 glyphs=6` is not tied to the machine's settings file.
    /// A broken file leaves the window open, with defaults
    /// ([`settings::Loaded::at_launch`], [`AppDelegate::choose_theme`]).
    ///
    /// The font goes to the window's renderer **only as a request** while the window is born
    /// ([`AppDelegate::open_window`] → [`TerminalPane::request_font`]):
    /// the atlas is opened in the `sync_geometry` that follows immediately and
    /// that also writes the font slot.
    ///
    /// The watching is set up here too, **before** reading (`watch` → setup is a
    /// one-shot): a save falling between launch and the first event must not be lost.
    fn load_settings(&self) {
        let Inputs::User { config_root } = self.inputs() else {
            return;
        };
        // The home directory could not be resolved: the file cannot be looked up and this must be
        // visible too — nobody sees stderr on a Dock launch, and the user's settings
        // would be silently ignored. The rule for an unreadable file
        // (`Loaded::at_launch`): the file may contain `osc52 = "off"`, the
        // clipboard falls to off.
        let (settings, messages) = match &config_root {
            Some(root) => {
                self.watch_config(root);
                let loaded = settings::load(root);
                self.ivars().settings_state.replace(loaded.state());
                let legacy = loaded.legacy_remote_integration();
                let read = loaded.at_launch();
                if legacy {
                    self.update_legacy_remote_integration(root);
                }
                read
            }
            None => (
                Settings::for_unusable_file(),
                vec![format!(
                    "home directory not found; {} is not read",
                    settings::FILE_NAME
                )],
            ),
        };
        self.post_notices(Source::Settings, messages);
        // What plays is told what the file says before anything is asked of it, as the first
        // reading is no change `apply_settings` would see.
        self.ivars()
            .feel
            .set_switches(crate::feel::Switches::of(&settings));
        self.ivars().settings.replace(settings);
    }

    /// Starts following the programs `[apps] sources` lists, with the list the settings
    /// hold now: the first check begins at once, on a thread of its own, and so does one a day
    /// ([`bt_shell_common::apps::Tracker`]). Nothing waits for it. Nothing in a timed run, which
    /// goes out to no network and writes no file of the person's.
    ///
    /// The list is the person's only if the file could be read: a file that could not
    /// (`FileState::Locked`) leaves the defaults, and a program the person added is not
    /// deleted for being missing from those.
    fn start_apps(&self) {
        if !matches!(self.inputs(), Inputs::User { .. }) {
            return;
        }
        let Some(home) = child::home() else {
            return;
        };
        let Some(config) = bt_shell_common::apps::Config::for_this_machine(crate::apps_path(
            &home,
            crate::profile().as_deref(),
        )) else {
            return;
        };
        let persons = !matches!(
            *self.ivars().settings_state.borrow(),
            settings::FileState::Locked(_)
        );
        let sources = self.settings().apps_sources.clone();
        let persons = persons && self.settings().apps_sources_whole;
        // What landed is asked of this computer's own kablo too, once the check that brought it
        // has ended, on the worker's thread: the programs on a machine are kablo's, and this
        // computer is a machine ([`bt_shell_common::apps::followed`]). The servers ask for theirs
        // when a connection to one is up ([`bt_shell_common::apps::Watches`]), and this computer's
        // own watch does the same when it says what it has.
        let after: bt_shell_common::apps::After = {
            let root = config.root.clone();
            Box::new(move || {
                // The Apps page shows what the check found, from the main thread.
                DispatchQueue::main().exec_async(|| {
                    // audit: a block running on the main queue is on the main thread by definition.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(delegate) = delegate(mtm) {
                        delegate.apps_changed();
                    }
                });
                if let Some(backend) = crate::hold_service::backend() {
                    // Only what this computer lacks of what it said it has in its last `package
                    // state`: a program that is here is left to the machine's own updating, which
                    // the person may have turned off, and a computer that has not said yet is asked
                    // for nothing, because its state comes and asks for the same.
                    let here = crate::apps_answerer()
                        .and_then(|answerer| {
                            answerer.machine(bt_shell_common::kablo::local::ACCOUNT)
                        })
                        .map(|machine| machine.installed);
                    let mut trouble = None;
                    for (name, why) in bt_shell_common::apps::followed::install_missing(
                        &backend,
                        &root,
                        here.as_deref(),
                    ) {
                        eprintln!("bateri: could not install {name} on this computer: {why}");
                        if name == bt_shell_common::web_links::BROWSER_PROGRAM {
                            trouble = Some(bt_shell_common::web_links::plain_reason(&why));
                        }
                    }
                    links_install_ended(trouble);
                } else {
                    links_install_ended(Some(
                        "bateri keeps no connection to kablo, which puts programs in place."
                            .to_owned(),
                    ));
                }
            })
        };
        match bt_shell_common::apps::Tracker::start(config, sources, persons, after) {
            Ok(tracker) => {
                let _ = self.ivars().apps.set(tracker);
            }
            Err(e) => eprintln!("bateri: could not start following programs: {e}"),
        }
    }

    /// The settings window, when it has been made.
    pub(crate) fn settings_window(&self) -> Option<Retained<SettingsWindow>> {
        self.ivars().settings_window.borrow().clone()
    }

    /// What the tracker says (the Apps page's rows): how each source stood at the last check
    /// that finished, whether one runs, when the last ended; `None` when no check could be started
    /// ([`Self::start_apps`] returned early or failed).
    pub(crate) fn apps_tracked(&self) -> Option<bt_shell_common::apps::page::Tracked> {
        self.ivars()
            .apps
            .get()
            .map(bt_shell_common::apps::Tracker::tracked)
    }

    /// Whether this bateri can look for a newer one: Sparkle is in the bundle (`make bundle`),
    /// as for the menu's "Check for Updates…".
    pub(crate) fn can_update(&self) -> bool {
        self.ivars().updater.get().is_some()
    }

    /// Apps ▸ Update bateri: the menu's "Check for Updates…".
    pub(crate) fn apps_update_bateri(&self) {
        if let Some(updater) = self.ivars().updater.get() {
            // SAFETY: `checkForUpdates:` is `SPUStandardUpdaterController`'s documented,
            // single-`id`-argument, no-return action; nil is the sender.
            let () = unsafe {
                objc2::msg_send![&*updater.controller, checkForUpdates: std::ptr::null::<AnyObject>()]
            };
        }
    }

    /// The followed programs that open files and folders ([`bt_shell_common::apps::opens`]).
    /// Read once and kept until the folders change ([`AppDelegate::apps_changed`], which every
    /// check of the sources and every approval ends in): a hover asks on every move, and the
    /// reading (a release's `app.json` and its signature, for each program) is not for the main
    /// queue to repeat.
    fn openers(&self) -> Rc<Vec<bt_shell_common::apps::opens::Opener>> {
        if let Some(openers) = self.ivars().openers.borrow().as_ref() {
            return Rc::clone(openers);
        }
        let openers = Rc::new(
            crate::apps_root()
                .map(|root| bt_shell_common::apps::opens::openers(&root))
                .unwrap_or_default(),
        );
        self.ivars().openers.replace(Some(Rc::clone(&openers)));
        openers
    }

    /// The program a ⌘-click on a path opens in on this Mac (`account` `None`) or on the server of
    /// `account`: the setting's, when it is a followed program that opens files and, on a server,
    /// one the server said it has. `None`: the path is no link. **This is no command of an
    /// agent**: the click is the person's, so `[commands] level` has no say in it.
    pub(crate) fn open_choice(
        &self,
        account: Option<&str>,
    ) -> Option<bt_shell_common::open_with::Choice> {
        let setting = self.settings().apps_open_with.clone();
        let choice = bt_shell_common::open_with::choose(&setting, &self.openers())?;
        let Some(account) = account else {
            // This Mac's own link is looked for where the path is stat'ed, not asked of the
            // machine's report, which a level of `off` never lets arrive.
            return Some(choice);
        };
        let said = crate::apps_answerer()?.machine(account)?;
        choice.is_on(Some(&said.installed)).then_some(choice)
    }

    /// A ⌘-click on a file, a folder or a web address, which the program the person chose opens: in a floating
    /// pane of `tab`, next to `from`. On this Mac the pane's terminal starts the program itself;
    /// on a server it is a new terminal of the server `from` shows, which runs it. The pane ends
    /// with the program. Nothing is typed to any shell: the words are made by
    /// [`bt_shell_common::open_with`]. Whether the program was started, or a program of that name
    /// that is open was handed the file: `false` when nothing came of it, which the caller of an
    /// address turns into the system's browser.
    pub(crate) fn open_program(
        &self,
        tab: &TerminalTab,
        from: &TerminalPane,
        open: launch::OpenProgram,
    ) -> bool {
        let launch::OpenProgram {
            name,
            target,
            server,
        } = open;
        // A file the program that opens it has open in this tab already is handed to it: a new
        // tab there, and the pane in front. Nothing is started.
        if let launch::OpenTarget::Path {
            thing: bt_shell_common::open_with::Thing::File,
            path,
            line,
        } = &target
            && self.hand_file(tab, from, &name, path, *line, server)
        {
            return true;
        }
        // The folder the program starts in: the folder that was clicked, or the one a file is in.
        // An address has none (a program that opens one reads no folder).
        let directory = match &target {
            launch::OpenTarget::Path { thing, path, .. } => {
                Some(bt_shell_common::open_with::directory(*thing, path))
            }
            launch::OpenTarget::Address(_) => None,
        };
        let start = if server {
            // The terminal is asked for on the server the pane shows one of, as ⌘D would, with the
            // program as what it runs and the folder it starts in.
            let Some((_, ssh, _)) = from.server_target() else {
                return false;
            };
            let Some((program, args)) = ssh.argv.split_first() else {
                return false;
            };
            if ssh.kind != RemoteKind::Ssh || program != "ssh" || args.is_empty() {
                return false;
            }
            let argv = match &target {
                launch::OpenTarget::Path { path, line, .. } => {
                    bt_shell_common::open_with::argv_server(&name, *line, path)
                }
                launch::OpenTarget::Address(url) => {
                    bt_shell_common::open_with::argv_address_server(&name, url)
                }
            };
            let Some(argv) = argv else {
                return false;
            };
            // The server by the word the program's own header will name it by.
            let place = from.kept_host().unwrap_or_else(|| ssh.label().into_owned());
            let opens = match &target {
                launch::OpenTarget::Path { path, .. } => {
                    launch::Opens::of(Some(place), &name, path)
                }
                launch::OpenTarget::Address(url) => {
                    launch::Opens::of_address(Some(place), &name, url)
                }
            };
            Start {
                held: Some(Held {
                    args: args.to_vec(),
                    resume: None,
                    // The pane is the program's and no more: it goes when the program does.
                    close_at_end: true,
                    opener: None,
                }),
                program: Some(launch::ProgramStart {
                    argv,
                    directory,
                    // The shell that was asked is this computer's, not the server's.
                    env: Vec::new(),
                    opens,
                }),
                runs: PaneRuns::UserShell,
                ..Start::default()
            }
        } else {
            // The link is where the installer of a machine puts it, under the home folder; the
            // folder of what this copy follows has none.
            let Some(bin) = child::home().map(|home| bt_shell_common::open_with::bin_here(&home))
            else {
                return false;
            };
            let argv = match &target {
                launch::OpenTarget::Path { path, line, .. } => {
                    bt_shell_common::open_with::argv_here(&bin, &name, *line, path)
                }
                launch::OpenTarget::Address(url) => {
                    bt_shell_common::open_with::argv_address_here(&bin, &name, url)
                }
            };
            let Some(argv) = argv else {
                return false;
            };
            let opens = match &target {
                launch::OpenTarget::Path { path, .. } => launch::Opens::of(None, &name, path),
                launch::OpenTarget::Address(url) => launch::Opens::of_address(None, &name, url),
            };
            // The program starts as it would typed in a new tab: with what the person's shell
            // has, as it last said. The shell is asked again behind this start, so that a
            // startup file changed since shows in the next one; nothing here waits for it.
            let env = child::login_env()
                .map(|env| env.to_vec())
                .unwrap_or_default();
            child::refresh_login_env();
            Start {
                directory: directory.map(PathBuf::from),
                program: Some(launch::ProgramStart {
                    argv,
                    directory: None,
                    env,
                    opens,
                }),
                runs: PaneRuns::Program { keep_open: false },
                ..Start::default()
            }
        };
        let (launch, _) = self.pane_launch(tab.id(), Some(from), Opening::Split, Some(&start));
        // Without the pipe to a server (the shell integration), the pane would be a shell of this
        // Mac that was never asked for the program.
        if server && launch.held.is_none() {
            eprintln!("bateri: there is no pipe to a server in this process");
            return false;
        }
        match tab.add_floating(self.mtm(), launch, None, None) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("bateri: {e}");
                false
            }
        }
    }

    /// View ▸ Inspect Page: the page inspector of `from`, in a floating pane of `tab` beside it,
    /// which shows the page the pane draws; where one is open already, it is closed. The pane is
    /// a tool of bateri's ([`launch::Tool`]): its process is bateri's own `tool-hold`, which says
    /// nothing, and it is born in this process, not in kablo. Whether an inspector was opened.
    pub(crate) fn open_inspector(&self, tab: &TerminalTab, from: &TerminalPane) -> bool {
        if from.is_tool() {
            return false;
        }
        let open = crate::inspector::inspectors_of(from.id());
        if !open.is_empty() {
            // Closed where it is, which is not always this tab: a pane that was moved takes its
            // inspector's card with it nowhere.
            for inspector in open {
                if let Some(pane) = crate::embed::pane(self.mtm(), inspector) {
                    pane.end_tool();
                }
            }
            return false;
        }
        // The program of the pane is this executable's own subcommand: where the application
        // found it is the identity's (a copy that has none opens no inspector).
        let Some(helper) = self.ivars().identity.helper.clone() else {
            eprintln!("bateri: there is no executable to hold the inspector's pane");
            return false;
        };
        let argv = vec![
            helper.to_string_lossy().into_owned(),
            bt_shell_common::tool_hold::SUBCOMMAND.to_owned(),
        ];
        let start = Start {
            program: Some(launch::ProgramStart {
                argv,
                directory: None,
                env: Vec::new(),
                opens: launch::Opens {
                    place: None,
                    program: "Page inspector".to_owned(),
                    what: crate::window::pane_name(from),
                },
            }),
            runs: PaneRuns::Program { keep_open: false },
            tool: Some(launch::Tool::Inspector { target: from.id() }),
            ..Start::default()
        };
        let (launch, _) = self.pane_launch(tab.id(), Some(from), Opening::Split, Some(&start));
        // Beside the pane it looks at: the page it reads is not covered by it where the tab has
        // room, and the person moves it from there as any card.
        let beside = bt_shell_common::floating::Area::beside(tab.area_of(from.id()));
        let at = Some((beside.x, beside.y));
        let size = Some((beside.width, beside.height));
        match tab.add_floating(self.mtm(), launch, at, size) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("bateri: {e}");
                false
            }
        }
    }

    /// A check ended: the Apps page, when it is open, shows what it found. Only that page is drawn
    /// again; the rest of the window has not changed.
    fn apps_changed(&self) {
        // What a click opens in is read from the same folders.
        self.ivars().openers.replace(None);
        // A program that landed may be the one the first click's card is waiting for, and the
        // releases are read in this turn, where nothing has been decided about links.
        self.links_progress();
        self.read_links_offer();
        let Some(window) = self.ivars().settings_window.borrow().clone() else {
            return;
        };
        if window.is_open() {
            let file = self.file_settings();
            window.refresh_apps(
                &file.apps_sources,
                &file.apps_open_with,
                file.apps_open_links_with.as_deref(),
                self.apps_tracked().as_ref(),
            );
        }
    }

    /// Checks the list again now: a key was approved on the Apps page, or the person asked
    /// (Check Now, Try Again). A tracker that never started is started; the page shows the ring
    /// at once.
    pub(crate) fn apps_check_now(&self) {
        match self.ivars().apps.get() {
            Some(tracker) => tracker.refresh(),
            None => self.start_apps(),
        }
        // The machines the person is connected to ask again too: what was read of the sources is
        // forgotten, and each `watch` is ended and started, which asks at once.
        if let Some(answerer) = crate::apps_answerer() {
            answerer.forget();
        }
        crate::apps_watches().ask_now();
        self.apps_changed();
    }

    /// The settings file was read and is the person's: the programs follow its list (a list the
    /// worker already has is not checked again). Only a `whole` list, one with nothing dropped
    /// from it, is one a program may be deleted for.
    fn follow_apps(&self, sources: &[String], whole: bool) {
        if let Some(tracker) = self.ivars().apps.get() {
            tracker.set_sources(sources.to_vec(), whole);
        }
    }

    /// The theme of a window born while no window exists: the theme the settings select,
    /// resolved for the appearance ([`AppDelegate::choose_theme`]). In a timed run
    /// the embedded `bateri` ([`Inputs::Hermetic`]).
    fn resolve_theme(&self) -> Theme {
        let Inputs::User { config_root } = self.inputs() else {
            return Theme::BATERI;
        };
        let settings = self.ivars().settings.borrow();
        self.choose_theme(config_root.as_deref(), &settings)
    }

    /// Resolves the theme the settings select for the current appearance and refreshes the theme slot
    /// — the **shared** path of launch and appearance change. An unusable
    /// theme is replaced by the embedded theme matching the appearance
    /// ([`settings::ThemeLoaded::or_embedded`]); keeping the on-screen theme
    /// would leave the other appearance's theme in place on an appearance change.
    ///
    /// The active theme file's source is also refreshed here, before reading:
    /// the name changes when the appearance changes and the old name's source
    /// would not see a write to its place in the new file.
    fn choose_theme(&self, config_root: Option<&Path>, settings: &Settings) -> Theme {
        let dark = self.dark_appearance();
        let name = settings.theme_for(dark);
        self.watch_theme(config_root, name);
        let (theme, messages) = settings::load_theme(config_root, name).or_embedded(dark);
        self.post_notices(Source::Theme, messages);
        theme
    }

    /// Live reload: a watch source has reported. "Settings…" also comes here after
    /// creating the directory ([`AppDelegate::edit_settings`]) —
    /// no source sees a directory created later (`watch`).
    ///
    /// Order, three rules:
    /// - **Set up first, then read** ([`AppDelegate::watch_config`],
    ///   [`AppDelegate::watch_theme`]); all are rebuilt on every event, and this is
    ///   how the stale handle of a moved file or a deleted directory is dropped.
    /// - **The settings file** ([`settings::Loaded::live`]): from an unusable or momentarily
    ///   missing file nothing is applied and [`Ivars::settings`]
    ///   does not change; the slot fills or empties according to its own source. Otherwise
    ///   a key that is not accepted keeps its current value
    ///   ([`settings::load_keeping`]) and the diff is taken: terminal options go
    ///   **entirely** to the session; the font goes to the renderer with the window's temporary point-size delta
    ///   ([`TerminalPane::apply_font`]) — with the delta reset if `size`
    ///   changed ([`Zoom::after_reload`]); the cursor style goes to the link
    ///   ([`bt_gpu::DisplayLink::set_cursor_motion`]). Once the file is read and applied the write
    ///   slot is emptied too: if the file Theme ▸ rejected was fixed, the rejection
    ///   slot is emptied too: if the file Theme ▸ rejected was fixed, the
    ///   rejection is no longer true.
    /// - **The theme is re-resolved on every event**, even if the settings file is broken
    ///   (with the name from the last good settings): the active theme file is a separate source and
    ///   which file reported is unknown. An unusable theme is not swapped in,
    ///   the on-screen one stays ([`settings::ThemeLoaded::or_current`]);
    ///   swapping in the same theme is a no-op, no frame is requested.
    ///
    /// No coalescing: one save yields several events (directory + file) and the
    /// later ones give an empty diff.
    fn reload_settings(&self) {
        self.reload_from(None);
    }

    /// [`AppDelegate::reload_settings`], for a caller that knows what the file held **before**
    /// the change this read brings (`before`): a write that ended a preview, whose slot holds
    /// the previewed settings, not the file's. The point-size rule compares against the file's.
    fn reload_from(&self, before: Option<Settings>) {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        // Every application goes to **every window**: the settings file is one and the windows
        // watch it together. If a window has no session yet (the sources
        // are set up inside `didFinishLaunching`, the event can land on the main queue only when that
        // returns), the methods look at their own slots and silently
        // return; this guards against a change of order.
        self.watch_config(&root);
        let file_before = before.unwrap_or_else(|| self.file_settings());
        // A value that is not accepted comes from the file's last settings (`load_keeping`): a
        // `scrollback` saved with the wrong type must not truncate the history.
        let loaded = settings::load_keeping(&root, &file_before);
        self.ivars().settings_state.replace(loaded.state());
        let legacy = loaded.legacy_remote_integration();
        let (loaded, messages) = loaded.live();
        self.post_notices(Source::Settings, messages);
        if let Some(file) = loaded {
            // The point-size delta is **per pane** and is reset in every pane with the same
            // rule — against the file's size, so a size a preview showed does not count as the
            // size the delta was made over.
            for pane in &self.all_panes() {
                pane.zoom_after_reload(&file_before.font, &file.font);
            }
            let font_reset = file_before.font.size != file.font.size;
            let shown = self.shown_over(&root, &file);
            let old = self.settings().clone();
            self.apply_settings(&old, shown, font_reset);
            self.follow_apps(&file.apps_sources, file.apps_sources_whole);
            self.post_notices(Source::Write, Vec::new());
        }
        self.apply_theme(&root);
        // The file may have changed from outside too (vnode): an open settings window
        // shows the file's state on every run.
        self.refresh_settings_window();
        if legacy {
            self.update_legacy_remote_integration(&root);
        }
    }

    /// `[remote] integration` is still the `true` or `false` of the earlier versions: it has
    /// been read as `"ask"` or `"off"` just now, and the file is made to say so — through the
    /// writer every edit uses, in place, a symbolic link followed, and not at all in a file
    /// that cannot be written or parsed (the value is read the same either way). It is
    /// written without applying: the settings hold the value already, and the watcher's read of
    /// the new text finds nothing left to rewrite. Runs on every read that finds the old value,
    /// the launch's and the watcher's: someone who types `true` again by hand gets it
    /// rewritten again.
    fn update_legacy_remote_integration(&self, root: &std::path::Path) {
        let _ = settings::write_edit(root, &SettingsEdit::RemoteIntegrationUpdated);
    }

    /// Applies the settings `new` where `old` was: the **one** way settings reach the screen —
    /// the file's read ([`AppDelegate::reload_from`]) and the palette's preview both come here,
    /// and neither of them is a write. Every applier reads `new` (or the slot, which holds it
    /// from the line below that replaces it), never the file.
    ///
    /// `font_reset`: the point-size delta was reset by the file's rule, so the panes are given
    /// their font again even if `old` and `new` agree on it.
    ///
    /// The theme is not here: it is resolved from a name and a file of its own
    /// ([`AppDelegate::apply_theme`]).
    fn apply_settings(&self, old: &Settings, new: Settings, font_reset: bool) {
        // Every application goes to **every window**, see [`AppDelegate::reload_from`].
        let windows = self.windows();
        let panes = self.all_panes();
        let changes = old.changes(&new);
        // This Mac's `bateri` command is a file the level decides: written when it is wanted,
        // taken away when it is not, for the shells that start next.
        if old.commands_level != new.commands_level {
            crate::hold_service::rewrite_files(bt_shell_common::kablo::local::ACCOUNT);
        }
        // What a level lets a program see is what `bateri events` tells it: a reader is told at the
        // level of now, and a machine whose commands are off ends its readers' streams.
        crate::agent::scene_moved();
        // The agents' hooks and skills are files too, on every machine: one that was turned on or
        // off (an agent's last reply, the `bateri` command's skill) is written or taken away on
        // this Mac and each server known.
        if crate::program::reply::REPLIERS.iter().any(|agent| {
            (agent.wanted)(old) != (agent.wanted)(&new)
                || (agent.skill_wanted)(old) != (agent.skill_wanted)(&new)
        }) {
            crate::hold_service::rewrite_all_files();
        }
        if changes.terminal {
            for pane in &panes {
                pane.set_terminal_options(&new);
            }
        }
        if changes.remote {
            for window in &windows {
                window.set_host_marks(&new);
            }
        }
        // The load indicator's form and interval: `off`
        // hides it at once, another form redraws the last value.
        if changes.stats {
            for pane in &panes {
                pane.set_stats_settings(&new.remote_stats);
            }
        }
        // The text's contrast floor: every pane's session draws its next
        // frame with it.
        if changes.contrast {
            for pane in &panes {
                pane.set_minimum_contrast(new.minimum_contrast);
            }
        }
        // The listening ports start or stop at once in every pane.
        if changes.ports {
            for pane in &panes {
                pane.set_ports_shown(new.shell_ports);
            }
        }
        // An open list of what Tab found goes at once; the shells that still ask are told no.
        if changes.completion_list {
            for pane in &panes {
                pane.set_completion_list(new.shell_completion_list);
            }
        }
        // The active environment's parts come and go at once in every pane.
        if changes.environment {
            let wants = crate::environment::Wants {
                python: new.shell_python_env,
                node: new.shell_node_version,
            };
            for pane in &panes {
                pane.set_environment_shown(wants);
            }
        }
        // The style and the dock's typing effects go to the link, not the session:
        // they change not which frame we draw but **how** we draw it.
        // The link is born inside `start_session` and this path runs after
        // it, but the order is not a contract: if the slot is empty the
        // launch call will give the same value anyway.
        let motion_changed = changes.motion;
        if motion_changed {
            for pane in &panes {
                pane.set_cursor_motion(&new);
                pane.set_scroll_bounce(&new);
            }
        }
        // The cursor's drawing numbers go to the link too, for the same reason: they change
        // **how** we draw, not which frame we draw.
        // `Changes::caret` is a separate field, because these do not go into
        // `TerminalOptions` and had they piggybacked on `changes.terminal`, a radius
        // change would have rebuilt the session from scratch.
        if changes.caret {
            for pane in &panes {
                pane.apply_caret(&new);
            }
        }
        // And a page's program is told how the terminal draws its cursor and its selection, in the
        // kit's words, when the keys behind it changed (the cursor's shape and blink are
        // `terminal`'s, its radius, glow, period and state `caret`'s, its motion `motion`'s). A
        // record the page reads and decides on: nothing of it reaches a page's editors from here.
        if changes.terminal || changes.caret || changes.motion {
            for pane in &panes {
                pane.set_terminal_look(&new);
            }
        }
        // `keep_running` is read when quitting; its live part is the permission
        // ⌘Q's reminder needs.
        let ask = leaving::asks_notification_permission(Some(old.keep_running), new.keep_running);
        crate::menu::set_end_programs_visible(self.mtm(), new.keep_running);
        // The shortcuts the file gives the commands: the menu's keys and everything that names
        // one. Before the slot is written, from `new`, as the arms above.
        // The hotkey window's shortcut is taken in the same resolution: the Keyboard page's
        // verdict and `problems()` read it.
        if changes.keys || changes.hotkey {
            self.apply_keys(&new);
        }
        // Where and how big the hotkey window is: in sight, it takes its new place at once.
        if changes.hotkey {
            self.hotkey_settings_changed(&new);
            self.apply_global_keys(&new);
        }
        // What the vibrations and the sounds may do: what a closed switch no longer lets play
        // ends here, not at the next ask.
        if changes.feedback {
            self.ivars()
                .feel
                .set_switches(crate::feel::Switches::of(&new));
        }
        self.ivars().settings.replace(new.clone());
        if ask {
            crate::uploader::request_notification_permission();
        }
        // **After** the settings are written: `apply_reduce_motion` is the shared path of
        // three callers and reads the value from the slot, not from the `new` in hand.
        // The style's path stayed separate because it takes the link directly;
        // merging the two would tie this path to `new` and make it
        // uncallable from the system notification.
        if motion_changed {
            self.apply_reduce_motion();
        }
        // **After** the delta is written: the pane applies the font with the new delta.
        if changes.font || font_reset {
            for pane in &panes {
                pane.set_font(&new.font);
            }
        }
        // The scroll bar's form, by `apply_reduce_motion`'s reasoning: the
        // shared path reads the slot. Its note in the settings window is
        // refreshed at the end. A save that changes the font **and** moves
        // to or from `"always"` resizes the grid twice (each path is its
        // own geometry refresh); only a hand edit does that — the window
        // writes one key at a time.
        if changes.scrollbar {
            self.apply_scrollbar();
        }
        // The top edge's mode goes to every **window** — each tab's panes
        // and its container's line together (`TerminalTab::set_content_edge`).
        // A save that also changes the font resizes the grid twice, the
        // scroll bar's case above.
        if changes.content_edge {
            let edge = new.content_edge;
            for window in &windows {
                window.set_content_edge(edge);
            }
        }
        // The veil over unfocused splits and the focus frame: each tab reads the
        // choice again.
        if changes.dim_splits || changes.focus_frame {
            for window in &windows {
                window.refresh_split_look();
            }
        }
        // Cards or lines, and where the capsules of minimized floating panes stand: every split
        // tab is laid out again.
        if changes.split_style || changes.minimized_panes {
            for window in &windows {
                window.apply_split_style();
            }
        }
        // What a row of the side column says: every bar is given its tabs again.
        if changes.tab_details {
            for window in &windows {
                window.refresh_bar();
            }
        }
        // The tabs in the title row or in the side column: every window places them again.
        if changes.tab_position {
            for window in &windows {
                window.apply_tab_position();
            }
        }
        // Turned on, every window takes the step its next drag would:
        // fitted to its lone pane's cells at once (a no-op when off).
        if changes.resize_in_steps {
            for window in &windows {
                window.fit_to_cells();
            }
        }
        // The tab icons' look or colors: every tab bar draws its chips again.
        if changes.tab_icons {
            for window in &windows {
                window.refresh_bar();
            }
        }
    }

    /// Resolves the theme the slot's settings select for the appearance and swaps it into every
    /// window; an unusable one is not swapped in, the on-screen one stays. Runs on every file
    /// event (the theme's own file is a separate source) and when a preview changes the name.
    fn apply_theme(&self, root: &Path) {
        let windows = self.windows();
        // The borrow is dropped before `set_theme`; the calls inside do not touch
        // `settings` (the pattern of `apply_appearance`).
        let theme = {
            let settings = self.ivars().settings.borrow();
            let name = settings.theme_for(self.dark_appearance());
            self.watch_theme(Some(root), name);
            let (theme, messages) = settings::load_theme(Some(root), name).or_current();
            self.post_notices(Source::Theme, messages);
            theme
        };
        if let Some(theme) = theme {
            for window in &windows {
                window.set_theme(theme);
            }
        }
    }

    /// The settings the file holds: the slot's, except while a preview is up, when the slot holds
    /// what the preview shows and the file's are the ones the preview sits on. Whatever asks what
    /// the file says (the next read's fallback, the values the palette's rows show, the settings
    /// window) asks here; the windows read the slot.
    pub(crate) fn file_settings(&self) -> Settings {
        match self.ivars().preview.borrow().as_ref() {
            Some(held) => held.file().clone(),
            None => self.settings().clone(),
        }
    }

    /// What the screen shows once the file reads `file`: `file` itself, or — while a preview is
    /// up — the preview over it (the preview's base moves to `file`). A file that no longer takes
    /// the preview's edit ends the preview.
    fn shown_over(&self, root: &Path, file: &Settings) -> Settings {
        let mut preview = self.ivars().preview.borrow_mut();
        let Some(held) = preview.as_mut() else {
            return file.clone();
        };
        match held.rebase(root, file) {
            Some(shown) => shown,
            None => {
                *preview = None;
                file.clone()
            }
        }
    }

    /// Shows `edit` on every window **without writing it** (`None`: takes back whatever was
    /// shown) — the palette's highlight on a setting's value. The file, its watcher and its
    /// comments are not touched; [`AppDelegate::end_preview`], a write
    /// ([`AppDelegate::save_edits`]) or the file's own change ends it. A file that takes no write
    /// takes no preview. The temporary point-size delta stays: it is the file's rule to reset it.
    pub(crate) fn preview_edit(&self, edit: Option<&SettingsEdit>) {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let Some(edit) = edit else {
            self.end_preview();
            return;
        };
        let Ok((held, shown)) = settings::Preview::show(&root, self.file_settings(), edit.clone())
        else {
            self.end_preview();
            return;
        };
        let old = self.settings().clone();
        self.ivars().preview.replace(Some(held));
        self.show(&root, &old, shown);
    }

    /// Takes back whatever a preview shows; the file's settings are on screen again. Nothing
    /// to do without one.
    pub(crate) fn end_preview(&self) {
        let Some(held) = self.ivars().preview.take() else {
            return;
        };
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let old = self.settings().clone();
        self.show(&root, &old, held.into_file());
    }

    /// Puts `new` on screen over `old` for a preview's sake: the settings, and the theme when its
    /// name changed with them.
    fn show(&self, root: &Path, old: &Settings, new: Settings) {
        let dark = self.dark_appearance();
        let theme_moved = old.theme_for(dark) != new.theme_for(dark);
        self.apply_settings(old, new, false);
        if theme_moved {
            self.apply_theme(root);
        }
    }

    /// The settings window's "Open settings.toml" button (it was once
    /// bateri ▸ Settings… itself): creates the file from the template if missing
    /// ([`settings::create_if_missing`]), re-sets up the watching and reads, and
    /// opens the file in the editor ([`open_in_editor`]).
    ///
    /// - A **timed run** creates no file ([`Inputs::Hermetic`]); if the home directory
    ///   could not be resolved, the settings slot has said so since launch.
    /// - **Re-reading after creating** ([`AppDelegate::reload_settings`]):
    ///   if the directory was just born, no source saw it. The template
    ///   states the defaults; for a user without a file the diff is empty and the screen
    ///   does not change.
    /// - **The error goes to the write slot, after reading**: reading empties that slot once the file is
    ///   applied, so if written first it would be erased at once. The slot
    ///   is also shown in the settings window's strip (the button is there); the next successful
    ///   read or write empties it.
    pub(crate) fn edit_settings(&self) {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let created = settings::create_if_missing(&root);
        self.reload_settings();
        let problem = match created {
            Err(err) => Some(format!(
                "{} could not be created: {err}",
                settings::FILE_NAME
            )),
            Ok(path) if !open_in_editor(&path) => Some(format!(
                "no editor could open {}; it is at {}",
                settings::FILE_NAME,
                path.display()
            )),
            Ok(_) => None,
        };
        // To the write slot: the settings window whose button was pressed shows that slot in its strip
        // — with no terminal window at all there is no subtitle either.
        // It is written after the read has emptied the slot, so it stays visible.
        if let Some(problem) = problem {
            self.post_notices(Source::Write, vec![problem]);
            self.refresh_settings_window();
        }
    }

    /// The settings window's Show in Finder: selects the settings file in a Finder window — the
    /// strip's answer to a file that cannot be written, where the way to the file is the point.
    /// A file that is not there (the folder could not be written either) shows the folder, which
    /// is where the file would be.
    pub(crate) fn reveal_settings(&self) {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let path = root.join(settings::FILE_NAME);
        let workspace = NSWorkspace::sharedWorkspace();
        if path.exists() {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            workspace.activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
        } else {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&root.to_string_lossy()));
            workspace.openURL(&url);
        }
    }

    /// View ▸ Theme ▸ Open Themes Folder: shows `themes/` under the settings directory in
    /// Finder. The folder is made if it is not there (the menu item is the way a user finds
    /// where theme files go); a folder that cannot be made, or shown, goes to the write slot
    /// like the settings file's own failures.
    pub(crate) fn show_themes_folder(&self) {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let folder = root.join(settings::THEMES_DIR);
        let problem = match std::fs::create_dir_all(&folder) {
            Err(err) => Some(format!(
                "{} could not be created: {err}",
                settings::THEMES_DIR
            )),
            Ok(()) if !open_in_editor(&folder) => Some(format!(
                "{} could not be shown; it is at {}",
                settings::THEMES_DIR,
                folder.display()
            )),
            Ok(()) => None,
        };
        if let Some(problem) = problem {
            self.post_notices(Source::Write, vec![problem]);
            self.refresh_settings_window();
        }
    }

    /// The View ▸ Theme ▸ choice: writes `theme` to the file
    /// ([`settings::write_edit`]) and applies it through **the path that reads the file**
    /// ([`AppDelegate::reload_settings`]) — the menu has no application path of its own,
    /// the only chain to the screen goes through the file.
    ///
    /// The read comes right after the write, without waiting for the watcher's event: if the
    /// directory was created a moment ago no source sees it (the rationale of "Settings…").
    /// The event that follows is an empty diff and a swap to the same theme, i.e. a no-op.
    ///
    /// The error goes to the **write slot**; a successful write empties the slot. A timed run
    /// does not write ([`Inputs::Hermetic`]); the menu is not populated in that branch anyway.
    fn save_theme(&self, name: &str) {
        self.save_edit(&SettingsEdit::Theme(name.to_owned()));
    }

    /// Writes a single key's new value to the file and applies it through the path that reads
    /// the file — the **shared** path of View ▸ Theme ▸, View ▸ Tabs ▸ and the settings window
    /// (the rationale of [`AppDelegate::save_theme`] applies as is). On a write error the
    /// window returns to the file's value: the control must not show a value that could
    /// not be written.
    pub(crate) fn save_edit(&self, edit: &SettingsEdit) {
        let _ = self.save_edits(std::slice::from_ref(edit));
    }

    /// [`AppDelegate::save_edit`] for several keys, in order, applied by **one** read — a
    /// choice that writes two keys (a theme for this appearance, and Match System) must not
    /// show the half between them. The first key that cannot be written stops the run; its
    /// message goes to the write slot and comes back.
    ///
    /// A preview ends here: the file says it now, or the write failed and the screen returns to
    /// the file's settings. The read that follows compares the point size against what the file
    /// held before, not against what the preview showed.
    pub(crate) fn save_edits(&self, edits: &[SettingsEdit]) -> Result<(), String> {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return Err(format!("{} is not available", settings::FILE_NAME));
        };
        let before = self.file_settings();
        for (written, edit) in edits.iter().enumerate() {
            if let Err(message) = settings::write_edit(&root, edit) {
                self.post_notices(Source::Write, vec![message.clone()]);
                if written > 0 {
                    // The keys before this one are in the file now: read it as the watcher
                    // would, so what the preview is taken back to is the file as it stands.
                    self.reload_from(Some(before));
                }
                self.end_preview();
                self.refresh_settings_window();
                return Err(message);
            }
        }
        self.ivars().preview.replace(None);
        self.post_notices(Source::Write, Vec::new());
        self.reload_from(Some(before));
        Ok(())
    }

    /// `bateri config` from a terminal of this computer (`agent`): the words run on this copy's
    /// settings ([`bt_shell_common::config_command`]), so a development copy's command changes the
    /// development copy's. A write is applied at once and ends a preview, as a change in Settings
    /// is ([`AppDelegate::save_edits`]); a timed run has no file and says so.
    pub(crate) fn run_config(&self, words: &[String]) -> bt_shell_common::config_command::Ran {
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return bt_shell_common::config_command::Ran {
                status: 1,
                stderr: format!("bateri: {} is not available\n", settings::FILE_NAME),
                ..Default::default()
            };
        };
        let before = self.file_settings();
        let ran = bt_shell_common::config_command::run(&root, words);
        if ran.wrote {
            self.ivars().preview.replace(None);
            self.post_notices(Source::Write, Vec::new());
            self.reload_from(Some(before));
        }
        ran
    }

    /// bateri ▸ Settings…: spawns the settings window (the first time), fills it with the
    /// active settings and brings it to the front. In a timed run and when the home directory
    /// cannot be resolved it does **nothing** ([`Inputs::Hermetic`]): there is no file to
    /// write, and `make smoke` never sees the window.
    fn show_settings_window(&self) {
        let Inputs::User {
            config_root: Some(_),
        } = self.inputs()
        else {
            return;
        };
        let window = self
            .ivars()
            .settings_window
            .borrow_mut()
            .get_or_insert_with(|| SettingsWindow::new(self.mtm()))
            .clone();
        // Its level first: ordered front over a hotkey window in sight, it is over it.
        self.sync_settings_level();
        // Show first: refreshing skips a hidden window. Both are in the same main
        // queue turn, no frame is drawn in between.
        window.show();
        self.refresh_settings_window();
    }

    /// Fills the open (or hidden) settings window with the active settings; a no-op if the window
    /// was never born. The settings borrow is **copied** before entering the window:
    /// this path runs from a control's action (write → `reload_settings` → here)
    /// and the window can come back and reach the delegate.
    ///
    /// The file's state comes from [`Ivars::settings_state`], the write error from the subtitle's
    /// write slot: both are a single source, the window keeps no copy of its own.
    /// The write slot is emptied on a successful write and once the file is read and
    /// applied, i.e. the strip goes away at that moment too.
    ///
    /// A closed window is not refreshed: reading the theme directory on every save,
    /// rebuilding four popups and opening CoreText for a missing font would be work
    /// nobody sees; reopening refreshes
    /// ([`AppDelegate::show_settings_window`]).
    pub(crate) fn refresh_settings_window(&self) {
        let Some(window) = self.ivars().settings_window.borrow().clone() else {
            return;
        };
        if !window.is_open() {
            return;
        }
        let Inputs::User {
            config_root: Some(root),
        } = self.inputs()
        else {
            return;
        };
        let settings = self.file_settings();
        let state = self.ivars().settings_state.borrow().clone();
        let write = self.ivars().notices.borrow().get(Source::Write).to_vec();
        let embedded = Theme::embedded_groups();
        let user = settings::user_theme_names(&root);
        let resolved = crate::settings_window::Resolved {
            reduce: self.reduce_motion(),
            scrollbar: self.scrollbar_mode(),
        };
        // The theme on screen for the file's choice, read without watching it: the pictures are
        // drawn in its colours.
        let dark = self.dark_appearance();
        // The pair Appearance's example shows, loaded the same way (a theme the folder no longer
        // has falls back to the embedded one for the appearance it is for).
        let (light, _) =
            settings::load_theme(Some(&root), &settings.light_theme).or_embedded(false);
        let (dark_theme, _) =
            settings::load_theme(Some(&root), &settings.dark_theme).or_embedded(true);
        // The one on screen is one of the pair while the theme follows the system: the pair's
        // copy is that theme, so it is not read from the folder a second time.
        let name = settings.theme_for(dark);
        let theme = if dark && name == settings.dark_theme {
            dark_theme
        } else if !dark && name == settings.light_theme {
            light
        } else {
            settings::load_theme(Some(&root), name).or_embedded(dark).0
        };
        // The user's themes in their own colours, for the galleries' cards: read here, where the
        // themes on screen are read, so the window reads no theme file.
        let user_themes: Vec<Theme> = user
            .iter()
            .map(|name| settings::load_theme(Some(&root), name).or_embedded(dark).0)
            .collect();
        let themes = crate::settings_window::ThemeLists {
            embedded: &embedded,
            user: &user,
            user_themes: &user_themes,
            on_screen: &theme,
            light: &light,
            dark: &dark_theme,
            dark_appearance: dark,
        };
        window.refresh(&settings, resolved, &state, &write, &themes);
    }

    /// Re-sets up the settings directory's sources. The new one is set up before the old one is dropped
    /// (`replace`): there is no gap between the two setups.
    fn watch_config(&self, root: &Path) {
        let watch = Watch::install(&settings::watched_paths(root), &watch_notify());
        self.ivars().config_watch.replace(Some(watch));
    }

    /// Re-sets up the active theme file's source; if there is no home directory the slot
    /// is emptied.
    fn watch_theme(&self, config_root: Option<&Path>, name: &str) {
        let watch = config_root
            .map(|root| Watch::install(&[settings::theme_path(root, name)], &watch_notify()));
        self.ivars().theme_watch.replace(watch);
    }

    /// Starts watching the system's light/dark appearance — **only in a user
    /// session** ([`Inputs`]).
    ///
    /// The source is the KVO of `NSApp.effectiveAppearance`, **not** the view's
    /// `viewDidChangeEffectiveAppearance`: the window's chrome carries the theme's
    /// appearance ([`TerminalWindow::apply_chrome`]) and a window with its appearance set
    /// stops inheriting from the system — from then on the view never sees the
    /// system's change (measured), it saw only
    /// the one we set ourselves.
    ///
    /// The observer is **not removed**: both `AppDelegate` and `NSApp` live for the
    /// lifetime of the process (the precedent of [`AppDelegate::observe_reduce_motion`]).
    fn observe_appearance(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let app = NSApplication::sharedApplication(self.mtm());
        // SAFETY: the observer is this class and it implements `observeValueForKeyPath:…`;
        // the context is null, because this is the only path watched. Both objects live
        // for the process's lifetime, so the registration leaves no dangling observer.
        unsafe {
            app.addObserver_forKeyPath_options_context(
                self,
                ns_string!("effectiveAppearance"),
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
    }

    /// The applier of an appearance change: if the theme follows the system, selects the theme
    /// matching the appearance through the same path as launch ([`AppDelegate::choose_theme`])
    /// and swaps it into the session and the chrome ([`TerminalWindow::set_theme`]).
    ///
    /// Four gates, in order:
    /// - **Timed run** ([`Inputs::Hermetic`]): the appearance is ignored, the theme
    ///   stays `bateri` — `make smoke` is not affected by the machine's light mode.
    /// - **The light/dark bit did not change** ([`Ivars::appearance_dark`]).
    /// - **No window has a session:** the last window closed (the app stays
    ///   open) or the only window's session is not yet born; a window being born
    ///   selects the theme from the appearance itself ([`AppDelegate::open_window`]).
    /// - **Fixed theme** (`theme = "{name}"`): the appearance does not touch the theme.
    ///
    /// If the theme comes out the same (`light_theme` and `dark_theme` the same name) the swap is a no-op
    /// and no frame is requested
    /// (`Session::set_theme`). The theme slot is still rewritten: this read is that
    /// source's current state.
    fn apply_appearance(&self) {
        let Inputs::User { config_root } = self.inputs() else {
            return;
        };
        let dark = self.dark_appearance();
        if self.ivars().appearance_dark.replace(Some(dark)) == Some(dark) {
            return;
        }
        // The settings window's pictures are drawn in the theme on screen and its Appearance
        // example tags the one the system is in: they follow the system as the terminals do. This
        // comes before the gates below, which end only the terminal windows' work.
        self.refresh_settings_window();
        // The bit is written **before** the gate: a change arriving while there is no window
        // counts as seen too, and a window born later selects the theme from the
        // appearance anyway.
        let windows = self.windows();
        if self.all_panes().iter().all(|pane| pane.session().is_none()) {
            return;
        }
        // The borrow is dropped at the end of `choose_theme`; the `post_notices` there
        // borrows only `notices`, it does not touch `settings`.
        let theme = {
            let settings = self.ivars().settings.borrow();
            if !settings.follows_system() {
                return;
            }
            self.choose_theme(config_root.as_deref(), &settings)
        };
        for window in &windows {
            window.set_theme(theme);
        }
    }

    /// Starts watching for the Mac logging out, restarting or shutting down —
    /// only in a user session ([`Inputs`]) — so a quit at that moment leaves
    /// no reminder that the programs keep running ([`window::kept_notice`]).
    /// `NSWorkspace`'s own centre, not removed: the precedent of
    /// [`AppDelegate::observe_reduce_motion`].
    fn observe_power_off(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `workspaceWillPowerOff:` is defined on this class and takes a
        // single `Option<&AnyObject>` argument; `self` lives for the process's
        // lifetime, so the centre's non-owning reference does not dangle. The
        // constant `NSString` is a name AppKit exposes.
        unsafe {
            center.addObserver_selector_name_object(
                self,
                sel!(workspaceWillPowerOff:),
                Some(NSWorkspaceWillPowerOffNotification),
                None,
            );
        }
    }

    /// Starts watching for the Mac waking up, so a connection to a server that
    /// looked open through the sleep is asked about at once and the ones waiting
    /// for their pause do not wait it out ([`crate::hold_service::wake`]).
    /// `NSWorkspace`'s own centre, not removed: [`AppDelegate::observe_power_off`]'s
    /// precedent.
    fn observe_wake(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `workspaceDidWake:` is defined on this class and takes a single
        // `Option<&AnyObject>` argument; `self` lives for the process's lifetime,
        // so the centre's non-owning reference does not dangle. The constant
        // `NSString` is a name AppKit exposes.
        unsafe {
            center.addObserver_selector_name_object(
                self,
                sel!(workspaceDidWake:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
        }
    }

    /// Starts watching for trackpads coming and going (a Bluetooth one reconnects as another
    /// device, a plugged one comes back), so that the trackpad a vibration is played on is found
    /// again ([`crate::feel::Feel::trackpads_changed`]); the Mac waking says the same
    /// ([`AppDelegate::observe_wake`]). Nothing is listed here: where no vibration was asked for
    /// yet, the first one lists the trackpads that are there.
    fn observe_trackpads(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let feel = Rc::downgrade(&self.ivars().feel);
        let trackpads = crate::feel::Trackpads::new(self.mtm(), move || {
            if let Some(feel) = feel.upgrade() {
                feel.trackpads_changed();
            }
        });
        let watch = trackpads.watch(self.mtm());
        let _ = self.ivars().trackpads.set((trackpads, watch));
    }

    /// ⌘Q under `keep_running = "quit"` kept the programs: the reminder that
    /// they keep running goes to the system with a delay ([`NOTICE_DELAY`] —
    /// it must arrive after bateri is gone) and the quit waits, bounded
    /// ([`NOTICE_WAIT`]), for the system to take it. No permission is asked
    /// here; without one the system drops the request.
    fn leave_quit_notice(&self, notice: window::Notice) {
        if self.ivars().powering_off.get() {
            return;
        }
        if let Some(taken) =
            crate::uploader::schedule_notification(notice.title, &notice.body, NOTICE_DELAY)
        {
            let _ = taken.recv_timeout(NOTICE_WAIT);
        }
    }

    /// Starts watching the system's Reduce Motion setting — **only in a user
    /// session** ([`Inputs`]).
    ///
    /// The notification comes from `NSWorkspace`'s **own** centre, not the default
    /// `NSNotificationCenter`; Apple publishes it that way and subscribing to the wrong
    /// centre would mean silently never hearing anything.
    ///
    /// The observer is **not removed**: `AppDelegate` lives for the process's lifetime
    /// (the `Retained` in `run()`) and the centre holds it without owning it anyway.
    /// The light/dark appearance's KVO ([`AppDelegate::observe_appearance`]) is
    /// likewise not removed.
    fn observe_reduce_motion(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `accessibilityDisplayDidChange:` is defined on this class and takes a single
        // `Option<&AnyObject>` argument; `self` lives for the process's
        // lifetime, so the centre's non-owning reference does not dangle.
        // The constant `NSString` is a name AppKit exposes (the precedent of
        // `NSRunLoopCommonModes`).
        unsafe {
            center.addObserver_selector_name_object(
                self,
                sel!(accessibilityDisplayDidChange:),
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
            );
        }
        self.apply_reduce_motion();
    }

    /// Gives the **resolved** value of Reduce Motion to all windows'
    /// links ([`AppDelegate::reduce_motion`]).
    ///
    /// It has three callers and all three re-ask the same question: launch
    /// ([`AppDelegate::observe_reduce_motion`]), the system notification and the settings
    /// file's save ([`AppDelegate::reload_settings`]). If the value
    /// did not change the call is a no-op (`bt_gpu::DisplayLink::set_reduce_motion`),
    /// so there is no need to merge the three paths. A window's first value
    /// lands in its own `start`; a window without a link is silently skipped.
    ///
    /// The wheel's mode also lands here ([`AppDelegate::smooth_scroll`]):
    /// Reduce Motion is its input, so all three triggers can change it too —
    /// had a second path been written, the system notification would
    /// skip it.
    fn apply_reduce_motion(&self) {
        let reduce = self.reduce_motion();
        let smooth = launch::smooth_scroll(&self.ivars().settings.borrow(), reduce);
        for pane in self.all_panes() {
            pane.set_reduce_motion(reduce);
            pane.set_smooth_scroll(smooth);
        }
        // The tab bars ask Reduce Motion themselves when they draw: their
        // rings stand still or turn, and their clocks follow.
        for window in self.windows() {
            window.refresh_bar();
        }
    }

    /// What is held now — the key watch (`tab_bar::watch_command_key`): with
    /// Select Tab's modifiers alone (⌘ unless the file moved them) the key window's bar shows its
    /// tabs' keys and every other bar hides them, with Select Group's its groups'.
    pub(crate) fn hold_changed(&self, hold: Hold) {
        // Every key press says "nothing held": walk the windows only when
        // something was.
        if self.ivars().hold.replace(hold) == hold && hold == Hold::Nothing {
            return;
        }
        let key = self.key_window().map(|window| window.id());
        for window in self.windows() {
            window
                .bar()
                .command_held(hold == Hold::Tabs && Some(window.id()) == key);
            window
                .bar()
                .group_held(hold == Hold::Group && Some(window.id()) == key);
        }
    }

    // ── Carrying a pane ([`crate::pane_drag`]) ───────────────────────────

    /// The session's cell: [`Session`] is out of it while it handles an event.
    pub(crate) fn pane_drag_cell(&self) -> &RefCell<Option<Session>> {
        &self.ivars().pane_drag
    }

    /// A press on pane `pane`'s header, at `at` (window coordinates): the start of a carry if the
    /// pane has anywhere to go, once the pointer has moved past the slop. A session that was left
    /// behind (a release the app never saw) is ended first.
    pub(crate) fn pane_press(&self, pane: u64, at: NSPoint) {
        self.ivars().pane_drag.replace(None);
        if let Some(session) = Session::press(self, pane, at) {
            self.ivars().pane_drag.replace(Some(session));
        }
    }

    /// The key window changed: a press that had not become a carry is dropped.
    pub(crate) fn key_window_resigned(&self) {
        // A carry that has left its window is a drag session, and the key moving away from the
        // window it is from (the system took it, an app switch) does not end it: it ends
        // with its session, whose source the cell keeps alive.
        let flying = self
            .ivars()
            .pane_drag
            .borrow()
            .as_ref()
            .is_some_and(Session::flying);
        if !flying {
            self.ivars().pane_drag.replace(None);
        }
    }

    /// Starts watching the system's scroll bar preference — **only in a user
    /// session** ([`Inputs`]; a timed run does not read it,
    /// [`resolve_scrollbar`]).
    ///
    /// Unlike Reduce Motion's, this notification is posted on the **default**
    /// centre (`NSScroller`'s header), not `NSWorkspace`'s; subscribing to
    /// the wrong one would silently never hear anything. Not removed: the
    /// [`AppDelegate::observe_reduce_motion`] precedent. The launch's
    /// resolved form is applied here once, which seeds the gate.
    fn observe_scroller_style(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: `preferredScrollerStyleDidChange:` is defined on this class
        // and takes a single `Option<&AnyObject>` argument; `self` lives for
        // the process's lifetime, so the centre's non-owning reference does
        // not dangle. The constant `NSString` is a name AppKit exposes.
        unsafe {
            center.addObserver_selector_name_object(
                self,
                sel!(preferredScrollerStyleDidChange:),
                Some(NSPreferredScrollerStyleDidChangeNotification),
                None,
            );
        }
        self.apply_scrollbar();
    }

    /// Starts watching the person's language and time zone — **only in a user session**
    /// ([`Inputs`]). Both notifications come from the **default** centre, and a view that is
    /// open is told in its `context` (specification §9.5) the moment either changes: a pane
    /// opened later reads them itself ([`TerminalPane::view_options`]). Not removed: the
    /// [`AppDelegate::observe_scroller_style`] precedent.
    fn observe_locale(&self) {
        let Inputs::User { .. } = self.inputs() else {
            return;
        };
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: `localeDidChange:` is defined on this class and takes a single
        // `Option<&AnyObject>` argument; `self` lives for the process's lifetime, so the
        // centre's non-owning reference does not dangle. The constants are names Foundation
        // exposes.
        unsafe {
            for name in [
                NSCurrentLocaleDidChangeNotification,
                NSSystemTimeZoneDidChangeNotification,
            ] {
                center.addObserver_selector_name_object(
                    self,
                    sel!(localeDidChange:),
                    Some(name),
                    None,
                );
            }
        }
    }

    /// Gives every pane the language and time zone the system has now. A zone read after the
    /// notification is the new one: Foundation drops its own cache before it posts it.
    fn apply_locale(&self) {
        let (locale, zone) = (
            crate::pencere_view::locale_tag(),
            crate::pencere_view::time_zone_name(),
        );
        for pane in self.all_panes() {
            pane.set_locale(locale.clone(), zone.clone());
        }
    }

    /// The system's scroll bar preference changed (main thread): the form is
    /// re-resolved, and the settings window's note, which says what
    /// "system" gives, follows a change.
    fn scroller_style_changed(&self) {
        if self.apply_scrollbar() {
            self.refresh_settings_window();
        }
    }

    /// **The one point where the scroll bar's resolved form changes**: the
    /// settings file's save ([`AppDelegate::reload_settings`]), the system's
    /// notification and the launch all come here and re-ask the same
    /// question ([`AppDelegate::scrollbar_mode`]). The same answer as last
    /// time does nothing; a new one goes to every pane — which hands it to
    /// its link and, when the always-up form comes or goes, resizes its grid
    /// by the track (`TerminalPane::set_scrollbar_mode`). `true` → the form
    /// changed, and the settings window's note with it.
    fn apply_scrollbar(&self) -> bool {
        let mode = self.scrollbar_mode();
        if self.ivars().scrollbar.replace(Some(mode)) == Some(mode) {
            return false;
        }
        for pane in self.all_panes() {
            pane.set_scrollbar_mode(mode);
        }
        true
    }

    /// The setting and the system's preference, in the form merged in
    /// [`resolve_scrollbar`].
    pub(crate) fn scrollbar_mode(&self) -> ScrollbarMode {
        let setting = self.ivars().settings.borrow().scrollbar;
        let mtm = self.mtm();
        resolve_scrollbar(&self.inputs(), setting, || launch::overlay_scrollers(mtm))
    }

    /// Is the wheel smooth ([`resolve_smooth_scroll`]).
    pub(crate) fn smooth_scroll(&self) -> bool {
        let reduce = self.reduce_motion();
        launch::smooth_scroll(&self.ivars().settings.borrow(), reduce)
    }

    /// The setting's three values and the system's answer, in the form merged in
    /// [`resolve_reduce_motion`].
    pub(crate) fn reduce_motion(&self) -> bool {
        let setting = self.ivars().settings.borrow().reduce_motion;
        resolve_reduce_motion(&self.inputs(), setting, launch::system_reduce_motion)
    }

    /// The app's effective appearance, i.e. whether the system's light/dark setting is dark.
    ///
    /// Reading from `NSApp` is **mandatory**: the window's and view's appearance now
    /// reflect the theme, not the system ([`TerminalWindow::apply_chrome`]) —
    /// reading from the view would say "light" for a user with a fixed light theme while the system is dark
    /// and the question that selects the theme would read its own answer.
    /// `bestMatchFromAppearancesWithNames` is AppKit's way of asking
    /// "is it dark" — comparing names would count the high-contrast dark
    /// appearance (`NSAppearanceNameAccessibilityHighContrastDarkAqua`) as
    /// light.
    pub(crate) fn dark_appearance(&self) -> bool {
        let appearance = NSApplication::sharedApplication(self.mtm()).effectiveAppearance();
        // SAFETY: two constant `NSString`s AppKit exposes; they live for the process
        // and are only read (the precedent of `NSRunLoopCommonModes`).
        let (aqua, dark_aqua) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        appearance
            .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[aqua, dark_aqua]))
            .is_some_and(|best| &*best == dark_aqua)
    }

    /// The decision on the entry points that open onto the user's world ([`Inputs`]).
    fn inputs(&self) -> Inputs {
        decide_inputs(self.ivars().run, child::home(), crate::profile().as_deref())
    }

    /// The **only** writer of the window subtitle: refreshes the source's slot,
    /// prints the diagnostics to stderr with the `bateri:` prefix and builds the subtitle.
    ///
    /// If a second path wrote to the subtitle the slots would lose their meaning: one would
    /// silently overwrite the other's diagnostic.
    ///
    /// **If the slot stays the same it does nothing** — neither stderr nor subtitle.
    /// The font slot is written at the end of `sync_geometry` and that path runs on every event during live
    /// resizing: a family that cannot be found would print one stderr line per event
    /// and the subtitle would be rebuilt needlessly. Saving the same
    /// faulty settings file a second time also no longer reprints the line;
    /// it is already in the subtitle.
    pub(crate) fn post_notices(&self, source: Source, messages: Vec<String>) {
        let subtitle = {
            let mut notices = self.ivars().notices.borrow_mut();
            if notices.get(source) == messages.as_slice() {
                return;
            }
            for message in &messages {
                eprintln!("bateri: {message}");
            }
            notices.replace(source, messages);
            notices.subtitle()
        };
        for window in self.windows() {
            window.set_notice(&subtitle);
        }
    }

    /// The **single** place of the app's teardown order; every exit path goes through here
    /// (`applicationWillTerminate:` and `runDeadline:`). A single
    /// window's close does not come here, nor does it wait (`TerminalWindow`'s
    /// `windowWillClose:`). The other way round it does: once `applicationWillTerminate:`
    /// returns, AppKit closes every window that is still open — when the programs are kept,
    /// all of them — and each close arrives at `windowWillClose:`. That close is this quit's, not
    /// the user's, so the first step here marks the application as going
    /// ([`AppDelegate::is_terminating`]): the terminals on servers are this function's to
    /// end or keep, and a window closed by the quit must not end them behind its back.
    ///
    /// Today there is a single call: the timed run reaches `process::exit`, the interactive ⌘Q
    /// AppKit's exit, and while the main thread waits the timer cannot
    /// fire. The steps are idempotent
    /// ([`TerminalWindow::begin_close`]); not a guard — a second call
    /// does not cause a second wait but the result becomes `AlreadyDone`.
    ///
    /// **Parallel, a single deadline**: first every window's
    /// teardown starts (the pacing stops, the `Waker` is removed, `SIGHUP` goes out), then
    /// all are waited for until the **same** `now + SHUTDOWN_GRACE` — the
    /// total wait of N tabs is one `SHUTDOWN_GRACE`, not N × `SHUTDOWN_GRACE`.
    /// A child that does not die is left behind. The only exception is the teardown thread
    /// failing to be created (OS thread limit): that branch has no bound and what will cut it
    /// in a timed run is the guard.
    ///
    /// **Windows stay in the list** (and in the copy here) until the wait ends:
    /// `DisplayLink`s live on the main thread, so the `Waker` copy held by Metal's
    /// completion block could be the last reference in the meantime and cannot hand
    /// synchronous work to the main queue — with the main thread waiting, the two would
    /// deadlock each other. The `ShellWake`s' `Waker` is already removed,
    /// so the copies left on the `"PTY teardown"` thread when the bound expires
    /// carry no `Waker` (`wake.rs` → Sahiplik).
    ///
    /// The returned result is the timed run's **measured** pane's
    /// ([`Ivars::measured`]; the first pane when there is none) — unless
    /// another pane's teardown panicked, which is returned instead: the smoke
    /// run's background tab closes here too, and a panic must not pass the
    /// gate because it happened in the tab that is not measured. On an
    /// interactive close the result is dropped — not collected, since nobody
    /// reads it.
    fn shutdown(&self) -> Option<Teardown> {
        // First: from here on a window that closes is closed by the quit (AppKit closes them
        // all once `applicationWillTerminate:` returns), and what the quit does to the
        // terminals on servers is decided below, by `keep_running`, not by those closes.
        self.ivars().terminating.set(true);
        // The watchdog's budget starts at **shutdown**, not at process start:
        // startup (GPU device, pipeline setup, first window) can take seconds
        // on a cold machine, and if that were deducted from the budget a
        // healthy run would go red with `_exit(70)`.
        if self.ivars().run.is_some() {
            crate::watchdog();
        }
        // The update's quit leaves the terminals kablo keeps for the bateri that starts next to
        // carry on: written down, so that it does not take them for a crash's leftovers.
        if self.ivars().leaving_for_update.take() {
            crate::hold_service::leave_for_update();
        }
        // The programs kablo keeps run on, if this quit keeps them: the reminder names those,
        // read before a pane closes.
        if self.ivars().quit_keeps.take() && !self.ivars().end_kept.get() {
            let foregrounds: Vec<_> = self
                .all_panes()
                .iter()
                .filter(|pane| pane.keeps_local_terminal())
                .map(|pane| pane.foreground())
                .collect();
            if let Some(notice) = window::kept_notice(&foregrounds, self.ivars().powering_off.get())
            {
                self.leave_quit_notice(notice);
            }
        }
        // Session restore's save comes **first**: the scrollback
        // is read from live sessions and `begin_close` below drops them.
        self.save_session();
        // The quit is clean from here, whatever `save_session` found to save (it saves nothing
        // for a launch that held no lock or gave the session up).
        self.mark_clean_quit();
        // What was fetched for Finder is deleted and taken off the pasteboard with the process: the
        // programs that wrote it end with it.
        crate::pane_offer::end_offers(None);
        let windows = self.windows();
        // A quit that ends the terminals kablo keeps says so **now**, before a pane's program is
        // signalled (once the stream is let go of, the service no longer knows which pane it
        // was), and waits for them, bounded: a server that does not answer is ended at the next
        // connection (the ledger keeps the request).
        //
        // That is all the pane's terminals are told: the quit that keeps them says nothing — the
        // panes close, their streams are let go of, and the terminals of this Mac and the ones
        // on servers run on, to be shown again by the bateri that starts next.
        let ends_kept = self.ivars().end_kept.take();
        let panes: Vec<_> = self
            .all_panes()
            .iter()
            .filter(|pane| {
                crate::leaving::told_of_the_end(
                    ends_kept,
                    crate::leaving::PaneKeeps {
                        shown: pane.shows_kept_terminal(),
                        local: pane.keeps_local_terminal(),
                        left_running: crate::hold_service::left_running(pane.uuid()),
                    },
                )
            })
            .map(|pane| pane.uuid().clone())
            .collect();
        if !panes.is_empty() {
            crate::hold_service::end_all(&panes);
        }
        // The panes' closes below end their remote sessions; the masters'
        // `exit` is `close_all`'s, under the shared deadline.
        if let Some(masters) = &self.ivars().masters {
            masters.begin_quit();
        }
        // One teardown per pane, across all windows' panes: all of them
        // start, then they are awaited in parallel up to a single deadline.
        let closing: Vec<_> = windows
            .iter()
            .flat_map(|window| window.begin_close())
            .collect();
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        // Our ssh masters end in parallel, under the same deadline;
        // a timed run has none.
        let masters = self.ivars().masters.clone().and_then(|masters| {
            std::thread::Builder::new()
                .name("ssh masters close".into())
                .spawn(move || masters.close_all(deadline))
                .ok()
        });
        // The result feeds the report (`teardown=`): if the session was never
        // born it is `None`, and that is an answer too — nothing to close.
        let results: Vec<_> = closing
            .into_iter()
            .map(|(pane, closing)| (pane, closing.map(|closing| closing.wait_until(deadline))))
            .collect();
        if let Some(masters) = masters {
            let _ = masters.join();
        }
        reported_teardown(&results, self.ivars().measured.get())
    }

    /// The smoke run's report and exit — called **after shutdown**.
    ///
    /// The order is deliberate: `shutdown()` waits, bounded though it is, and
    /// on a shutdown that exceeds even that bound the watchdog cuts the process
    /// with 70, so on such a shutdown the `frames=` line never appears. In the
    /// reverse order `make smoke` would give a green line and a red exit code.
    ///
    /// The line is written **explicitly** here; no path relies on `Drop`.
    /// `process::exit` does not run `Drop`, and the watchdog's `_exit(70)`
    /// skips even atexit.
    ///
    /// `teardown` is an argument, not an ivar: the **caller** knows the
    /// shutdown's result and storing it in an ivar would make it readable a
    /// second time. `quiet` is an argument too but for another reason: its
    /// value must be read **before** shutdown (in both callers' docs) and if
    /// read here `shutdown()`'s wait would be written into the quiet time.
    ///
    /// The counters are read from the **measured** pane ([`Ivars::measured`]),
    /// the background tab's from its own ([`Hidden`]). With no measured pane
    /// (it never opened; with no window at all startup had already exited)
    /// the counters are zero and the gate says `MissingCounter`.
    fn report_and_exit(&self, run: Run, teardown: Option<Teardown>, quiet: Option<Duration>) -> ! {
        let pane = self.measured_pane();
        // The frames still in flight are counted **before** `frames=` is read:
        // completion is polled by the ticks, and the link is
        // stopped, so nothing else would count them.
        if let Some(link) = pane.as_deref().and_then(TerminalPane::link) {
            link.drain();
        }
        let renderer = pane.as_deref().map(TerminalPane::renderer);
        // Four counters say four different things: `frames` is the number of
        // frames the GPU finished without error, `cells` the background cells
        // the sink produced, `glyphs` the glyphs drawn, `rules` the underlines
        // and strikeouts drawn. While one is zero the others cannot pass
        // green — frames>0 & cells=0 means "a window exists, no shell
        // output"; cells>0 & glyphs=0 means "cells are painted but there are
        // no letters", i.e. silently falling back to the blind-writing era:
        // without the `glyphs` gate `frames=1 cells=8 pipeline=ok` would be
        // printed even if the `frame()` boundary passed no characters. The
        // half `rules` closes is separate the same way: the boundary carries
        // five underline kinds and SGR 58, independent of `glyphs` — the smoke recipe's seven rule cells are inkless.
        //
        // What it does not cover — all four are **CPU** counters and `rules`
        // cannot see the style distinction on top of that; the whole boundary
        // is written down in `Frame::rule_count`, in one place. Only the half
        // specific to the smoke gate falls here: the token **never asks about
        // the face half** of the set — a build whose `Face` translation always
        // returns `Regular` prints the same four numbers, since a bold glyph is a glyph too. The gate for that half is
        // `bt-gpu`'s `sgr_flags_translate_to_four_faces` and
        // `bold_and_regular_draw_differently` tests.
        //
        // The four are carried in a **struct**, not as positional arguments:
        // three share a type and would compile if swapped.
        let (n, k, g, r) = (
            renderer.map_or(0, Renderer::frames),
            renderer.map_or(0, Renderer::last_bg_count),
            renderer.map_or(0, Renderer::last_glyph_count),
            renderer.map_or(0, Renderer::last_rule_count),
        );
        // The fifth counter `content` is in the same struct but from elsewhere: `frames` is GPU-side
        // (completion block), `content` on the main thread (`needs_update`).
        // The gate's upper bound depends on it and the lower bound is still on
        // `frames` — which question asks which counter is in [`verdict`].
        let link = pane.as_deref().and_then(TerminalPane::link);
        let counters = Counters {
            frames: n,
            content: link.map_or(0, DisplayLink::content_frames),
            cells: k,
            glyphs: g,
            rules: r,
            motion: link.map_or(0, DisplayLink::motion_frames),
            slide: link.map_or(0, DisplayLink::slide_frames),
        };
        // Settling is a **state, not a number**, hence outside `Counters`.
        // With no link (session never born) there is no pending animation
        // either: the counter half (`motion=0`) already yields `MissingCounter`
        // and the reader must not be sent after a false "animation did not stop" fault.
        let motion = if link.is_none_or(DisplayLink::motion_settled) {
            MotionState::Settled
        } else {
            MotionState::Unsettled
        };
        // The background tab since it left the screen: its link is stopped
        // like the measured one, so these are the deadline's numbers. Not
        // drained — its finished GPU frames are not what is asked.
        let background = self.ivars().background.get().and_then(|hidden| {
            let pane = self.timed_pane(hidden.pane)?;
            let link = pane.link()?;
            Some(Background {
                frames: drawn_frames(link).saturating_sub(hidden.frames),
                wakes: link.requests().saturating_sub(hidden.wakes),
            })
        });
        // The fifth token `slots=U/T` is a **counter**, not a gate: it says how many of the atlas's
        // slots are filled and a measurement will read the occupancy ratio from it. It stays out of the
        // gate because of its meaning: an empty atlas is legitimate (a frame with no glyphs) and so
        // is a full one — the failure threshold is unknown until measured, and an unmeasured number
        // is not written into the gate. Same for `requests=`: the frame **request** sees
        // what `frames` cannot
        // but its threshold was not measured.
        let report = Report {
            counters,
            atlas: renderer.map_or((0, 0), Renderer::atlas_occupancy),
            color_atlas: renderer.map_or((0, 0), Renderer::color_atlas_occupancy),
            workload: run.workload,
            requests: link.map_or(0, DisplayLink::requests),
            quiet,
            teardown,
            // If the gate was closed the ledger was never born; `Option` carries that and the
            // report says `samples=off` — not an invented zero.
            measured: self.ivars().stats.as_deref().map(|stats| {
                Measured::read(stats, renderer.is_some_and(Renderer::gpu_timing_supported))
            }),
            background,
        };
        // Tokens appear **only** on the success line and only on stdout: that is
        // the machine contract. Error lines carry the same numbers but not in
        // token form, or a CI step looking for `frames=` would read a frame
        // count from a failed run.
        let secs = run.seconds;
        match verdict(counters, run.workload, teardown, motion, quiet, background) {
            Verdict::Pass => {
                println!("{}", report.token_line());
                std::process::exit(0);
            }
            // Separate message because separate fault: here all five counters
            // are in place and sending the reader looking for a zero would waste
            // time. The number over the limit is `content`, but the line also
            // states `frames` and `requests`: read together, the fault can be told
            // apart as "damage is streaming" (all three high) or "motion is not
            // settling" (`frames` high, `content` not).
            Verdict::ExcessFrames { limit } => eprintln!(
                "bateri: idle-zero-frames broke — {c} content frames drawn in the {secs}-second run (total frames {n}, frame requests {}, {}), upper limit {limit}",
                report.requests,
                quiet_phrase(report.quiet),
                c = counters.content,
            ),
            // The witness never came, so the background tab's zero says
            // nothing; the message names which half was missing.
            Verdict::BackgroundUnwoken => match background {
                Some(back) => eprintln!(
                    "bateri: the background tab got no damage notice while hidden in the {secs}-second run — its {} frames drawn while hidden prove nothing (the recipe's second print must arrive after the measured tab opens)",
                    back.frames,
                ),
                None => eprintln!(
                    "bateri: the {secs}-second smoke run recorded no background tab — the first tab had no link when the measured one opened"
                ),
            },
            // A hidden tab drew: the count and the notices that came while it
            // was hidden, so the reader can tell "the gate let damage through"
            // (both high) from "something draws without damage".
            Verdict::BackgroundDrew => eprintln!(
                "bateri: zero-frames-in-a-background-tab broke — the hidden tab drew {} frames in the {secs}-second run (content, motion and slide frames since it left the screen; {} damage notices while hidden)",
                background.map_or(0, |back| back.frames),
                background.map_or(0, |back| back.wakes),
            ),
            Verdict::MissingCounter { required } => eprintln!(
                "bateri: in the {secs}-second run frames drawn {n}, content frames {c}, cells produced {k}, glyphs drawn {g}, rules drawn {r}, motion frames {m}, {} ({required})",
                quiet_phrase(report.quiet),
                c = counters.content,
                m = counters.motion,
            ),
            // The stop condition broke. Counters are in place and the frame limit
            // may not be exceeded — a slow animation passes both; what turns it red
            // is that it is still in flight at the deadline.
            Verdict::MotionUnsettled => eprintln!(
                "bateri: at the end of the {secs}-second run the animation had still not settled — a stop condition is broken (motion frames drawn {m}, {})",
                quiet_phrase(report.quiet),
                m = counters.motion,
            ),
            // The leak neither exceeded the limit nor passed through the motion
            // infrastructure: only the trace it left remains. The message states
            // the floor **and** the measured value together, since the gap
            // between them gives the leak's period — so the reader can answer
            // "how often does it ask for frames" from the line.
            Verdict::QuietTooShort { floor } => eprintln!(
                "bateri: at the end of the {secs}-second run frames were still flowing — {} (at least {} expected; content frames {c}, motion frames {m}, frame requests {})",
                quiet_phrase(report.quiet),
                ms(floor),
                report.requests,
                c = counters.content,
                m = counters.motion,
            ),
            // Counters are in place but there was a panic on the shutdown path: the token line
            // is not printed so a CI step looking for `frames=` does not
            // mistake this run for a measurement.
            Verdict::ShutdownPanicked { which } => eprintln!(
                "bateri: panic on the shutdown path ({which}) — counters are in place but the run is not valid"
            ),
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use bt_core::{CursorMotion, SmoothScroll};
    use bt_gpu::DOCK_ROWS;

    use super::*;
    use crate::launch::{dock_rows_at_birth, smooth_scroll as resolve_smooth_scroll, with_helper};

    #[test]
    fn undo_move_is_given_up_where_the_keyboard_is_and_not_where_a_view_merely_is() {
        assert!(undo_is_not_ours(true, false), "a field being edited");
        assert!(undo_is_not_ours(false, true), "the keyboard is in a view");
        assert!(!undo_is_not_ours(false, false));
        // `undo_ready` asks where the keyboard is. A pane that shows a view and has the focus
        // while the keyboard is in the tab bar or a field of the window used to refuse ⌘Z.
        let source = include_str!("app.rs");
        let at = source.find("    fn undo_ready(").expect("undo_ready");
        let body = &source[at..at + source[at..].find("    fn undo_move(").expect("next")];
        assert!(
            body.contains("keyboard_in_view(") && !body.contains("shows_view()"),
            "the pane's showing a view is not where the keyboard is"
        );
    }

    /// [`super::shell_integration_env`] as the zsh and fish tests ask it: their two process
    /// variables, an up-to-date bash, and the environment alone as the answer.
    fn zsh_or_fish_env(
        inputs: &Inputs,
        setting: ShellIntegration,
        shell: impl FnOnce() -> Option<PathBuf>,
        script_dir: impl FnOnce(child::ShellKind) -> Option<PathBuf>,
        zdotdir: Option<OsString>,
        data_dirs: Option<OsString>,
    ) -> Vec<(String, String)> {
        super::shell_integration_env(
            inputs,
            setting,
            true,
            shell,
            script_dir,
            |_| Some(child::BashVersion::new(5, 3)),
            ProcessEnv {
                zdotdir,
                data_dirs,
                env: None,
            },
        )
        .env
    }

    /// The **measured** tail of a healthy smoke run (2026-09-16, the lowest of
    /// thirty-seven runs: `1742,29 ms`).
    /// Tests that do not ask about the gate get this so the `quiet` arm does not
    /// shadow what they do ask; the arm's own tests are below and name the
    /// floor explicitly.
    const HEALTHY_QUIET: Option<Duration> = Some(Duration::from_millis(1742));

    /// A healthy smoke run's background tab: no frame while hidden, the
    /// recipe's second print as its one damage notice. Tests that do not ask
    /// about the background arms get this; theirs name it explicitly.
    const HEALTHY_BACK: Option<Background> = Some(Background {
        frames: 0,
        wakes: 1,
    });

    fn report(counters: Counters, workload: Workload) -> Report {
        Report {
            counters,
            atlas: (13, 2048),
            // The color plane is **empty**: the smoke recipe runs `/bin/sh` and
            // prints no emoji, so this is the number a healthy run expects.
            color_atlas: (0, 2048),
            workload,
            requests: 4,
            quiet: Some(Duration::from_millis(2950)),
            teardown: Some(Teardown::Clean),
            measured: None,
            // The smoke run's background tab stayed dark while a notice came;
            // the measurement load has none.
            background: HEALTHY_BACK.filter(|_| workload == Workload::Smoke),
        }
    }

    fn smoke_counters() -> Counters {
        Counters {
            frames: 1,
            content: 1,
            cells: 8,
            glyphs: 6,
            rules: 15,
            // The trace of the recipe's cursor motion; if it were zero the gate
            // would say `MissingCounter` (see `Counters::motion`).
            motion: 3,
            // The trace of the slide. A different number from `motion` **on purpose**: the two are
            // not counts of the same frames, they are witnesses of two separate animators.
            slide: 2,
        }
    }

    #[test]
    fn smoke_counts_unchanged() {
        // The half of the smoke contract that must stay **bit for bit** the same. Adding a token
        // is free; these four stand in this order, with these values and at the
        // **start** of the line — whoever reads `make smoke` (and `proje.md`'s
        // verification table) searches for them as text.
        let line = report(smoke_counters(), Workload::Smoke).token_line();
        assert!(
            line.starts_with("frames=1 cells=8 glyphs=6 rules=15 "),
            "smoke counters moved: {line}"
        );
    }

    #[test]
    fn token_line_preserves_old_tokens() {
        // The contract: **never deleted, only added.** A token that drops while the report
        // grows is silent — the reader can skip one it does not know, but
        // cannot look for one that vanished.
        let line = report(smoke_counters(), Workload::Smoke).token_line();
        for token in [
            "frames=1",
            "cells=8",
            "glyphs=6",
            "rules=15",
            "slots=13/2048",
            "load=smoke",
            "requests=4",
            "teardown=clean",
        ] {
            assert!(line.contains(token), "{token} dropped: {line}");
        }
        assert!(line.ends_with(" pipeline=ok"), "{line}");

        // The four new keys are **permanent** too: from today the contract puts them on the
        // "never deleted" side as well. `slide=` arrived later and sat next to `motion=` —
        // the token is **never deleted, only added**.
        for token in [
            "content=1",
            "motion=3",
            "slide=2",
            "quiet=2950.00ms",
            // Arrived with the colour plane and sits **right next to** `slots=`: the two are
            // the atlas's two planes and are read side by side. It was put in the list the same
            // day, because the "never deleted" promise is a promise only if
            // a guard exists — the list above protects only the **old** tokens.
            "slots2=0/2048",
            // The background tab's pair arrived with tabs and is **permanent**
            // from that day, in its place: last before `pipeline=ok`.
            "back=0",
            "back_wakes=1",
        ] {
            assert!(line.contains(token), "{token} missing: {line}");
        }
        assert!(
            line.ends_with(" back=0 back_wakes=1 pipeline=ok"),
            "the background pair stands last, before pipeline=ok: {line}"
        );
        // Its position is part of the contract too: `slots=` and `slots2=` side by side. Were they apart,
        // someone reading the line by eye could not connect the two planes.
        assert!(
            line.contains("slots=13/2048 slots2=0/2048 "),
            "the two planes' tokens must stand side by side: {line}"
        );

        // With the gate closed the measurement tokens are **absent**, and `samples=0` is absent too: zero
        // would be confused with "the gate was open but no samples were collected", and
        // the blindness this closes is exactly that.
        assert!(line.contains(" samples=off"), "{line}");
        assert!(!line.contains("cpu_frame_p95"), "{line}");
        assert!(!line.contains("startup="), "{line}");

        // `load=` changes with the workload and the string sits next to the type.
        let load = report(
            Counters {
                frames: 9,
                content: 9,
                cells: 0,
                glyphs: 12,
                rules: 0,
                motion: 0,
                slide: 0,
            },
            Workload::Load,
        )
        .token_line();
        assert!(load.contains("load=load"), "{load}");
        // The measurement load has one tab: the pair says so in its own word,
        // not with a zero that would read "it stayed dark".
        assert!(load.contains(" back=none back_wakes=none "), "{load}");
    }

    #[test]
    fn quiet_token_says_none_when_nothing_was_drawn() {
        // `quiet=` prints no invented zero: zero would mean "frames were flowing at
        // the deadline" and be confused with a run where no frame was ever drawn
        // (the same rule as `samples=off`).
        //
        // This arm is **unreachable** on the token line — if no frame was drawn `frames=0`
        // and the gate says `MissingCounter`, so the line is never printed. It is tested
        // anyway: `Report` can represent it, and the gate's `quiet` arm
        // puts `None` in the same bucket as a tail below the floor
        // (`a_short_tail_fails_the_gate`).
        let mut r = report(smoke_counters(), Workload::Smoke);
        r.quiet = None;
        let line = r.token_line();
        assert!(line.contains(" quiet=none "), "{line}");
        assert!(!line.contains("quiet=0"), "{line}");
    }

    #[test]
    fn quiet_phrase_stays_out_of_the_token_contract() {
        // The diagnostic phrase is the failed run's **only** `quiet` record (the token line is printed only
        // on green), but it must not look like a token: a reader searching for `quiet=`
        // must not read a number from a failed run.
        let phrase = quiet_phrase(Some(Duration::from_millis(1745)));
        assert!(phrase.contains("1745.00ms"), "{phrase}");
        assert!(!phrase.contains("quiet="), "{phrase}");
        assert_eq!(quiet_phrase(None), "no frames drawn");
    }

    #[test]
    fn measured_tokens_report_every_column() {
        // With the gate open **each** of the three columns gets its own token and the GPU
        // falling short becomes visible: `samples=` and `gpu_samples=` are separate numbers,
        // because Metal's zero timestamp can let a frame be written for the CPU but not
        // for the GPU.
        let mut r = report(smoke_counters(), Workload::Load);
        r.measured = Some(Measured {
            startup: Some(Duration::from_millis(284)),
            cpu_samples: 594,
            dropped: 2,
            gpu_samples: 591,
            gpu_rejected: 3,
            cpu_frame: Some((Duration::from_micros(1800), Duration::from_micros(4100))),
            cpu_encode: None,
            gpu: Some((Duration::from_micros(2200), Duration::from_micros(5000))),
            gpu_supported: true,
        });
        let line = r.token_line();
        for token in [
            "samples=594",
            "dropped=2",
            "gpu_samples=591",
            "gpu_discarded=3",
            &format!("floor={MIN_SAMPLES}"),
            "cpu_frame_p95=1.80ms",
            "cpu_frame_max=4.10ms",
            "gpu_p95=2.20ms",
            "gpu_max=5.00ms",
            "startup=284.00ms",
        ] {
            assert!(line.contains(token), "{token} missing: {line}");
        }
        // A column below the floor **prints no number** and the reason can be read in the same
        // line's `samples=`/`floor=` pair. p95 and worst are silent
        // together: with few samples they are the same element anyway.
        assert!(line.contains("cpu_encode_p95=insufficient"), "{line}");
        assert!(line.contains("cpu_encode_max=insufficient"), "{line}");
        // Without timestamp support the GPU keys stay and say why there is
        // no number (a token is never deleted).
        if let Some(m) = r.measured.as_mut() {
            m.gpu_supported = false;
        }
        let line = r.token_line();
        assert!(line.contains("gpu_p95=unsupported"), "{line}");
        assert!(line.contains("gpu_max=unsupported"), "{line}");
    }

    #[test]
    fn lookup_skips_closed_panes() {
        // (id, closed?): a pane whose close has begun is not found even if it is
        // still in the list; an open one is found; an unknown id finds nothing.
        let panes = [(1_u64, false), (2, true), (3, false)];
        let find = |id| find_open(panes, |&(pane, closed)| (pane == id, closed));
        assert_eq!(find(1), Some((1, false)));
        assert_eq!(find(2), None, "a closed pane must not be found");
        assert_eq!(find(3), Some((3, false)));
        assert_eq!(find(4), None);
    }

    #[test]
    fn idle_limit_catches_excess_frames() {
        // The upper bound's operand is `content`, the lower bound's is `frames`. In a healthy
        // run the two are equal, so the helpers set `frames = content`;
        // the case where they diverge has its own test below.
        let counters = |content, cells, glyphs, rules| Counters {
            frames: content,
            content,
            cells,
            glyphs,
            rules,
            // The trace of a healthy smoke run; what this test asks about is the
            // `content` limit, the motion gate has its own below.
            motion: 3,
            slide: 2,
        };
        let clean = Some(Teardown::Clean);
        let settled = MotionState::Settled;
        let smoke = |n, k, g, r| {
            verdict(
                counters(n, k, g, r),
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            )
        };
        let load = |n, k, g, r| {
            verdict(
                counters(n, k, g, r),
                Workload::Load,
                clean,
                settled,
                HEALTHY_QUIET,
                None,
            )
        };
        let excess = Verdict::ExcessFrames {
            limit: IDLE_FRAME_LIMIT,
        };

        // **The whole of this change is in these two lines.** The gate stopped looking at `frames`:
        // motion frames legitimately inflate `frames` and the limit must
        // not see them. The reverse direction is bound too — if `content` overflows, a
        // low `frames` does not save it.
        let mixed = |frames, content| {
            verdict(
                Counters {
                    frames,
                    content,
                    cells: 8,
                    glyphs: 6,
                    rules: 15,
                    motion: 3,
                    slide: 2,
                },
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            )
        };
        assert_eq!(
            mixed(200, 1),
            Verdict::Pass,
            "motion frames do not enter the gate"
        );
        assert_eq!(
            mixed(1, 200),
            excess,
            "content frames cannot escape the gate"
        );

        // Today's smoke run itself: one frame, eight cells, six
        // glyphs, fifteen rules.
        assert_eq!(smoke(1, 8, 6, 15), Verdict::Pass);
        // The limit itself passes, one over fails. The old gate (`n > 0`) saw zero
        // but not excess, and the symptom of a change that breaks idle-zero-frames is
        // exactly excess frames.
        assert_eq!(smoke(IDLE_FRAME_LIMIT, 8, 6, 15), Verdict::Pass);
        assert_eq!(smoke(IDLE_FRAME_LIMIT + 1, 8, 6, 15), excess);
        // The **measured** ceiling of a healthy run (2026-09-12, once in thirty-one
        // runs): four frames are legitimate and must pass. The old limit (`2`) turned
        // a correct build red exactly here.
        assert_eq!(smoke(4, 8, 6, 15), Verdict::Pass);
        // The **measured** low end of a broken run: when idle-zero-frames was broken
        // on purpose the lowest count over nine runs was 49. The limit has to
        // catch that.
        assert_eq!(smoke(49, 8, 6, 15), excess);
        assert_eq!(smoke(354, 8, 6, 15), excess);
        // Under the `Load` workload the flow is the work itself: the same number must pass. The limit's
        // dependence on the workload is written in one place and tested here.
        assert_eq!(load(354, 8, 6, 15), Verdict::Pass);
        // The **real** numbers of the measurement workload: plain text flows, background and
        // rules are structurally zero. If all four counters were asked every measurement
        // run would go red. `glyphs=1836` was the same output in all three measurements
        // (2026-09-12); `frames` depends on the environment and that is exactly why
        // there is **no gate** under `Load`: on the same machine the same command gave 9 (2 s)
        // and 21 (5 s) in one regime, 49–234 (2 s) and 597 (5 s) in the other.
        assert_eq!(load(21, 0, 1836, 0), Verdict::Pass);
        assert_eq!(load(594, 0, 1836, 0), Verdict::Pass);

        // Zero comes **before** excess: if both are broken the reader should
        // look for the missing link first. A change that reverses the order of the arms
        // goes red here.
        assert_eq!(
            smoke(200, 0, 6, 15),
            Verdict::MissingCounter {
                required: "all five must be >0"
            }
        );

        // The lower bound holds under both workloads and each counter is a separate gate. The verdict
        // must be `MissingCounter`, not `ExcessFrames`: a failed run must send
        // the reader to the right fault.
        for (got, required) in [
            (smoke(0, 8, 6, 15), "all five must be >0"),
            (smoke(1, 0, 6, 15), "all five must be >0"),
            (smoke(1, 8, 0, 15), "all five must be >0"),
            (smoke(1, 8, 6, 0), "all five must be >0"),
            (load(0, 0, 1836, 0), "frames and glyphs must be >0"),
            (load(3, 0, 0, 0), "frames and glyphs must be >0"),
        ] {
            assert_eq!(got, Verdict::MissingCounter { required });
        }
    }

    #[test]
    fn an_unsettled_animation_fails_the_gate() {
        // The gate's half that **asks for no measurement** and the leak class `IDLE_FRAME_LIMIT`
        // cannot see: all counters in place, the frame limit
        // not exceeded — a slow animation passes both — but still in flight at
        // the deadline. The pure form of the acceptance scenario "temporary mutation:
        // `settled` always `false`".
        let good = Counters {
            frames: 1,
            content: 1,
            cells: 8,
            glyphs: 6,
            rules: 15,
            motion: 3,
            slide: 2,
        };
        let clean = Some(Teardown::Clean);
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                clean,
                MotionState::Unsettled,
                HEALTHY_QUIET,
                HEALTHY_BACK
            ),
            Verdict::MotionUnsettled
        );
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                clean,
                MotionState::Settled,
                HEALTHY_QUIET,
                HEALTHY_BACK
            ),
            Verdict::Pass
        );

        // **The measurement workload is exempt**: `Load` streams output until the deadline, so
        // with the last line the cursor changes target and the deadline lands in
        // mid-flight. If bound, every measurement run would go red
        // while the code was right.
        assert_eq!(
            verdict(
                Counters {
                    cells: 0,
                    rules: 0,
                    motion: 0,
                    slide: 0,
                    ..good
                },
                Workload::Load,
                clean,
                MotionState::Unsettled,
                HEALTHY_QUIET,
                None,
            ),
            Verdict::Pass
        );

        // If no motion frame was drawn the fault is **a missing counter, not failure
        // to settle**: the smoke recipe has a cursor motion, so zero means
        // "the animation path never ran" and should send the reader there.
        assert_eq!(
            verdict(
                Counters { motion: 0, ..good },
                Workload::Smoke,
                clean,
                MotionState::Settled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            ),
            Verdict::MissingCounter {
                required: "all five must be >0"
            }
        );

        // The frame limit comes **before** settling: if both are broken
        // the reader should see the flowing frames first.
        assert_eq!(
            verdict(
                Counters {
                    content: IDLE_FRAME_LIMIT + 1,
                    ..good
                },
                Workload::Smoke,
                clean,
                MotionState::Unsettled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            ),
            Verdict::ExcessFrames {
                limit: IDLE_FRAME_LIMIT
            }
        );
    }

    #[test]
    fn a_short_tail_fails_the_gate() {
        // The gate's third tier and its only measured threshold: counters in place, content
        // frames **below** the limit, animation settled — but the gap between the last frame and
        // the deadline is short, i.e. frames were still flowing at the end of the run.
        // Its measured scenario is a half-second leak: with `content=8` it does
        // not exceed the limit and without this arm it was **green**.
        let good = Counters {
            frames: 30,
            content: 3,
            cells: 8,
            glyphs: 6,
            rules: 15,
            motion: 27,
            slide: 2,
        };
        let clean = Some(Teardown::Clean);
        let settled = MotionState::Settled;
        let smoke = |quiet| verdict(good, Workload::Smoke, clean, settled, quiet, HEALTHY_BACK);
        let short = Verdict::QuietTooShort { floor: QUIET_FLOOR };

        // The tail of the measured slow leak (highest `129,25 ms`) and the lowest
        // of the measured healthy tail (`1742,29 ms`): the gate passes between
        // the two and both distributions stay on their own side.
        assert_eq!(smoke(Some(Duration::from_millis(130))), short);
        assert_eq!(smoke(HEALTHY_QUIET), Verdict::Pass);
        // The floor itself passes, one millisecond below fails.
        assert_eq!(smoke(Some(QUIET_FLOOR)), Verdict::Pass);
        assert_eq!(smoke(Some(QUIET_FLOOR - Duration::from_millis(1))), short);
        // `quiet=none` is not an invented zero but the same answer for the gate:
        // the quiet of a run in which no frame was ever drawn cannot be measured either.
        assert_eq!(smoke(None), short);

        // **The measurement workload is exempt** and the reason is the same as `MotionUnsettled`'s:
        // `Load` streams output until the deadline, so quiet there
        // must be near zero. If bound, every measurement run would go red.
        assert_eq!(
            verdict(
                Counters {
                    cells: 0,
                    rules: 0,
                    motion: 0,
                    slide: 0,
                    ..good
                },
                Workload::Load,
                clean,
                settled,
                Some(Duration::ZERO),
                None,
            ),
            Verdict::Pass
        );

        // Order: if all three are broken the line writes the most basic fault. Quiet is
        // last, because the others recognize the leak **by name**.
        assert_eq!(
            verdict(
                Counters {
                    content: IDLE_FRAME_LIMIT + 1,
                    ..good
                },
                Workload::Smoke,
                clean,
                settled,
                Some(Duration::ZERO),
                HEALTHY_BACK,
            ),
            Verdict::ExcessFrames {
                limit: IDLE_FRAME_LIMIT
            }
        );
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                clean,
                MotionState::Unsettled,
                Some(Duration::ZERO),
                HEALTHY_BACK,
            ),
            Verdict::MotionUnsettled
        );
        // Panic comes **even after the tail**: the others say what the run
        // measures broke, panic is the path after the run ended and
        // the `teardown=` token already carries it. Without a test for the combination
        // the "last" claim would be only a comment sentence.
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                Some(Teardown::ReaderPanicked),
                settled,
                Some(Duration::ZERO),
                HEALTHY_BACK,
            ),
            short
        );
    }

    #[test]
    fn a_background_tab_must_stay_dark() {
        // The smoke run's second tab: the first one draws, hides behind the
        // measured one and must draw **nothing** while its recipe's second
        // print arrives. Two arms, and the second is worthless without the
        // first — a zero drawn while nothing asked is no proof.
        let good = Counters {
            frames: 28,
            content: 2,
            cells: 8,
            glyphs: 6,
            rules: 15,
            motion: 26,
            slide: 0,
        };
        let clean = Some(Teardown::Clean);
        let settled = MotionState::Settled;
        let smoke = |background| {
            verdict(
                good,
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                background,
            )
        };
        let back = |frames, wakes| Some(Background { frames, wakes });
        assert_eq!(smoke(back(0, 1)), Verdict::Pass);
        assert_eq!(smoke(back(0, 3)), Verdict::Pass);
        // One frame while hidden is the fault: the gate has no tolerance,
        // the counters are decided frames and a hidden tab decides none.
        assert_eq!(smoke(back(1, 1)), Verdict::BackgroundDrew);
        // No notice while hidden: the zero proves nothing, and nor does a
        // missing background tab.
        assert_eq!(smoke(back(0, 0)), Verdict::BackgroundUnwoken);
        assert_eq!(smoke(None), Verdict::BackgroundUnwoken);
        // A tab that drew with no notice still reads as unwoken: the witness
        // is asked first, like a missing counter before an excess.
        assert_eq!(smoke(back(4, 0)), Verdict::BackgroundUnwoken);

        // **The measurement load is exempt**: it has one tab.
        assert_eq!(
            verdict(
                Counters {
                    cells: 0,
                    rules: 0,
                    motion: 0,
                    slide: 0,
                    ..good
                },
                Workload::Load,
                clean,
                settled,
                Some(Duration::ZERO),
                None,
            ),
            Verdict::Pass
        );

        // Order: the measured tab's missing counter before the background's
        // missing witness; that witness before the measured tab's excess;
        // the excess before the background's frames; those before the
        // measured tab's settling, tail and panic.
        assert_eq!(
            verdict(
                Counters { cells: 0, ..good },
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                None,
            ),
            Verdict::MissingCounter {
                required: "all five must be >0"
            }
        );
        let excess = Counters {
            content: IDLE_FRAME_LIMIT + 1,
            ..good
        };
        assert_eq!(
            verdict(
                excess,
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                back(0, 0)
            ),
            Verdict::BackgroundUnwoken
        );
        assert_eq!(
            verdict(
                excess,
                Workload::Smoke,
                clean,
                settled,
                HEALTHY_QUIET,
                back(2, 1)
            ),
            Verdict::ExcessFrames {
                limit: IDLE_FRAME_LIMIT
            }
        );
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                Some(Teardown::Panicked),
                MotionState::Unsettled,
                Some(Duration::ZERO),
                back(2, 1),
            ),
            Verdict::BackgroundDrew
        );
    }

    #[test]
    fn the_report_takes_a_panic_from_any_pane() {
        // The smoke run closes two tabs and `teardown=` is the measured
        // pane's — but a panic in the other pane's teardown must not pass the
        // gate (`ShutdownPanicked` reads this one value).
        let clean = Some(Teardown::Clean);
        let abandoned = Some(Teardown::Abandoned);
        let panicked = Some(Teardown::ReaderPanicked);
        // The background tab (pane 1) first, the measured one (pane 3)
        // second, in closing order: the measured's, found by id.
        assert_eq!(
            reported_teardown(&[(1, clean), (3, abandoned)], Some(3)),
            abandoned
        );
        assert_eq!(reported_teardown(&[(1, clean), (3, None)], Some(3)), None);
        // No measured pane (an interactive quit): the first pane's.
        assert_eq!(
            reported_teardown(&[(1, abandoned), (3, clean)], None),
            abandoned
        );
        // A panic anywhere wins over the measured pane's quiet result.
        assert_eq!(
            reported_teardown(&[(1, panicked), (3, clean)], Some(3)),
            panicked
        );
        assert_eq!(
            reported_teardown(&[(1, clean), (3, panicked)], Some(1)),
            panicked
        );
        // No pane, or a measured id that closed nowhere: nothing to report.
        assert_eq!(reported_teardown(&[], None), None);
        assert_eq!(reported_teardown(&[(1, clean)], Some(9)), None);
        // The two panic sites and nothing else.
        assert_eq!(panic_site(panicked), Some("reader thread"));
        assert_eq!(
            panic_site(Some(Teardown::Panicked)),
            Some("teardown thread")
        );
        for quiet in [
            None,
            clean,
            abandoned,
            Some(Teardown::Unbounded),
            Some(Teardown::AlreadyDone),
            Some(Teardown::HungUp),
        ] {
            assert_eq!(panic_site(quiet), None, "{quiet:?}");
        }
    }

    #[test]
    fn motion_and_panic_report_the_more_fundamental_fault() {
        // The order of the arms is a **diagnostic** preference: when two faults coincide the run is red
        // either way, but which does the line write? The code review
        // finding was that this combination was never tested.
        //
        // Failure to settle says what the run **measures** broke, panic is
        // the path after the run ended; sending the reader to the first is right and
        // the `teardown=` token already carries the second. Reversing it
        // would also break `ExcessFrames`'s current order.
        let good = Counters {
            frames: 1,
            content: 1,
            cells: 8,
            glyphs: 6,
            rules: 15,
            motion: 3,
            slide: 2,
        };
        assert_eq!(
            verdict(
                good,
                Workload::Smoke,
                Some(Teardown::Panicked),
                MotionState::Unsettled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            ),
            Verdict::MotionUnsettled
        );
        // Panic alone is still seen: the order does **not swallow** it.
        assert!(matches!(
            verdict(
                good,
                Workload::Smoke,
                Some(Teardown::Panicked),
                MotionState::Settled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            ),
            Verdict::ShutdownPanicked { .. }
        ));
    }

    #[test]
    fn shutdown_panic_cannot_pass_the_gate() {
        // Code review finding: the `teardown=` token became visible but the gate did not
        // read it, so a run that panicked on the shutdown path still
        // printed `pipeline=ok` and exited 0 — the exact opposite of the
        // token's reason for being added.
        let good = Counters {
            frames: 1,
            content: 1,
            cells: 8,
            glyphs: 6,
            rules: 15,
            motion: 3,
            slide: 2,
        };
        let settled = MotionState::Settled;
        for teardown in [Teardown::ReaderPanicked, Teardown::Panicked] {
            assert!(
                matches!(
                    verdict(
                        good,
                        Workload::Smoke,
                        Some(teardown),
                        settled,
                        HEALTHY_QUIET,
                        HEALTHY_BACK
                    ),
                    Verdict::ShutdownPanicked { .. }
                ),
                "{teardown:?} cannot pass green"
            );
            assert!(
                matches!(
                    verdict(
                        good,
                        Workload::Load,
                        Some(teardown),
                        settled,
                        HEALTHY_QUIET,
                        None
                    ),
                    Verdict::ShutdownPanicked { .. }
                ),
                "{teardown:?} cannot pass green under the measurement workload either"
            );
        }

        // Recorded debts are **not wired** to the gate: `Abandoned` happens in one of the
        // measurement workload's four runs (measured) and turning `make smoke` red
        // over a known debt would make the gate useless.
        for teardown in [
            Some(Teardown::Clean),
            Some(Teardown::Abandoned),
            Some(Teardown::Unbounded),
            Some(Teardown::AlreadyDone),
            None,
        ] {
            assert_eq!(
                verdict(
                    good,
                    Workload::Smoke,
                    teardown,
                    settled,
                    HEALTHY_QUIET,
                    HEALTHY_BACK
                ),
                Verdict::Pass
            );
        }

        // A missing counter comes **before** panic: sending the reader to the more basic
        // fault first is right.
        assert_eq!(
            verdict(
                Counters { frames: 0, ..good },
                Workload::Smoke,
                Some(Teardown::Panicked),
                settled,
                HEALTHY_QUIET,
                HEALTHY_BACK,
            ),
            Verdict::MissingCounter {
                required: "all five must be >0"
            }
        );
    }

    #[test]
    fn timed_run_does_not_see_the_user() {
        // A timed run does not call the loader: even if the home directory resolves the decision
        // is `Hermetic`. `make smoke` tokens lean on this line — `cells=`
        // and `glyphs=` are not tied to the machine's font, nor `motion=` to the machine's
        // `[motion] cursor_motion`. In a hermetic run the style
        // comes from `Settings::default()` (`start_session`), i.e. from the
        // single owner of the defaults.
        let home = Some(PathBuf::from("/Users/someone"));
        for workload in [Workload::Smoke, Workload::Load] {
            let run = Run {
                seconds: 3,
                workload,
                stats_since: None,
            };
            assert_eq!(
                decide_inputs(Some(run), home.clone(), Some("dev")),
                Inputs::Hermetic
            );
        }
        assert_eq!(
            decide_inputs(None, home.clone(), None),
            Inputs::User {
                config_root: Some(PathBuf::from("/Users/someone/.config/bateri"))
            }
        );
        // A development copy (`make dev`) reads settings of its own, not the installed bateri's.
        assert_eq!(
            decide_inputs(None, home, Some("dev")),
            Inputs::User {
                config_root: Some(PathBuf::from("/Users/someone/.config/bateri-dev"))
            }
        );
        assert_eq!(
            decide_inputs(None, None, None),
            Inputs::User { config_root: None }
        );
    }

    #[test]
    fn smooth_scroll_is_off_when_any_input_turns_motion_off() {
        // If any of the three inputs turns motion off, the line step applies.
        let on = Settings::default();
        assert!(resolve_smooth_scroll(&on, false), "default is not smooth");
        assert!(
            !resolve_smooth_scroll(&on, true),
            "glided under Reduce Motion"
        );
        let off = Settings {
            smooth_scroll: SmoothScroll::Off,
            ..Settings::default()
        };
        assert!(!resolve_smooth_scroll(&off, false));
        let snap = Settings {
            cursor_motion: CursorMotion::Snap,
            ..Settings::default()
        };
        assert!(!resolve_smooth_scroll(&snap, false), "glided under snap");
        // The other two styles leave the glide on.
        for style in [CursorMotion::Ease, CursorMotion::Spring] {
            let settings = Settings {
                cursor_motion: style,
                ..Settings::default()
            };
            assert!(resolve_smooth_scroll(&settings, false), "{style:?}");
        }
        // Timed run: settings are not read, Reduce Motion resolves to `false`, i.e.
        // smooth — without depending on the system setting.
        let reduce = resolve_reduce_motion(&Inputs::Hermetic, ReduceMotion::System, || {
            panic!("timed run read the system setting")
        });
        assert!(resolve_smooth_scroll(&Settings::default(), reduce));
    }

    #[test]
    fn the_scroll_bar_form_follows_the_setting_and_the_system() {
        // A timed run never asks the system and never reserves the track:
        // `make smoke`'s grid and tokens must not depend on the measuring
        // machine's "Show scroll bars" (or a mouse plugged into it).
        for setting in [
            Scrollbar::System,
            Scrollbar::Auto,
            Scrollbar::Always,
            Scrollbar::Never,
        ] {
            assert_eq!(
                resolve_scrollbar(&Inputs::Hermetic, setting, || panic!(
                    "timed run read the system's scroller style"
                )),
                ScrollbarMode::Auto,
                "{setting:?}"
            );
        }
        let user = Inputs::User { config_root: None };
        // `"system"`: overlay scrollers hide themselves, legacy ones stay.
        assert_eq!(
            resolve_scrollbar(&user, Scrollbar::System, || true),
            ScrollbarMode::Auto
        );
        assert_eq!(
            resolve_scrollbar(&user, Scrollbar::System, || false),
            ScrollbarMode::Always
        );
        // The other values decide for themselves: the system is never asked.
        for (setting, mode) in [
            (Scrollbar::Auto, ScrollbarMode::Auto),
            (Scrollbar::Always, ScrollbarMode::Always),
            (Scrollbar::Never, ScrollbarMode::Never),
        ] {
            assert_eq!(
                resolve_scrollbar(&user, setting, || panic!("{setting:?} read the system")),
                mode
            );
        }
    }

    #[test]
    fn hermetic_run_does_not_read_reduce_motion() {
        // `Inputs`'s fifth condition: a timed run does **not** read the
        // system's Reduce Motion setting. If it did, `make smoke`'s
        // `motion=` token would depend on the measuring machine's accessibility preference —
        // a gate green on one machine and red on another.
        // The closure's panic tests this more sharply than a "did not read" claim:
        // pinning the return to `false` would also pass code that reads and ignores it.
        for setting in [ReduceMotion::System, ReduceMotion::On, ReduceMotion::Off] {
            assert!(
                !resolve_reduce_motion(&Inputs::Hermetic, setting, || panic!(
                    "timed run read the system setting"
                )),
                "{setting:?} throttled motion in a hermetic run"
            );
        }

        let user = Inputs::User { config_root: None };
        // `"on"` and `"off"` decide for themselves: the system is never consulted.
        assert!(resolve_reduce_motion(&user, ReduceMotion::On, || panic!(
            "\"on\" read the system setting"
        )));
        assert!(!resolve_reduce_motion(&user, ReduceMotion::Off, || panic!(
            "\"off\" read the system setting"
        )));
        // `"system"` only does what the system says.
        assert!(resolve_reduce_motion(&user, ReduceMotion::System, || true));
        assert!(!resolve_reduce_motion(&user, ReduceMotion::System, || {
            false
        }));
    }

    /// `BATERI_BIN` rides only with an installed wrapper, and only as UTF-8.
    #[test]
    fn the_binary_path_rides_only_with_the_wrapper() {
        let wrapper = vec![("ZDOTDIR".to_owned(), "/w".to_owned())];
        let bin = Some(PathBuf::from(
            "/Applications/bateri.app/Contents/MacOS/bateri",
        ));
        assert_eq!(
            with_helper(wrapper.clone(), bin.clone(), None).last(),
            Some(&(
                "BATERI_BIN".to_owned(),
                "/Applications/bateri.app/Contents/MacOS/bateri".to_owned()
            ))
        );
        // The masters' instance rides with the binary, never alone.
        assert_eq!(
            with_helper(wrapper.clone(), bin.clone(), Some("0a1b2c3d")).last(),
            Some(&("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()))
        );
        assert!(with_helper(Vec::new(), bin, Some("0a1b2c3d")).is_empty());
        assert_eq!(
            with_helper(wrapper.clone(), None, Some("0a1b2c3d")),
            wrapper
        );
        use std::os::unix::ffi::OsStringExt as _;
        let odd = std::ffi::OsString::from_vec(b"/x/\xff".to_vec());
        assert_eq!(
            with_helper(wrapper.clone(), Some(PathBuf::from(odd)), None),
            wrapper
        );
    }

    /// The fixed input of the arm where integration is installed: zsh + a directory with a body.
    fn zsh_and_dir() -> (
        impl FnOnce() -> Option<PathBuf>,
        impl FnOnce(child::ShellKind) -> Option<PathBuf>,
    ) {
        (
            || Some(PathBuf::from("/bin/zsh")),
            |kind| (kind == child::ShellKind::Zsh).then(|| PathBuf::from("/opt/bateri/shell/zsh")),
        )
    }

    #[test]
    fn blocks_keeps_the_wrapper_and_drops_the_dock() {
        // **The acceptance criterion.** At the `"blocks"` tier the wrapper
        // is installed — `ZDOTDIR` goes, so blocks and marks work —
        // but the window is born **without a dock**: the input line and the prompt both
        // stay in the grid.
        let user = Inputs::User { config_root: None };
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(&user, ShellIntegration::Blocks, shell, dir, None, None);
        assert!(
            env.iter().any(|(key, _)| key == "ZDOTDIR"),
            "blocks did not install the wrapper: blocks would die too"
        );
        assert_eq!(
            dock_rows_at_birth(&env, ShellIntegration::Blocks),
            0,
            "dock gutter was reserved at the blocks tier: there would be two prompts on screen"
        );

        // `"auto"` sets up the same environment and **reserves** the gutter: what
        // separates the two tiers is not the environment but this decision.
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(&user, ShellIntegration::Auto, shell, dir, None, None);
        assert_eq!(dock_rows_at_birth(&env, ShellIntegration::Auto), DOCK_ROWS);

        // If the wrapper was never installed there is no gutter whatever the tier:
        // there is no mirror to fill it.
        for setting in [
            ShellIntegration::Auto,
            ShellIntegration::Blocks,
            ShellIntegration::Off,
        ] {
            assert_eq!(dock_rows_at_birth(&[], setting), 0, "{setting:?}");
        }
    }

    #[test]
    fn hermetic_run_does_not_set_up_shell_integration() {
        // `Inputs`'s sixth condition: a timed run **never** installs
        // integration. If it did, `make smoke`'s result would depend on the measuring
        // machine's shell configuration — were the user's `.zshrc` to write a single byte to
        // the window `cells=8` would fail. The closure's panic is sharper than a
        // "did not install" claim: pinning an empty return would also pass code that resolves
        // the shell and throws the result away.
        for setting in [ShellIntegration::Auto, ShellIntegration::Off] {
            let env = zsh_or_fish_env(
                &Inputs::Hermetic,
                setting,
                || panic!("timed run resolved the shell"),
                |_| panic!("timed run looked for the script"),
                Some("/home/someone/zsh".into()),
                None,
            );
            assert!(
                env.is_empty(),
                "{setting:?} added environment in a hermetic run"
            );
        }
    }

    #[test]
    fn hermetic_run_does_not_restore_or_save() {
        // A timed run never reads nor writes the saved session — `make smoke`
        // must neither depend on the user's last quit nor overwrite it. The closures' panic is
        // the gate, as in `hermetic_run_does_not_set_up_shell_integration`.
        let dir = restore_dir(
            &Inputs::Hermetic,
            || panic!("timed run asked the bundle id"),
            || panic!("timed run resolved the home directory"),
        );
        assert_eq!(dir, None);
    }

    #[test]
    fn an_unbundled_process_does_not_restore_or_save() {
        let user = Inputs::User { config_root: None };
        assert_eq!(
            restore_dir(&user, || None, || panic!("no bundle, no home lookup")),
            None,
            "`cargo run` has no bundle id"
        );
        assert_eq!(
            restore_dir(&user, || Some("dev.bateri.bateri".into()), || None),
            None
        );
        assert_eq!(
            restore_dir(
                &user,
                || Some("dev.bateri.agent-check".into()),
                || Some(PathBuf::from("/Users/someone"))
            ),
            Some(PathBuf::from(
                "/Users/someone/Library/Application Support/bateri/session/dev.bateri.agent-check"
            )),
            "named by the bundle: a development copy never shares the installed app's session"
        );
    }

    #[test]
    fn a_restored_pane_keeps_its_identity_and_readies_its_remote_line() {
        let id = PaneUuid::parse("0A1B2C3D-4E5F-4061-8293-A4B5C6D7E8F9").expect("canonical");
        let pane = SavedPane {
            uuid: id.clone(),
            dir: Some(PathBuf::from("/tmp/proje dizini")),
            zoom_steps: 2,
            remote_line: Some("ssh prod".into()),
            kept: None,
            history: true,
            runs: PaneRuns::UserShell,
        };
        let nothing_kept = |_: &SavedKept| -> bool { panic!("no terminal is asked about") };
        let launch = restored_launch(&pane, Some(b"ls\r\n".to_vec()), nothing_kept);
        assert_eq!(launch.uuid, Some(id));
        assert_eq!(launch.working_directory, pane.dir);
        assert_eq!(launch.replay.as_deref(), Some(&b"ls\r\n"[..]));
        assert_eq!(
            launch.initial_input,
            Some(InitialInput::ready("ssh prod")),
            "the remote line waits for the user's ⏎"
        );
        assert_eq!(launch.held, None);
        let local = SavedPane {
            remote_line: None,
            ..pane
        };
        assert_eq!(
            restored_launch(&local, None, nothing_kept).initial_input,
            None
        );
    }

    fn kept_pane() -> SavedPane {
        SavedPane {
            uuid: PaneUuid::parse("0A1B2C3D-4E5F-4061-8293-A4B5C6D7E8F9").expect("canonical"),
            dir: Some(PathBuf::from("/tmp")),
            zoom_steps: 0,
            remote_line: Some("ssh -p 2222 prod".into()),
            kept: Some(SavedKept {
                account: "ada@prod:2222".into(),
                terminal: bt_shell_common::kablo::SessionId::new("b-0123").expect("an id"),
                args: vec!["-p".to_owned(), "2222".to_owned(), "prod".to_owned()],
                close_at_end: false,
                opener: None,
            }),
            history: true,
            runs: PaneRuns::UserShell,
        }
    }

    /// [`kept_pane`] as a program on the server asked for it: it closes with its terminal and
    /// says who asked.
    fn asked_pane() -> SavedPane {
        let mut pane = kept_pane();
        if let Some(kept) = &mut pane.kept {
            kept.close_at_end = true;
            kept.opener = Some("Claude (t4)".to_owned());
        }
        pane
    }

    /// A pane a program on a server asked for is that program's again after a restart: its pipe
    /// closes with the terminal and its card says who asked. A pane asked to stay open comes back
    /// with the shell to follow.
    #[test]
    fn a_restored_pane_a_program_asked_for_is_the_program_s_again() {
        let pane = asked_pane();
        let launch = restored_launch(&pane, None, |_| true);
        let held = launch.held.as_ref().expect("the pipe again");
        assert!(held.close_at_end);
        assert_eq!(held.opener.as_deref(), Some("Claude (t4)"));
        assert!(!gone_with_its_terminal(&pane, &launch, false));
        let mut stays = asked_pane();
        if let Some(kept) = &mut stays.kept {
            kept.close_at_end = false;
        }
        let held = restored_launch(&stays, None, |_| true)
            .held
            .expect("the pipe again");
        assert!(!held.close_at_end);
        assert_eq!(held.opener.as_deref(), Some("Claude (t4)"));
    }

    /// A pane that closes with its terminal does not come back without it — it would have closed
    /// had bateri been running when the terminal ended. The user's pane, and one asked to stay
    /// open, comes back as a shell with the note.
    #[test]
    fn a_pane_that_closes_with_its_terminal_does_not_come_back_without_it() {
        let pane = asked_pane();
        let launch = restored_launch(&pane, None, |_| false);
        assert!(gone_with_its_terminal(&pane, &launch, false));
        let users = kept_pane();
        let launch = restored_launch(&users, None, |_| false);
        assert!(!gone_with_its_terminal(&users, &launch, false));
    }

    /// A program a command started on this Mac goes with its terminal, and shows it again while
    /// it is there; asked to stay open, or a shell, it comes back.
    #[test]
    fn a_program_of_this_mac_comes_back_only_with_its_terminal() {
        let of = |runs: PaneRuns| {
            let mut pane = kept_pane();
            pane.kept = None;
            pane.runs = runs;
            let launch = restored_launch(&pane, None, |_| false);
            (
                gone_with_its_terminal(&pane, &launch, false),
                gone_with_its_terminal(&pane, &launch, true),
            )
        };
        assert_eq!(of(PaneRuns::Program { keep_open: false }), (true, false));
        assert_eq!(of(PaneRuns::Program { keep_open: true }), (false, false));
        assert_eq!(of(PaneRuns::Shell("/bin/zsh".into())), (false, false));
        assert_eq!(of(PaneRuns::UserShell), (false, false));
    }

    /// A pane that showed a terminal a server keeps comes back as the pipe to it, asked for by
    /// name: nothing is typed, the saved history is replayed as it is, and the arguments only
    /// say which server it is.
    #[test]
    fn a_restored_pane_that_showed_a_terminal_on_a_server_shows_it_again() {
        let pane = kept_pane();
        let launch = restored_launch(&pane, Some(b"ls\r\n".to_vec()), |kept| {
            kept.account == "ada@prod:2222" && kept.terminal.as_str() == "b-0123"
        });
        assert_eq!(
            launch.held,
            Some(Held {
                args: vec!["-p".to_owned(), "2222".to_owned(), "prod".to_owned()],
                close_at_end: false,
                resume: Some(Resume {
                    account: "ada@prod:2222".to_owned(),
                    terminal: "b-0123".to_owned(),
                }),
                opener: None,
            })
        );
        assert_eq!(launch.initial_input, None, "nothing is written to a shell");
        assert_eq!(launch.replay.as_deref(), Some(&b"ls\r\n"[..]));
        assert_eq!(launch.uuid, Some(pane.uuid));
    }

    /// The terminal was ended with the bateri that showed it, or the record of it is gone: the
    /// pane is a shell again, the line that reaches the server waits for the user's ⏎, and a note
    /// under the history says what became of the terminal — a pane is never silently a new
    /// shell.
    #[test]
    fn a_restored_pane_whose_terminal_is_no_longer_kept_is_a_shell_with_a_note() {
        let pane = kept_pane();
        let launch = restored_launch(&pane, Some(b"ls\r\n".to_vec()), |_| false);
        assert_eq!(launch.held, None);
        assert_eq!(
            launch.initial_input,
            Some(InitialInput::ready("ssh -p 2222 prod"))
        );
        assert_eq!(
            launch.replay,
            Some([&b"ls\r\n"[..], &Note::Server.line()].concat())
        );
        // The setting that keeps no scrollback keeps the note.
        let bare = restored_launch(&pane, None, |_| false);
        assert_eq!(bare.replay, Some(Note::Server.line()));
    }

    fn frame(x: f64, y: f64, width: f64, height: f64) -> Frame {
        Frame {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_frame_on_a_screen_stays_where_it_was() {
        let screens = [frame(0.0, 0.0, 1440.0, 875.0)];
        let saved = frame(100.0, 120.0, 900.0, 600.0);
        assert_eq!(clamp_frame(saved, &screens), saved);
    }

    #[test]
    fn a_frame_of_an_unplugged_screen_comes_to_the_main_one() {
        // The second display is gone; the frame lies wholly outside the remaining one.
        let screens = [frame(0.0, 0.0, 1440.0, 875.0)];
        let clamped = clamp_frame(frame(2000.0, 300.0, 900.0, 600.0), &screens);
        assert_eq!(clamped, frame(540.0, 275.0, 900.0, 600.0));
    }

    #[test]
    fn a_frame_larger_than_the_screen_shrinks_to_it() {
        let screens = [frame(0.0, 25.0, 1280.0, 775.0)];
        let clamped = clamp_frame(frame(-50.0, 0.0, 2560.0, 1400.0), &screens);
        assert_eq!(clamped, frame(0.0, 25.0, 1280.0, 775.0));
    }

    #[test]
    fn a_frame_goes_to_the_screen_it_overlaps_most() {
        let screens = [
            frame(0.0, 0.0, 1440.0, 875.0),
            frame(1440.0, 0.0, 1920.0, 1055.0),
        ];
        // Mostly on the second screen, sticking out past its right edge.
        let clamped = clamp_frame(frame(3000.0, 100.0, 900.0, 600.0), &screens);
        assert_eq!(clamped, frame(2460.0, 100.0, 900.0, 600.0));
        assert_eq!(
            clamp_frame(frame(5.0, 5.0, 10.0, 10.0), &[]),
            frame(5.0, 5.0, 10.0, 10.0)
        );
    }

    #[test]
    fn only_a_new_tab_follows_a_remote_tab() {
        // The three arms: on a remote tab ⌘T (and `+`) carries the same
        // command; ⌥⌘T and ⌘N are local even from a remote tab; on a local tab ⌘T is local.
        let remote = || Some("ssh -p 2222 prod".to_owned());
        assert_eq!(
            initial_line(Opening::Tab, remote()).as_deref(),
            Some("ssh -p 2222 prod")
        );
        assert_eq!(
            initial_line(Opening::Split, remote()).as_deref(),
            Some("ssh -p 2222 prod"),
            "a split goes to the same host like ⌘T"
        );
        assert_eq!(initial_line(Opening::LocalTab, remote()), None);
        assert_eq!(initial_line(Opening::Window, remote()), None);
        assert_eq!(
            initial_line(Opening::Restore, remote()),
            None,
            "a restored pane's line comes from the save, ready and not run"
        );
        for opening in [
            Opening::Tab,
            Opening::LocalTab,
            Opening::Window,
            Opening::Split,
            Opening::Restore,
        ] {
            assert_eq!(initial_line(opening, None), None, "{opening:?}");
        }
    }

    #[test]
    fn the_paths_that_close_a_pane_for_the_user_end_the_terminal_a_server_keeps() {
        // The three ways the user's closing reaches a pane (a pane of a split, a tab, a
        // window) say so before the pane's program is signalled; the pane's own closing
        // does not, because a quit runs it too and a quit's terminals are `keep_running`'s.
        let tab = include_str!("tab.rs");
        let close_pane = &tab[tab.find("pub(crate) fn close_pane(").expect("close_pane")..];
        let close_pane = &close_pane[..close_pane.find("\n    }\n").expect("its end")];
        let ended = close_pane
            .find("end_kept_terminal()")
            .expect("close_pane ends it");
        assert!(ended < close_pane.find("begin_close()").expect("and closes"));

        let window = include_str!("window.rs");
        let close_tab = &window[window
            .find("pub(crate) fn close_tab_now(")
            .expect("close_tab_now")..];
        let close_tab = &close_tab[..close_tab.find("\n    }\n").expect("its end")];
        let ended = close_tab
            .find("end_kept_terminal()")
            .expect("close_tab_now ends it");
        assert!(ended < close_tab.find("begin_close()").expect("and closes"));
        let will_close = &window[window
            .find("fn window_will_close(")
            .expect("windowWillClose")..];
        let will_close = &will_close[..will_close.find("\n        }\n").expect("its end")];
        let ended = will_close
            .find("end_kept_terminal()")
            .expect("the window ends it");
        assert!(ended < will_close.find("begin_close()").expect("and closes"));
        // AppKit closes every window after `applicationWillTerminate:` with the same
        // notification (`tests/terminate.rs` holds it to that): the window ends the
        // terminals only when the close is not the quit's, and the quit says it is going
        // before anything else it does — before the terminals are told anything, and while
        // every window is open with its panes still showing them.
        let asked = will_close
            .find("app.is_terminating()")
            .expect("the window asks whether the quit closes it");
        let gate = will_close
            .find("if !terminating {")
            .expect("and ends nothing when it does");
        assert!(
            asked < gate && gate < ended,
            "the gate stands before the ending"
        );
        let app = include_str!("app.rs");
        let shutdown = &app[app
            .find("    fn shutdown(&self) -> Option<Teardown> {")
            .expect("shutdown")..];
        let shutdown = &shutdown[..shutdown.find("\n    }\n").expect("its end")];
        let going = shutdown
            .find("self.ivars().terminating.set(true);")
            .expect("the quit marks the application as going");
        let first_step = shutdown.find("\n        if ").expect("its first step");
        assert!(going < first_step, "first thing, before any other step");

        // A pane or a tab that moves is not closed: the terminal it shows goes with it.
        for (source, mover) in [
            (window, "pub(crate) fn release_tab("),
            (window, "pub(crate) fn adopt_tab("),
            (window, "pub(crate) fn release_pane("),
            (window, "pub(crate) fn adopt_pane("),
            (window, "pub(crate) fn fold_tab("),
            (tab, "pub(crate) fn release_pane("),
            (tab, "pub(crate) fn drain("),
        ] {
            let body = &source[source.find(mover).expect(mover)..];
            let body = &body[..body.find("\n    }\n").expect("its end")];
            assert!(!body.contains("end_kept_terminal"), "{mover}");
        }

        let pane = include_str!("pane.rs");
        let begin_close = &pane[pane
            .find("pub(crate) fn begin_close(")
            .expect("begin_close")..];
        let begin_close = &begin_close[..begin_close.find("\n    }\n").expect("its end")];
        assert!(
            !begin_close.contains("end_kept_terminal"),
            "a quit closes panes through this, and does not end what servers keep"
        );
    }

    #[test]
    fn a_panes_news_is_where_the_palettes_folders_and_servers_are_learned() {
        // The title news is the one edge that also says a directory moved or a session began;
        // without this call ⌘O would list only what is open when it opens.
        let source = include_str!("tab.rs");
        let from = source
            .find("fn title_changed(&self, pane: u64)")
            .expect("the host's title news");
        let body = &source[from..];
        let body = &body[..body.find("\n    fn shell_exited").expect("the next method")];
        assert!(body.contains("note_places_of("));
    }

    #[test]
    fn a_pane_the_palette_started_is_local_and_its_line_waits() {
        let remote = || Some("ssh -p 2222 prod".to_owned());
        // Without a start ⌘T's rule: the remote line runs, and it is what the ssh start folder
        // is asked about.
        let (input, inherited) = first_input(Opening::Tab, remote(), None);
        assert_eq!(input, Some(InitialInput::run("ssh -p 2222 prod")));
        assert_eq!(inherited.as_deref(), Some("ssh -p 2222 prod"));
        // A start from a remote tab: local, nothing inherited — not the remote line, and not a
        // start folder of the source's server for the line the palette wrote.
        let folder = Start {
            directory: Some(PathBuf::from("/Users/a/api")),
            line: None,
            run: false,
            held: None,
            uuid: None,
            runs: PaneRuns::UserShell,
            program: None,
            tool: None,
        };
        assert_eq!(
            first_input(Opening::Tab, remote(), Some(&folder)),
            (None, None)
        );
        let history = Start {
            directory: None,
            line: Some("make test".to_owned()),
            run: false,
            held: None,
            uuid: None,
            runs: PaneRuns::UserShell,
            program: None,
            tool: None,
        };
        let (input, inherited) = first_input(Opening::Tab, remote(), Some(&history));
        assert_eq!(input, Some(InitialInput::ready("make test")));
        assert!(
            !input.is_some_and(|input| input.run),
            "the user's ⏎ runs it"
        );
        assert_eq!(inherited, None);
        // A server the user chose to connect to runs in the tab the choice opened, still local:
        // nothing of the source's session is inherited.
        let server = Start {
            directory: None,
            line: Some("ssh db-1".to_owned()),
            run: true,
            held: None,
            uuid: None,
            runs: PaneRuns::UserShell,
            program: None,
            tool: None,
        };
        assert_eq!(
            first_input(Opening::Tab, remote(), Some(&server)),
            (Some(InitialInput::run("ssh db-1")), None)
        );
        // A split started the same way.
        assert_eq!(
            first_input(Opening::Split, remote(), Some(&folder)),
            (None, None)
        );
    }

    fn ssh_target(argv: &[&str]) -> bt_core::RemoteTarget {
        bt_core::RemoteTarget {
            host: "prod".to_owned(),
            port: None,
            kind: RemoteKind::Ssh,
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            line: argv.join(" "),
        }
    }

    #[test]
    fn a_new_tab_or_split_from_a_pane_on_a_server_starts_with_the_same_terminal_not_a_typed_line() {
        let installed = [
            ("ZDOTDIR".to_owned(), "/w".to_owned()),
            ("BATERI_BIN".to_owned(), "/b".to_owned()),
            ("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()),
        ];
        let target = ssh_target(&["ssh", "-p", "2222", "prod"]);
        let held = |opening, start: Option<&Start>, kept, target: Option<&_>, env: &[_]| {
            held_start(opening, start, kept, target, env)
        };
        let expected = Some(Held {
            args: vec!["-p".to_owned(), "2222".to_owned(), "prod".to_owned()],
            close_at_end: false,
            resume: None,
            opener: None,
        });
        // ⌘T and ⌘D carry the source's `ssh` arguments (the program's name is the pipe's).
        assert_eq!(
            held(Opening::Tab, None, true, Some(&target), &installed),
            expected
        );
        assert_eq!(
            held(Opening::Split, None, true, Some(&target), &installed),
            expected
        );
        // ⌥⌘T and ⌘N are local, a restored pane's terminal is the save's, and a pane the
        // palette started is local.
        for opening in [Opening::LocalTab, Opening::Window, Opening::Restore] {
            assert_eq!(
                held(opening, None, true, Some(&target), &installed),
                None,
                "{opening:?}"
            );
        }
        let folder = Start {
            directory: Some(PathBuf::from("/Users/a/api")),
            line: None,
            run: false,
            held: None,
            uuid: None,
            runs: PaneRuns::UserShell,
            program: None,
            tool: None,
        };
        assert_eq!(
            held(Opening::Tab, Some(&folder), true, Some(&target), &installed),
            None
        );
        // A source that is a plain `ssh` (no terminal a server keeps) keeps ⌘T's line.
        assert_eq!(
            held(Opening::Tab, None, false, Some(&target), &installed),
            None
        );
        // Mosh is not a terminal a server keeps, and a session with no target names no server.
        let mosh = bt_core::RemoteTarget {
            kind: RemoteKind::Mosh,
            argv: vec!["mosh".to_owned(), "prod".to_owned()],
            ..ssh_target(&["mosh", "prod"])
        };
        assert_eq!(
            held(Opening::Tab, None, true, Some(&mosh), &installed),
            None
        );
        assert_eq!(held(Opening::Tab, None, true, None, &installed), None);
        assert_eq!(
            held(
                Opening::Tab,
                None,
                true,
                Some(&ssh_target(&["ssh"])),
                &installed
            ),
            None,
            "no server in the arguments"
        );
        // Without the wrapper's binary or the masters' instance the program would find nobody.
        assert_eq!(
            held(Opening::Tab, None, true, Some(&target), &installed[..2]),
            None
        );
        assert_eq!(held(Opening::Tab, None, true, Some(&target), &[]), None);
    }

    #[test]
    fn a_terminal_chosen_from_the_list_is_the_new_panes_first_program_whatever_it_grows_from() {
        let installed = [
            ("BATERI_BIN".to_owned(), "/b".to_owned()),
            ("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()),
        ];
        let chosen = Held {
            args: vec!["rasp".to_owned()],
            close_at_end: false,
            resume: Some(Resume {
                account: "u@rasp:22".to_owned(),
                terminal: "b-7".to_owned(),
            }),
            opener: None,
        };
        let start = Start {
            held: Some(chosen.clone()),
            ..Start::default()
        };
        // From a local pane, a pane on another server, a window or a restore: the terminal
        // is the pane's, asked for by name, not made.
        let other = ssh_target(&["ssh", "-p", "2222", "prod"]);
        for opening in [Opening::Tab, Opening::Split, Opening::LocalTab] {
            assert_eq!(
                held_start(opening, Some(&start), false, None, &installed),
                Some(chosen.clone()),
                "{opening:?}"
            );
            assert_eq!(
                held_start(opening, Some(&start), true, Some(&other), &installed),
                Some(chosen.clone()),
                "{opening:?}"
            );
        }
        // Without the pipe's binary there is no pane that could show it (and never a plain
        // shell in its place): the caller beeps.
        assert_eq!(
            held_start(Opening::Tab, Some(&start), false, None, &[]),
            None
        );
    }

    #[test]
    fn the_servers_the_palette_is_told_of_are_one_per_host_whoever_the_user_typed() {
        let mut servers = Vec::new();
        server_slot(&mut servers, "deploy@db-1");
        server_slot(&mut servers, "rasp");
        server_slot(&mut servers, "db-1").panes.clear();
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["deploy@db-1", "rasp"],
            "the first name stands for both"
        );
    }

    #[test]
    fn a_new_pane_follows_a_pane_on_a_server_into_its_folder() {
        assert_eq!(
            start_directory("/srv/app".to_owned()),
            Some("/srv/app".to_owned())
        );
        // The title's folder, as the dock shows it.
        assert_eq!(
            start_directory("~/src".to_owned()),
            Some("~/src".to_owned())
        );
        // No folder, or one the server could not be sent: none.
        assert_eq!(start_directory(String::new()), None);
        assert_eq!(start_directory("/a\0b".to_owned()), None);
    }

    #[test]
    fn shell_integration_off_asks_nothing() {
        // `"off"` decides on its own: neither is a shell resolved nor a script
        // looked up. The key's meaning is "do not install the wrapper" and that job ends
        // here — the path that parses the marks (`bt-core`) does not go through this arm,
        // so a real OSC 133 printed by another tool is still read.
        let env = zsh_or_fish_env(
            &Inputs::User { config_root: None },
            ShellIntegration::Off,
            || panic!("\"off\" resolved the shell"),
            |_| panic!("\"off\" looked for the script"),
            None,
            None,
        );
        assert!(env.is_empty());
    }

    #[test]
    fn shell_integration_needs_zsh_and_a_script() {
        let user = Inputs::User { config_root: None };
        // A shell we do not recognize: not even a script is looked up, there is nothing to install.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            || Some(PathBuf::from("/bin/sh")),
            |_| panic!("script looked up for a shell without one"),
            None,
            None,
        );
        assert!(env.is_empty(), "wrapper installed for sh");
        // The shell could not be resolved at all (passwd unreadable, no `$SHELL`): the same silent
        // fallback.
        let env = zsh_or_fish_env(&user, ShellIntegration::Auto, || None, |_| None, None, None);
        assert!(env.is_empty(), "wrapper installed for a shell-less session");
        // The shell is zsh but there is no script (missing package): a session without integration
        // is better than a half-installed `ZDOTDIR` — the user's configuration
        // would never have loaded.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            || Some(PathBuf::from("/bin/zsh")),
            |_| None,
            None,
            None,
        );
        assert!(env.is_empty(), "betiksiz ZDOTDIR kuruldu");
    }

    /// A fish at `/opt/homebrew/bin/fish` with its script directory; zsh's is never asked.
    fn fish_and_dir() -> (
        impl FnOnce() -> Option<PathBuf>,
        impl FnOnce(child::ShellKind) -> Option<PathBuf>,
    ) {
        (
            || Some(PathBuf::from("/opt/homebrew/bin/fish")),
            |kind| {
                assert_eq!(kind, child::ShellKind::Fish, "fish asked for zsh's scripts");
                Some(PathBuf::from("/opt/bateri/shell/fish"))
            },
        )
    }

    fn pair(key: &str, value: &str) -> (String, String) {
        (key.to_owned(), value.to_owned())
    }

    #[test]
    fn fish_reads_the_wrapper_through_the_data_dirs() {
        let user = Inputs::User { config_root: None };
        // The user's list: ours goes first and the script finds its entry by
        // `BATERI_FISH_DIR`. There is no `ZDOTDIR`: that is zsh's.
        let (shell, dir) = fish_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            Some("/home/someone/zsh".into()),
            Some("/a:/b".into()),
        );
        assert_eq!(
            env,
            vec![
                pair("BATERI_FISH_DIR", "/opt/bateri/shell"),
                pair("XDG_DATA_DIRS", "/opt/bateri/shell:/a:/b"),
            ]
        );
    }

    #[test]
    fn an_unset_data_dirs_keeps_fishs_defaults() {
        // fish computes its `vendor_conf.d`, `functions` and `completions` paths
        // from the variable at startup: ours alone would drop the two the
        // specification names as the default for an unset one, for the whole
        // session. An empty value is unset.
        let user = Inputs::User { config_root: None };
        for unset in [None, Some(OsString::new())] {
            let (shell, dir) = fish_and_dir();
            let env = zsh_or_fish_env(&user, ShellIntegration::Auto, shell, dir, None, unset);
            assert_eq!(
                env,
                vec![
                    pair("BATERI_FISH_DIR", "/opt/bateri/shell"),
                    pair(
                        "XDG_DATA_DIRS",
                        "/opt/bateri/shell:/usr/local/share:/usr/share"
                    ),
                    pair("BATERI_XDG_UNSET", "1"),
                ]
            );
        }
    }

    /// `[shell] completion_list = false` is told to the script, whatever the tier; the default
    /// adds nothing to the environment.
    #[test]
    fn only_a_shell_without_the_completion_list_is_told_so() {
        for setting in [ShellIntegration::Auto, ShellIntegration::Blocks] {
            for list in [true, false] {
                let (shell, dir) = zsh_and_dir();
                let got = super::shell_integration_env(
                    &Inputs::User { config_root: None },
                    setting,
                    list,
                    shell,
                    dir,
                    |_| None,
                    ProcessEnv::default(),
                );
                assert_eq!(
                    got.env.contains(&pair("BATERI_COMPLETE", "off")),
                    !list,
                    "{:?}",
                    got.env
                );
            }
        }
    }

    #[test]
    fn fish_gets_its_dock_by_the_same_rule_as_zsh() {
        // The dock reads fish's line from the grid, so the one decision is the
        // user's: `"auto"` sends nothing and reserves the share, `"blocks"`
        // tells the script (one decision, two readers) and reserves none.
        let user = Inputs::User { config_root: None };
        let (shell, dir) = fish_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            None,
            Some("/a".into()),
        );
        assert!(
            !env.iter().any(|(key, _)| key == "BATERI_DOCK"),
            "the default tier wrote the dock decision to fish: {env:?}"
        );
        assert_eq!(dock_rows_at_birth(&env, ShellIntegration::Auto), DOCK_ROWS);

        let (shell, dir) = fish_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Blocks,
            shell,
            dir,
            None,
            Some("/a".into()),
        );
        assert!(env.contains(&pair("BATERI_DOCK", "off")), "{env:?}");
        assert_eq!(dock_rows_at_birth(&env, ShellIntegration::Blocks), 0);
    }

    #[test]
    fn fish_falls_back_to_no_integration_when_it_cannot_be_set_up() {
        let user = Inputs::User { config_root: None };
        // No script for it (missing package): zsh's directory is not fish's.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            || Some(PathBuf::from("/opt/homebrew/bin/fish")),
            |_| None,
            None,
            None,
        );
        assert!(env.is_empty(), "wrapper installed without a script");
        // A list the user's children could not get back: not a half-installed one.
        use std::os::unix::ffi::OsStringExt as _;
        let (shell, dir) = fish_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            None,
            Some(OsString::from_vec(vec![0x2f, 0xff, 0xfe])),
        );
        assert!(env.is_empty(), "wrapper installed with a non-UTF-8 list");
        // The list is `:`-separated: an entry cannot hold one.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            || Some(PathBuf::from("/usr/bin/fish")),
            |_| Some(PathBuf::from("/opt/a:b/shell/fish")),
            None,
            None,
        );
        assert!(env.is_empty(), "wrapper installed at a path with a colon");
        // `"off"` is absolute for fish too.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Off,
            || panic!("\"off\" resolved the shell"),
            |_| panic!("\"off\" looked for the script"),
            None,
            None,
        );
        assert!(env.is_empty());
    }

    /// The whole decision for bash at `/opt/homebrew/bin/bash`, with the version the shell
    /// "answers" and the user's own `ENV`.
    fn bash_integration(
        setting: ShellIntegration,
        answer: Option<child::BashVersion>,
        user_env: Option<OsString>,
    ) -> Integration {
        super::shell_integration_env(
            &Inputs::User { config_root: None },
            setting,
            true,
            || Some(PathBuf::from("/opt/homebrew/bin/bash")),
            |kind| {
                assert_eq!(
                    kind,
                    child::ShellKind::Bash,
                    "bash asked for another script"
                );
                Some(PathBuf::from("/opt/bateri/shell/bash"))
            },
            |path| {
                assert_eq!(path, Path::new("/opt/homebrew/bin/bash"));
                answer
            },
            ProcessEnv {
                zdotdir: Some("/home/someone/zsh".into()),
                data_dirs: Some("/a:/b".into()),
                env: user_env,
            },
        )
    }

    #[test]
    fn bash_is_read_through_env_in_posix_mode_and_gets_the_dock_the_setting_says() {
        // `ENV` names the file a `--posix` bash reads; the arguments and the environment are
        // one answer. The dock follows the setting as it does for fish: `"auto"` sends nothing
        // about it and reserves the share, `"blocks"` tells the script there is none.
        let env = "/opt/bateri/shell/bash/bateri.bash".to_owned();
        let got = bash_integration(
            ShellIntegration::Auto,
            Some(child::BashVersion::new(5, 3)),
            None,
        );
        assert_eq!(got.env, vec![("ENV".to_owned(), env.clone())]);
        assert_eq!(got.shell_args, vec!["--posix".to_owned()]);
        assert_eq!(
            dock_rows_at_birth(&got.env, ShellIntegration::Auto),
            DOCK_ROWS
        );
        let got = bash_integration(
            ShellIntegration::Blocks,
            Some(child::BashVersion::new(5, 3)),
            None,
        );
        assert_eq!(
            got.env,
            vec![
                ("ENV".to_owned(), env),
                ("BATERI_DOCK".to_owned(), "off".to_owned()),
            ]
        );
        assert_eq!(got.shell_args, vec!["--posix".to_owned()]);
        assert_eq!(dock_rows_at_birth(&got.env, ShellIntegration::Blocks), 0);
        // Another shell's variables never reach bash.
        let got = bash_integration(
            ShellIntegration::Auto,
            Some(child::BashVersion::new(5, 3)),
            None,
        );
        assert!(
            !got.env
                .iter()
                .any(|(key, _)| key.contains("ZDOTDIR") || key.contains("XDG")),
            "bash got another shell's environment: {:?}",
            got.env
        );
    }

    #[test]
    fn a_bash_before_4_4_is_left_as_it_was() {
        // `PS0` is 4.4's: below it a block would open at the prompt and never close. The
        // answer is everything or nothing — no environment, no argument, no share — and a
        // shell that did not answer counts as too old.
        for (name, answer) in [
            ("3.2", Some(child::BashVersion::new(3, 2))),
            ("4.3", Some(child::BashVersion::new(4, 3))),
            ("no answer", None),
        ] {
            let got = bash_integration(ShellIntegration::Auto, answer, None);
            assert_eq!(got, Integration::default(), "{name}");
        }
        for (major, minor) in [(4, 4), (5, 0), (5, 3)] {
            let got = bash_integration(
                ShellIntegration::Auto,
                Some(child::BashVersion::new(major, minor)),
                None,
            );
            assert!(!got.env.is_empty(), "{major}.{minor} was refused");
        }
    }

    #[test]
    fn the_version_is_asked_only_of_a_bash_that_would_use_it() {
        // A process is started for the question: `"off"`, a missing script and the other
        // shells never pay for it.
        let user = Inputs::User { config_root: None };
        let never = |_: &Path| -> Option<child::BashVersion> { panic!("the version was asked") };
        let bash = || Some(PathBuf::from("/opt/homebrew/bin/bash"));
        let got = super::shell_integration_env(
            &user,
            ShellIntegration::Off,
            true,
            || panic!("\"off\" resolved the shell"),
            |_| panic!("\"off\" looked for the script"),
            never,
            ProcessEnv::default(),
        );
        assert_eq!(got, Integration::default());
        let got = super::shell_integration_env(
            &user,
            ShellIntegration::Auto,
            true,
            bash,
            |_| None,
            never,
            ProcessEnv::default(),
        );
        assert_eq!(got, Integration::default(), "a bash without a script");
        let (shell, dir) = zsh_and_dir();
        let got = super::shell_integration_env(
            &user,
            ShellIntegration::Auto,
            true,
            shell,
            dir,
            never,
            ProcessEnv::default(),
        );
        assert!(!got.env.is_empty(), "zsh lost its wrapper");
        assert!(got.shell_args.is_empty(), "zsh was given arguments");
    }

    #[test]
    fn the_users_env_comes_back_through_bateri_env() {
        let new = Some(child::BashVersion::new(5, 3));
        let script = "/opt/bateri/shell/bash/bateri.bash".to_owned();
        // The user's own `ENV` is carried for the script to put back.
        let got = bash_integration(ShellIntegration::Auto, new, Some("/home/me/.shrc".into()));
        assert!(
            got.env
                .contains(&("BATERI_ENV".to_owned(), "/home/me/.shrc".to_owned())),
            "{:?}",
            got.env
        );
        // Absent, empty, or already ours (leaked from a parent): nothing to put back, and the
        // script then unsets `ENV` instead of handing it its own file as the user's.
        for value in [None, Some(OsString::new()), Some(script.clone().into())] {
            let got = bash_integration(ShellIntegration::Auto, new, value.clone());
            assert!(
                !got.env.iter().any(|(key, _)| key == "BATERI_ENV"),
                "{value:?}: {:?}",
                got.env
            );
        }
        // A value that is not UTF-8 cannot be handed back, and the script would delete a
        // variable of the user's it never saw: the integration is not installed.
        use std::os::unix::ffi::OsStringExt as _;
        let odd = OsString::from_vec(b"/x/\xff".to_vec());
        assert_eq!(
            bash_integration(ShellIntegration::Auto, new, Some(odd)),
            Integration::default()
        );
    }

    #[test]
    fn zsh_gets_nothing_of_fishs() {
        let user = Inputs::User { config_root: None };
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            None,
            Some("/a:/b".into()),
        );
        assert!(
            !env.iter()
                .any(|(key, _)| key.contains("XDG") || key.contains("FISH")),
            "zsh got fish's environment: {env:?}"
        );
    }

    #[test]
    fn shell_integration_hands_the_original_zdotdir_to_the_script() {
        let user = Inputs::User { config_root: None };
        // The user has no `ZDOTDIR`: only our own directory goes to the script
        // and `BATERI_ZDOTDIR`'s **absence** means "the user had none either".
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(&user, ShellIntegration::Auto, shell, dir, None, None);
        assert_eq!(
            env,
            vec![("ZDOTDIR".to_owned(), "/opt/bateri/shell/zsh".to_owned())]
        );
        // An empty value counts as unset (`decide_locale`'s rule): "putting it
        // back" would create a variable pointing at `$HOME`.
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            Some(OsString::new()),
            None,
        );
        assert_eq!(
            env.len(),
            1,
            "an empty ZDOTDIR was counted as a value to restore"
        );
        // The user has a `ZDOTDIR`: the second pair goes too so the script
        // can put it back.
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            Some("/home/someone/zsh".into()),
            None,
        );
        assert_eq!(
            env,
            vec![
                ("ZDOTDIR".to_owned(), "/opt/bateri/shell/zsh".to_owned()),
                ("BATERI_ZDOTDIR".to_owned(), "/home/someone/zsh".to_owned()),
            ]
        );
    }

    #[test]
    fn only_a_shell_prompt_is_announced_to_the_script() {
        // **The default's only record is in the script.** On the `"terminal"` arm not a single
        // byte is added to the environment: the script's "no variable → the prompt is the terminal's" rule
        // carries the default alone. Had a value been sent here too
        // the default would be written in two places and when one changed the other
        // would silently go stale.
        let user = Inputs::User { config_root: None };
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(&user, ShellIntegration::Auto, shell, dir, None, None);
        assert!(
            !env.iter().any(|(key, _)| key == "BATERI_DOCK"),
            "the default tier wrote something to the environment"
        );

        // `"blocks"`: the wrapper **is installed** (for blocks and marks) but the
        // input line and the prompt stay the shell's. This variable is the only difference
        // that goes to the script; not reserving the dock gutter is a separate decision and is on this side
        // (`ShellIntegration::wants_dock`, `birth`).
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(&user, ShellIntegration::Blocks, shell, dir, None, None);
        assert_eq!(
            env,
            vec![
                ("ZDOTDIR".to_owned(), "/opt/bateri/shell/zsh".to_owned()),
                ("BATERI_DOCK".to_owned(), "off".to_owned()),
            ]
        );

        // `"off"` is outside the three tiers: with no wrapper installed it does not matter who
        // draws the prompt, and the "nothing is installed" promise is absolute.
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Off,
            || panic!("\"off\" resolved the shell"),
            |_| panic!("\"off\" looked for the script"),
            None,
            None,
        );
        assert!(env.is_empty());
    }

    #[test]
    fn a_self_referential_zdotdir_is_not_handed_back() {
        // The `ZDOTDIR` in the environment is already **the script's own directory**: there is no
        // "user value" to put back. If it were given the script would reload its own `.zshenv`
        // and recurse up to zsh's `FUNCNEST` limit; the measured
        // result was 336 lines of errors and a session left without `ZDOTDIR`
        // (found in code review).
        let user = Inputs::User { config_root: None };
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            Some("/opt/bateri/shell/zsh".into()),
            None,
        );
        assert_eq!(
            env,
            vec![("ZDOTDIR".to_owned(), "/opt/bateri/shell/zsh".to_owned())],
            "a self-referential ZDOTDIR was handed back to the script"
        );
    }

    #[test]
    fn a_non_utf8_zdotdir_refuses_the_integration() {
        // "Absent" and "unusable" are separate: `var().ok()` merged the two
        // and the result was silent data loss — the script, thinking "the user had none",
        // would **delete** `ZDOTDIR` at session end, i.e. the user's whole
        // configuration would vanish undiagnosed. Not installing integration at all
        // is the fallback the neighboring edges (non-UTF-8 script path, unrecognized `$SHELL`)
        // already chose.
        use std::os::unix::ffi::OsStringExt as _;
        let user = Inputs::User { config_root: None };
        let (shell, dir) = zsh_and_dir();
        let env = zsh_or_fish_env(
            &user,
            ShellIntegration::Auto,
            shell,
            dir,
            Some(OsString::from_vec(vec![0x2f, 0xff, 0xfe])),
            None,
        );
        assert!(env.is_empty(), "wrapper installed with a non-UTF-8 ZDOTDIR");
    }

    /// The relaunch waits for a transfer or an
    /// open password sheet, either alone; with neither it goes at once.
    #[test]
    fn an_update_waits_for_a_transfer_or_a_password_sheet() {
        assert!(!UpdateWait::default().holds());
        assert!(
            UpdateWait {
                transfers: 1,
                sheet: false
            }
            .holds()
        );
        assert!(
            UpdateWait {
                transfers: 0,
                sheet: true
            }
            .holds()
        );
    }

    /// The modifier state is readable before `NSApplication` exists — the
    /// sequence point's ⇧ — and a timed run never asks.
    /// What a launch decides about the terminals the bateri before left is the session
    /// directory's owner's alone, and it knows an update from the bateri before kablo by its
    /// holder: the ledger of that bateri does not say it left to be updated, and a launch that
    /// took the missing mark for a crash's would end the servers' terminals under `"update"`.
    /// A launch that skips the restore and finds terminals waiting writes no session over the one
    /// that names them, or the next launch would find them nobody's. A source scan, because
    /// the launch needs a window server.
    #[test]
    fn a_launch_leaves_the_terminals_waiting_to_the_session_that_names_them() {
        let app = include_str!("app.rs");
        let at = app
            .find("    fn restore_or_open_windows(")
            .expect("restore_or_open_windows");
        let body = &app[at..at + app[at..].find("\n    }\n").expect("its end")];
        let lock = body.find("self.restore_lock()").expect("the lock");
        let leftovers = body.find("end_leftovers()").expect("the leftovers");
        assert!(
            lock < leftovers && body[lock..leftovers].contains("lock.is_some()"),
            "only the owner of the session directory ends what the bateri before left"
        );
        assert!(body[..leftovers].contains("self.ivars().old_update"));
        let skip = body
            .find("if self.ivars().skip_restore.get()")
            .expect("the skip");
        assert!(
            body[skip..].contains("keeps_local()"),
            "a skipped launch with terminals waiting gives up the lock"
        );
    }

    /// A quit that is not ⌘Q (the Apple Event macOS sends at log out, restart and shutdown, Dock ▸
    /// Quit, `osascript … quit`) is the same quit: AppKit turns the event into `terminate:`, and
    /// `terminate:` asks `applicationShouldTerminate:` and then runs `applicationWillTerminate:`,
    /// where `shutdown` has every step of the quit. That holds while the shell registers no
    /// handler of its own for the quit event (one would be a second road, with its own steps): no
    /// source of it, in whichever folder, outside its tests, names one. What the quit then has to
    /// get through is in `promise::Kept`'s doc and `tests/terminate.rs`, which quits by the event
    /// itself. A source scan, because a quit needs a window server.
    #[test]
    fn a_quit_by_apple_event_is_the_menus_quit_with_every_step_of_it() {
        // The source of a file without the items its `#[cfg(test)]` at the left edge makes tests of.
        fn without_tests(source: &str) -> String {
            let mut kept = String::new();
            let mut lines = source.lines();
            while let Some(line) = lines.next() {
                if line != "#[cfg(test)]" {
                    kept.push_str(line);
                    kept.push('\n');
                    continue;
                }
                // The item after it ends at the line that closes it, or at a `;` before any `{`.
                let mut opened = false;
                for line in lines.by_ref() {
                    opened |= line.contains('{');
                    if line == "}" || (!opened && line.ends_with(';')) {
                        break;
                    }
                }
            }
            kept
        }
        fn sources(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("a source directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && path.file_name().is_some_and(|name| name != "tests.rs")
                {
                    found.push(path);
                }
            }
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        sources(&dir, &mut found);
        assert!(found.len() > 50, "the walk finds the shell's sources");
        let own_handler = ["set", "EventHandler"].concat();
        let quit_event = ["kAE", "QuitApplication"].concat();
        for path in found {
            let source = without_tests(&std::fs::read_to_string(&path).expect("a source file"));
            assert!(
                !source.contains(&own_handler) && !source.contains(&quit_event),
                "{} handles the quit event itself: a second road to the quit",
                path.display()
            );
        }

        let app = include_str!("app.rs");
        let body_of = |name: &str| {
            let at = app.find(name).expect(name);
            &app[at..at + app[at..].find("\n        }\n").expect("its end")]
        };
        let will = body_of("        fn will_terminate(");
        assert!(
            will.contains("self.shutdown()"),
            "the quit's steps are in `shutdown`, which this notification runs"
        );
        let at = app.find("    fn shutdown(&self)").expect("shutdown");
        let shutdown = &app[at..at + app[at..].find("\n    }\n").expect("its end")];
        assert!(
            shutdown.contains("crate::pane_offer::end_offers(None)"),
            "and the pasteboard's offers go with them"
        );
    }

    /// What the bateri before left on this Mac and no pane of the launch shows is shown again,
    /// never ended: the launch waits for this Mac's account, and each terminal is named to its new
    /// pane in the ledger before the pane is built, so that the pane finds it. Before, a launch
    /// that built no windows from a lost layout ended every program the quit had kept. A source
    /// scan, because the launch needs a window server.
    #[test]
    fn a_launch_shows_again_what_no_pane_of_it_shows_and_ends_none_of_it() {
        let app = include_str!("app.rs");
        let body_of = |name: &str| {
            let at = app.find(name).expect(name);
            &app[at..at + app[at..].find("\n    }\n").expect("its end")]
        };
        let launch = body_of("    fn restore_or_open(");
        assert!(launch.contains("self.show_unshown_when_ready()"));
        let ready = body_of("    fn show_unshown_when_ready(");
        assert!(ready.contains("hold_service::when_local("));
        assert!(ready.contains("show_unshown_terminals()"));
        assert!(
            !launch.contains("end_"),
            "a launch ends nothing of what was left"
        );
        let show = body_of("    fn show_unshown_terminals(");
        let named = show
            .find("hold_service::register_local(")
            .expect("named first");
        let built = show.find("self.restore_window(").expect("then built");
        assert!(named < built);
        assert!(
            show.contains(".filter(|pane| pane.keeps_local_terminal())"),
            "an ordinary pane shows none"
        );
    }

    /// A launch that reads the session is counted first, and only a settled launch takes the
    /// count back (and says it is still running) and a clean quit the marker: the launch after a
    /// restore that crashed reads less of it, and the launch after a crash of any time is known
    /// for it. The clean quit takes the marker whatever `save_session` found to save. A source
    /// scan, because the launch needs a window server.
    #[test]
    fn a_launch_is_counted_before_it_reads_the_session_until_it_settles_or_quits() {
        let app = include_str!("app.rs");
        let body_of = |name: &str| {
            let at = app.find(name).expect(name);
            &app[at..at + app[at..].find("\n    }\n").expect("its end")]
        };
        let windows = body_of("    fn restore_or_open_windows(");
        let count = windows.find("restore::begin_launch(").expect("the count");
        let read = windows.find("self.take_saved(").expect("the read");
        assert!(
            count < read,
            "counted before anything of the session is read"
        );
        // And said before the first pane is made, with an update's relaunch left out.
        let said = windows
            .find("hold_service::set_unexpected_launch(")
            .expect("the word to the panes");
        assert!(said < read && windows.contains("restore::follows_unexpected_quit("));
        assert!(body_of("    fn settled(").contains("restore::settle_attempt("));
        assert!(!body_of("    fn settled(").contains("clear_attempt"));
        assert!(!body_of("    fn save_session(").contains("clear_attempt"));
        // The quit clears the marker by the directory, right after the save and not inside it.
        let shutdown = body_of("    fn shutdown(");
        assert!(
            shutdown.find("self.save_session()").expect("the save")
                < shutdown.find("self.mark_clean_quit()").expect("the mark")
        );
        assert!(body_of("    fn mark_clean_quit(").contains("restore::clear_attempt_in("));
        // A launch that gave the session up writes none until the person opens it.
        let skip = windows
            .find("if self.ivars().skip_restore.get()")
            .expect("the skip");
        assert!(windows[skip..].contains("!self.ivars().gave_up.get()"));
        assert!(
            body_of("    pub(crate) fn open_given_up_windows(")
                .contains("begin_launch(&lock, true)")
        );
        assert!(
            body_of("    pub(crate) fn open_given_up_windows(").contains("self.settle_later()"),
            "the windows the person opened settle like those of any launch"
        );
        // The launch that gave up let go of the lock; Open Them takes it again, and `take_saved`
        // keeps it for the save at quit, so that what it opens is written.
        let open_them = body_of("    pub(crate) fn open_given_up_windows(");
        assert!(
            open_them
                .find("self.restore_lock()")
                .expect("the lock taken again")
                < open_them.find(".take_saved(lock)").expect("the read")
        );
        assert!(
            body_of("    fn take_saved(").contains("self.ivars().restore_lock.replace(Some(lock))")
        );
        // It leaves the layout's write to settling, as every launch does.
        assert!(open_them.contains("self.ivars().layout_writer.set(false)"));
        // A launch that gave the windows up and quits with them unopened leaves the marker.
        assert!(body_of("    fn mark_clean_quit(").contains("!self.ivars().gave_up.get()"));
    }

    #[test]
    fn shift_is_read_without_an_application() {
        let _ = NSEvent::modifierFlags_class();
        let timed = Options {
            run: Some(Run {
                seconds: 1,
                workload: Workload::Smoke,
                stats_since: None,
            }),
        };
        assert!(!shift_held_at_launch(&timed));
    }
}
