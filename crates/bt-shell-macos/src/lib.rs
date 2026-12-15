//! bt-shell-macos — the AppKit shell: windows, tabs, splits, menus, keyboard,
//! services.
//!
//! AppKit directly through `objc2-app-kit`; it never sees Metal, leaves drawing
//! to `bt-gpu` and lets `Renderer::system_default` set up the device — one
//! renderer per pane (`pane`). It does not drive the frame either: it wires the
//! pane, the session and the display link together and the rest is `bt-gpu`'s
//! rhythm; the vsync ticks come from this crate's `Pacer` (`pacer`:
//! `NSView.displayLink` used as a timer, `CACurrentMediaTime` as the time base).
//! App-wide state (`app`), per-window state (`window`: chrome, the close
//! question, tab actions), per-tab state (`tab`: the splits container, the
//! focused pane, the title's read) and per-session state (`pane`: an `NSView`
//! subclass; the session's core, the search bar, the upload queue and the
//! pane-level menu selectors) live in separate objects.
//!
//! **A pane is opened one way, by bateri's tabs and by the tests alike** ([`embed`]): what it is
//! born with ([`embed::Config`]), the owner that hears its events
//! ([`embed::Host`]; bateri's is `tab::TabHost`) and who the application is
//! ([`embed::Identity`]); main-queue callbacks find the pane by its id whoever
//! owns it ([`embed::pane`]). The pane and the modules it is made of never
//! reach the application's (`app`, `window`, `tab`, `menu`, …): what they need
//! goes through the owner or comes down to them — `make audit` holds both
//! rules, and a test opens a pane with no bateri application object at all
//! (`tests/embed.rs`). Every menu job is a named method on the pane — the
//! selector is a wrapper calling it. Every sheet begins, ends and is asked
//! about through one gate (`sheets`), which decides where it sits.
//!
//! The keyboard flows to the PTY from here (`view`, `clipboard`) and the mouse
//! to the session (selection and scrolling, `view`); a file dropped from Finder
//! lands on the input line through `view`'s drag destination, and a tab dragged
//! out of its strip travels as a drag session of its own (`tab_drag`). The main menu
//! (`menu`), the settings window (`settings_window`, writing through the
//! settings edit path), the floating search bar (`search_bar`), the split
//! container (`split_view`), the remote upload's sheet, queue driver and
//! notifications (`uploader`), the card a pane with no dock shows its transfer on
//! (`upload_card`), the updater (`updater`, Sparkle loaded at run
//! time) and the shell's locale from `NSLocale` (`locale`) are here too. The
//! system's light/dark appearance is read here (`app`, KVO on
//! `NSApp.effectiveAppearance`) and the window chrome is painted to the theme
//! (`window`). This crate also owns the teardown order and the smoke watchdog.
//!
//! The platform-independent half — settings reading, the split tree, zoom,
//! notices, the gesture ledger, shell quoting, key encoding, the upload rules,
//! the process table, the child's command and environment, and the file watch
//! — lives in `bt-shell-common` and is imported at the crate root below,
//! so `crate::settings` and friends keep resolving.

mod agent;
pub(crate) mod app;
mod apps_card;
mod arrange;
mod browser_install;
mod card;
mod card_gesture;
mod carry;
mod clipboard;
mod context_menu;
mod dev_fault;
mod drag_board;
pub mod embed;
pub mod feel;
mod footer;
mod global_keys;
mod hold_service;
mod hyperlink;
mod inspector;
mod keychain;
mod launch;
mod leaving;
mod locale;
mod menu;
mod native_browser;
mod native_page;
mod open_files;
mod overview;
mod pacer;
mod palette;
mod pane;
mod pane_board;
mod pane_carry;
mod pane_drag;
mod pane_files;
mod pane_offer;
mod password_sheet;
mod pencere_view;
mod pointer;
mod program_wait;
mod promise;
mod remote_ports;
mod remove_host;
#[cfg(debug_assertions)]
mod sample_page;
mod screens;
mod search_bar;
mod server_card;
mod server_stats;
mod settings_window;
mod setup_row;
mod sheets;
mod snapshot;
mod split_motion;
mod split_view;
mod stats;
mod stderr_log;
mod tab;
mod tab_bar;
mod tab_drag;
mod tab_merge;
mod tint;
mod transfer_fill;
mod updater;
mod upload_card;
mod uploader;
mod view;
mod wait_line;
mod window;
mod zoom_motion;

// The platform-independent half lives in `bt-shell-common`; imported
// at the crate root so `crate::settings` and friends keep resolving.
use bt_shell_common::{
    child, download, environment, focus, font_options, gesture, grid, groups, icon, ids, jobs,
    keys, links, moves, notices, port_forward, ports, program, quote, remote_files, remote_helper,
    restore, retired_holders, settings, split, ssh_route, tabs, undo, upload, watch, zoom,
};

use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use bt_core::SHUTDOWN_GRACE;

pub use bt_gpu::GpuError;

/// The `bateri` binary as ssh's askpass: `main`'s first call —
/// `Some(exit code)` ends the process before any AppKit or window-server
/// work. Re-exported here so the binary gains no new crate edge.
pub use bt_shell_common::ssh_route::askpass_main as askpass;

/// A drag of ours has written the drag pasteboard ([`drag_board`]'s doc): what the quit then lets
/// go of. Only for `tests/terminate.rs`, which writes a file promise of its own and quits.
#[doc(hidden)]
pub fn drag_board_noted() {
    drag_board::note_drag();
}

/// What `applicationShouldTerminate:` does where the quit is certain: the drag pasteboard is let
/// go of if it is still ours. Only for `tests/terminate.rs`.
#[doc(hidden)]
pub fn drag_board_released_for_quit() {
    drag_board::release_for_quit();
}

/// Builds the settings window without showing it, lays out every page with the default settings
/// and lists what overlaps; with `shots`, writes each page there as a PNG. Only for
/// `tests/settings_window.rs`: a layout that leaves a height open builds without a word and draws
/// its rows over one another, and only measuring the laid-out frames sees it.
#[doc(hidden)]
pub fn settings_layout_problems(
    mtm: MainThreadMarker,
    shots: Option<&std::path::Path>,
) -> Vec<String> {
    settings_window::SettingsWindow::new(mtm).layout_problems(shots)
}

/// The Hotkey Window page's shortcut row in the states a person finds it in (no shortcut, a chord,
/// a double tap), laid out and measured; with `shots`, the page and the window of each are written
/// there as PNGs. Only for `tests/hotkey_row.rs`.
#[doc(hidden)]
pub fn hotkey_row_problems(mtm: MainThreadMarker, shots: Option<&std::path::Path>) -> Vec<String> {
    settings_window::SettingsWindow::new(mtm).hotkey_row_problems(shots)
}

/// What is wrong with how a page's text fields stand in their rooms (the line of the face, the rows
/// a box holds, the capitals in the middle of a box, a press in the padding), measured on AppKit's
/// own fields. Only for `tests/page_field.rs`.
#[doc(hidden)]
pub fn page_field_problems(mtm: MainThreadMarker) -> Vec<String> {
    native_page::field_problems(mtm)
}

/// Opens the hotkey window's panel through the shell's own setup and lists what is wrong with it
/// (class, style, standing flags, the frames the rules compute, hiding). Only for
/// `tests/hotkey_panel.rs`.
#[doc(hidden)]
pub fn hotkey_panel_problems(mtm: MainThreadMarker) -> Vec<String> {
    window::hotkey_panel_problems(mtm)
}

/// Builds the card a server asks about its programs with, in each of its states, over a pane-sized
/// stand-in in a light and a dark appearance, and lists what runs into what; with `shots`, writes
/// each as a PNG there. Only for `tests/settings_window.rs`.
#[doc(hidden)]
pub fn apps_card_layout_problems(
    mtm: MainThreadMarker,
    shots: Option<&std::path::Path>,
) -> Vec<String> {
    apps_card::layout_check::layout_problems(mtm, shots)
}

/// The one-time note about opening links in browserpen, in each of its forms, laid out; with `shots`,
/// written as PNGs there. Only for `tests/settings_window.rs`.
#[doc(hidden)]
pub fn links_note_layout_problems(
    mtm: MainThreadMarker,
    shots: Option<&std::path::Path>,
) -> Vec<String> {
    app::note_layout_problems(mtm, shots)
}

/// Builds the settings window, shows it off the screen before it has a theme, refreshes it in two
/// light themes and lists each time the sidebar's "Open settings.toml" is not titled in the
/// theme's text colour. Only for `tests/settings_window.rs`, before anything else there: a button
/// keeps the colour its title had when it was first drawn, and a light grey left from before the
/// theme reads as a button that is off. `None` when the screen shows no window to read, as while
/// it is locked.
#[doc(hidden)]
pub fn settings_title_problems(mtm: MainThreadMarker) -> Option<Vec<String>> {
    settings_window::SettingsWindow::new(mtm).title_problems()
}

/// An Objective-C exception that unwinds out of `body` is an error, and nothing else is touched:
/// a panic passes through (the page's boundary catches it), and an exception raised anywhere
/// else is left to whoever catches it — AppKit's own catcher in its event loop keeps the process,
/// where objc2's `catch-all` (every message send made a panic) ended it
/// (measured on objc2 0.6.4: the process exits 101 where `exception` alone survives).
pub(crate) fn contain(body: &mut dyn FnMut()) -> Result<(), String> {
    match objc2::exception::catch(std::panic::AssertUnwindSafe(body)) {
        Ok(()) => Ok(()),
        Err(Some(exception)) => Err(format!("uncaught exception {exception:?}")),
        Err(None) => Err("uncaught exception nil".to_owned()),
    }
}

/// The profile this copy of the application names in its `Info.plist` (`BateriProfile`): a
/// development copy's (`make dev`) settings are its own
/// ([`bt_shell_common::settings::profile_root`]). `None` for the application itself, and for a
/// process with no bundle (`cargo run`).
pub(crate) fn profile() -> Option<String> {
    let value = objc2_foundation::NSBundle::mainBundle()
        .objectForInfoDictionaryKey(objc2_foundation::ns_string!("BateriProfile"))?;
    let name = value.downcast::<objc2_foundation::NSString>().ok()?;
    Some(name.to_string())
}

/// The remote shell integration's state file on macOS:
/// `~/Library/Application Support/bateri/remote-hosts` — bateri's own file,
/// not the user's `settings.toml`.
pub(crate) fn remote_hosts_path(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library/Application Support/bateri/remote-hosts")
}

/// The folder of the programs bateri follows (`[apps] sources`, [`bt_shell_common::apps`]) on macOS:
/// `~/Library/Application Support/bateri/apps`, beside the remote shell integration's state — and,
/// for a copy that names a profile of its own (`make dev`), under `bateri-{profile}`: a copy with
/// another settings file must not take the installed application's programs off the list.
pub(crate) fn apps_path(home: &std::path::Path, profile: Option<&str>) -> std::path::PathBuf {
    let folder = match bt_shell_common::settings::plain_profile(profile) {
        Some(profile) => format!("bateri-{profile}"),
        None => "bateri".to_owned(),
    };
    home.join("Library/Application Support")
        .join(folder)
        .join("apps")
}

/// The folder of the programs this copy follows ([`apps_path`] under the home directory), for the
/// Apps page's lookups and approvals; `None` without a home directory.
pub(crate) fn apps_root() -> Option<std::path::PathBuf> {
    Some(apps_path(&child::home()?, profile().as_deref()))
}

/// What answers the machines that ask about programs (`package`): one for the process, since it
/// remembers what it read of the sources lately and how often each machine made it go out. `None`
/// without a home directory, or where this machine has no target name.
pub(crate) fn apps_answerer() -> Option<std::sync::Arc<bt_shell_common::apps::Answerer>> {
    static ANSWERER: std::sync::OnceLock<Option<std::sync::Arc<bt_shell_common::apps::Answerer>>> =
        std::sync::OnceLock::new();
    ANSWERER
        .get_or_init(|| {
            let config = bt_shell_common::apps::Config::for_this_machine(apps_root()?)?;
            Some(std::sync::Arc::new(bt_shell_common::apps::Answerer::new(
                config,
                std::sync::Arc::new(bt_shell_common::apps::Curl),
            )))
        })
        .clone()
}

/// The `kablo bateri package watch` of each machine a connection is up to: one set for the
/// process, shared by the connections that start them and by Check Now, which ends them to have
/// them ask again.
pub(crate) fn apps_watches() -> std::sync::Arc<bt_shell_common::apps::Watches> {
    static WATCHES: std::sync::OnceLock<std::sync::Arc<bt_shell_common::apps::Watches>> =
        std::sync::OnceLock::new();
    WATCHES
        .get_or_init(|| std::sync::Arc::new(bt_shell_common::apps::Watches::new()))
        .clone()
}

/// `bateri ssh-argv [--tty] [--block N] [--instance I] [--cwd D] -- <ssh arguments…>`: `Some(exit code)` when
/// the process was started as the subcommand, `None` otherwise. `main` calls
/// it before the window-server check — a shell started before an update has
/// the previous `ssh` function, which asks it on every `ssh`, in any session.
/// **It prints nothing, whatever the call, and exits with zero**: nothing is
/// the plain `ssh` to that function, and there is no wrapped form to hand out
/// any more (today's function runs `bateri ssh-hold`, whose running bateri
/// decides what the call is). The call is not read — every form the function
/// ever made (the flags are optional and ordered) gets the same answer, and a
/// call of a form nobody made yet cannot fail it.
pub fn ssh_argv() -> Option<i32> {
    ssh_argv_of(std::env::args_os().skip(1))
}

/// [`ssh_argv`] on the arguments that follow the program's name.
fn ssh_argv_of(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<i32> {
    (args.next()? == "ssh-argv").then_some(0)
}

/// `bateri ssh-fell-back --rc N [--instance I] -- <ssh arguments…>`:
/// [`ssh_argv`]'s sibling, asked by the local zsh's `ssh` function
/// after a wrapped `ssh` ended with `N` — `Some(exit code)` when the process
/// was started as the subcommand. The body is
/// [`bt_shell_common::ssh_wrap::ssh_fell_back_main`]; here only the platform's
/// inputs: the state file's path and the socket roots. Every failure prints
/// nothing, and nothing means "no rerun".
pub fn ssh_fell_back() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "ssh-fell-back" {
        return None;
    }
    let Some(argv) = args
        .map(|arg| arg.into_string().ok())
        .collect::<Option<Vec<String>>>()
    else {
        return Some(0);
    };
    let Some(home) = child::home() else {
        return Some(0);
    };
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    Some(bt_shell_common::ssh_wrap::ssh_fell_back_main(
        &argv,
        &ssh_route::SystemSsh,
        &remote_hosts_path(&home),
        &ssh_route::socket_bases(Some(&home), uid),
        bt_shell_common::ssh_wrap::FELL_BACK_PATIENCE,
        &mut std::io::stdout().lock(),
    ))
}

/// `bateri ssh-hold [--first] … [-- <ssh arguments…>]`: a pane's program that
/// shows a terminal kept on a kablo server. `Some(exit code)` when the process
/// was started as the subcommand (and none if it replaces itself with another
/// program), `None` otherwise. `main` calls it before the window-server check:
/// the pane's own session runs it and it has no window. The body is
/// [`bt_shell_common::hold::hold_main`]; here only the platform's inputs: the
/// instance directory the pane was born under (`BATERI_SSH_INSTANCE`, which
/// an update keeps), the socket roots by the expression the application's
/// listener uses, and the shell a first program ends in. Every failure before
/// a terminal is shown runs the plain `ssh` in its place, so nothing here can
/// open a window or stand in the way of a connection.
pub fn ssh_hold() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != bt_shell_common::hold::SUBCOMMAND {
        return None;
    }
    let argv: Vec<std::ffi::OsString> = args.collect();
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let env = bt_shell_common::hold::Env {
        instance: std::env::var("BATERI_SSH_INSTANCE").ok(),
        roots: ssh_route::socket_bases(child::home().as_deref(), uid),
        ssh: "ssh".into(),
        shell: |shell_args| child::shell_command(shell_args).0,
    };
    Some(bt_shell_common::hold::execute(
        bt_shell_common::hold::hold_main(&argv, &env),
    ))
}

/// `bateri tool-hold`: the program of a pane that is one of bateri's own tools
/// ([`launch::Tool`]), which says nothing and ends with its terminal. `Some(exit code)` when the
/// process was started as the subcommand, `None` otherwise. `main` calls it before the
/// window-server check: the pane's own session runs it, it has no window and it must not open
/// one. The body is [`bt_shell_common::tool_hold::hold_main`].
pub fn tool_hold() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != bt_shell_common::tool_hold::SUBCOMMAND {
        return None;
    }
    Some(bt_shell_common::tool_hold::hold_main())
}

/// `bateri focus [--pid P] bateri://tab/<UUID>`: `Some(exit code)`
/// when the process was started as the subcommand, `None` otherwise. `main`
/// calls it before the window-server check — the outside process may ask from
/// any session and only the token line may reach standard output. The body
/// is [`focus::focus_main`]; here only the platform's input: the socket roots,
/// by **the same expression** the application's listener uses
/// (`app::masters`), or `--pid` would never find the instance.
pub fn focus() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != focus::SUBCOMMAND {
        return None;
    }
    let Some(argv) = args
        .map(|arg| arg.into_string().ok())
        .collect::<Option<Vec<String>>>()
    else {
        eprintln!("{}", focus::USAGE);
        return Some(focus::EXIT_USAGE);
    };
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let roots = ssh_route::socket_bases(child::home().as_deref(), uid);
    Some(focus::focus_main(
        &argv,
        &roots,
        &mut std::io::stdout().lock(),
    ))
}

/// The shell of the smoke and measurement runs. **Not** the user's `$SHELL`:
/// the result must not depend on the rc files.
///
/// It is a separate type because `run_seconds.is_some()` carried three
/// distinct meanings: pick the fixed shell, set the deadline, set the
/// watchdog. The workload choice concerns only the first; if not split, a
/// measurement run would lose either the deadline or the watchdog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    /// `make smoke`: one shot, then idle. The source of the `cells`/`glyphs`/
    /// `rules` counts and the guard of zero frames at idle — content frames
    /// are **upper-bounded** here (`app::IDLE_FRAME_LIMIT`), while the quiet
    /// at the end of the run is **lower-bounded** (`app::QUIET_FLOOR`).
    ///
    /// **Two tabs**, the only workload with a second: the first draws, then
    /// hides behind the measured one and must draw nothing while its recipe
    /// still prints (`back=`/`back_wakes=`, `app::AppDelegate::open_measured_tab`).
    Smoke,
    /// `BT_SCROLL_TEST`: output streaming for the whole run. The frame flow
    /// is the point of the work, there is no upper bound. One tab: the
    /// measurement's numbers do not move with the smoke run's second.
    Load,
}

impl Workload {
    /// The value of the `load=` token.
    ///
    /// The string lives **next to** the type, not at the call site: the token
    /// is a machine contract and the contract's text lives beside the
    /// definition. At the call site, when a third workload is added the reader
    /// rather than the compiler would have to remember the mapping.
    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Smoke => "smoke",
        }
    }
}

/// Timed run: `make smoke` and measurement. `None` → the user's own session.
///
/// The three fields are born **together** and sit under a single `Option`,
/// because all three depend on the duration: an unbounded load never ends, an
/// unbounded measurement is never reported (the report is in
/// `report_and_exit` and only the deadline reaches it). With separate
/// `Option`s the type would allow these impossible states and the cost would
/// surface as `unwrap_or(0)` and "unreachable branch" comments.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// `BT_RUN_SECONDS`: when it expires, the frame count is checked and the
    /// process exits (`make smoke`).
    pub seconds: u64,
    /// Which fixed shell.
    pub workload: Workload,
    /// `BT_FRAME_STATS`: if `Some`, measurement is on **and** the stamp was
    /// taken on the first line of `main()` (**not** at process start; both
    /// ends of the stamp are in [`bt_gpu::Stats::startup`]). With a `bool`,
    /// the stamp would have to be taken wherever the flag is read — in
    /// [`run`] or later, at the latest right before the first window's
    /// `Renderer::system_default()` — and the ordering's correctness would
    /// rest on a comment. The first renderer is now born with the first
    /// window, after the main loop has started; the stamp is still **before**
    /// it, so the most expensive part of startup (creating the GPU device and
    /// the pipelines) is inside the measurement.
    pub stats_since: Option<Instant>,
}

pub struct Options {
    pub run: Option<Run>,
}

/// Sets up the application and enters the main loop with
/// `NSApplication::run`. **It does not return:** the interactive session exits
/// only with Quit (Cmd-Q, `terminate:`) — the app stays open both when the
/// last window closes and when the shell exits (that window closes). The
/// `BT_RUN_SECONDS` path exits with `process::exit`; there, the shell's exit
/// (`child_exit` → `terminate:`) and the last window's closing also end the
/// process. `Ok(())` is seen only if AppKit's `run` ever returns.
///
/// **`Err` is not returned today.** The first window now sets up the renderer
/// (one renderer per window)
/// and by then we are inside the main loop: a setup error is printed in
/// `applicationDidFinishLaunching:` with the same line (`bateri: {error}`)
/// and the same exit code (1). The signature stays so as not to change the
/// call site of the bin crate.
///
/// Teardown work (PTY, settings write) goes not after this but into
/// `app::AppDelegate::shutdown`, **which both exit paths pass through** —
/// not into `applicationWillTerminate:`: the smoke deadline deliberately
/// does not go through it, and a step put there would be silently skipped on
/// that path.
pub fn run(opts: Options) -> Result<(), GpuError> {
    // audit: entry point; being called from outside the main thread is a programming error.
    let mtm = MainThreadMarker::new().expect("bt_shell_macos::run runs on the main thread");
    // Before the first page: what a page's code makes AppKit raise is caught where it leaves the
    // page's call ([`contain`]).
    bt_shell_common::native_view::contain_with(contain);
    // The startup stamp must be taken **before** the first renderer (first
    // window), and the type enforces it: `Options` carries an `Instant`, not
    // a flag.
    let skip_restore = app::shift_held_at_launch(&opts);
    // Before the first window: every pane is a few descriptors, and launchd's 256 is some forty
    // tabs (`open_files`).
    open_files::raise();
    // An interactive launch from Finder or the Dock writes nowhere: its lines go to a file
    // (`stderr_log`). A timed run's standard error is the gate's to read, and stays.
    if opts.run.is_none() {
        stderr_log::keep(
            child::home(),
            objc2_foundation::NSBundle::mainBundle()
                .bundleIdentifier()
                .map(|id| id.to_string()),
        );
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // `delegate` outlives `app.run()` in this scope: AppKit's and the
    // window's delegate properties are weak, this Retained is the owner.
    let delegate = app::AppDelegate::new(mtm, opts, skip_restore);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}

/// The watchdog's budget: `bt-core`'s teardown bound plus a fixed margin.
///
/// **It no longer derives from the run duration, and the reason is the
/// narrowing of scope.** The old measure was `run_seconds × 3`; that was
/// right when the watchdog was the only bound on *all* of teardown. Once
/// teardown was bounded by [`bt_core::SHUTDOWN_GRACE`], the watchdog's scope
/// narrowed to "**other** hangs on the teardown path" and none of those scale
/// with the run duration: the old measure gave a three-second smoke 9
/// seconds and a sixty-second measurement run **3 minutes**.
///
/// The number was **measured** (2026-09-12, debug, this machine, six runs):
/// **five** of the teardowns finished cleanly and stayed well under
/// `SHUTDOWN_GRACE` (the total exceeds the run duration by ~0.18 s and
/// startup is included in that margin); **one** hit the bound
/// (`teardown=abandoned`) and took exactly **+0.49 s**. So the measured
/// ceiling is `SHUTDOWN_GRACE` itself. The two-second margin is **five
/// times** that.
///
/// Ten measurement runs were made with the new budget and **none** fell to
/// the watchdog (no `exit 70`) — against the 6 seconds the old budget gave in
/// those runs.
///
/// What is lost if it is short: a healthy but slow teardown is cut with
/// `_exit(70)` and `make smoke` points at the wrong fault. What is lost if it
/// is long: a run that truly hangs waits that long — and this happens not in
/// front of a person but inside a gate.
const WATCHDOG_BUDGET: Duration = SHUTDOWN_GRACE.saturating_add(Duration::from_secs(2));

/// The last resort that cuts a hung teardown — **only on the
/// `BT_RUN_SECONDS` path** and set up when teardown begins
/// (`AppDelegate::shutdown`).
///
/// Teardown runs on the main thread and enters `Session::shutdown()` from
/// there. That call now **waits with a bound** (`bt-core`'s
/// `SHUTDOWN_GRACE`), so the hang the watchdog was born for — a child that
/// does not die or is stuck inside its exit — can no longer hold the main
/// thread, and the watchdog's scope has **narrowed**: it stays so that
/// *another* hang on the teardown path (a `Drop` that synchronously posts
/// work to the main queue, a change that breaks the lock order) does not make
/// the smoke run wait forever. That is why it is still a separate thread: the
/// thing it must cut is the main thread itself.
///
/// The bound's only exception is the teardown thread failing to be created
/// (OS thread limit). On that branch **there may be nothing to cut it
/// either** and this is not promised: on a machine where a thread cannot be
/// created, this watchdog's own thread cannot be created either, so
/// `Teardown::Unbounded` and having no watchdog meet in the same condition.
/// Both leave a line on stderr; no path stays silent.
///
/// Its budget now comes not from the run duration but from
/// [`WATCHDOG_BUDGET`], so it takes no argument: none of the things it cuts
/// scale with the run duration.
///
/// In interactive use there is **no** watchdog; the guarantee there is
/// `bt-core`'s bound, and the doc of `Session::shutdown` explains what it
/// closes and why the child being left behind persists.
pub(crate) fn watchdog() {
    // **Not** `thread::spawn`: it panics when a thread cannot be created, and
    // this function's call site is an ObjC callback
    // (`applicationWillTerminate:` / `runDeadline:`). A panic cannot cross the
    // `extern "C"` boundary, so the process **aborts**: neither the token line
    // is printed nor `_exit(70)` runs. Moreover this is exactly the scenario
    // (OS thread limit) in which `bt-core` chose to survive with
    // `Teardown::Unbounded` — and in that condition this thread cannot be
    // created either, so the watchdog **cannot cut**. The error is not
    // swallowed, it is reported: a teardown left without a watchdog must not
    // be silent.
    let spawned = std::thread::Builder::new()
        .name("watchdog".to_owned())
        .spawn(|| {
            std::thread::sleep(WATCHDOG_BUDGET);
            // NOT `eprintln!`: Rust's stderr is locked and the main thread may
            // be hung while holding that lock (`shutdown`'s own `eprintln!`,
            // `Retry::draw_failed`, a future logger). The watchdog exists
            // precisely to cut that; entering the same lock and waiting would
            // cancel itself. A fixed text, not even `format!` — `malloc` is a
            // lock too.
            //
            // Not `process::exit` either: it runs the atexit chain and the
            // stdio flush. 70 = EX_SOFTWARE; `make` shows this as "Error 70".
            //
            // SAFETY: `write` and `_exit` are async-signal-safe; neither takes
            // a lock and they end the process without running anything.
            const MESSAGE: &str = "bateri: teardown overran the watchdog budget, cutting\n";
            unsafe {
                libc::write(2, MESSAGE.as_ptr().cast(), MESSAGE.len());
                libc::_exit(70)
            };
        });
    if let Err(err) = spawned {
        eprintln!("bateri: watchdog thread not created ({err}), nothing cuts a hung teardown");
    }
}

#[cfg(test)]
mod subcommand_tests {
    use super::ssh_argv_of;
    use std::ffi::OsString;

    fn call(words: &[&str]) -> Option<i32> {
        ssh_argv_of(words.iter().map(OsString::from))
    }

    /// **The previous `ssh` function → this binary.** A shell started before an
    /// update asks `ssh-argv` on every `ssh`, in the forms the scripts made it
    /// (the flags optional, in this order: terminal bit, block, instance,
    /// folder) — and gets the answer that is a plain `ssh`: the subcommand is
    /// taken (`Some`, so `main` ends there and opens no window) with exit code
    /// zero, and it has no way to print a wrapped argv. Another subcommand's
    /// name is not taken.
    #[test]
    fn the_previous_functions_ssh_argv_calls_get_the_plain_ssh() {
        for words in [
            &[
                "ssh-argv",
                "--tty",
                "--block",
                "7",
                "--instance",
                "0a1b2c3d",
                "--cwd",
                "/srv/my app",
                "--",
                "-p",
                "2222",
                "prod",
            ][..],
            &[
                "ssh-argv",
                "--tty",
                "--block",
                "7",
                "--instance",
                "0a1b2c3d",
                "--",
                "prod",
            ],
            &["ssh-argv", "--tty", "--", "prod"],
            &["ssh-argv", "--", "prod", "uptime"],
            &["ssh-argv"],
            &["ssh-argv", "--cwd", "/srv", "--block", "7", "--", "prod"],
        ] {
            assert_eq!(call(words), Some(0), "{words:?}");
        }
        for words in [
            &[][..],
            &["ssh-fell-back", "--rc", "1", "--", "prod"],
            &["ssh-hold", "--", "prod"],
            &["focus"],
            &["tool-hold"],
            &["ssh"],
        ] {
            assert_eq!(call(words), None, "{words:?}");
        }
    }

    /// The subcommands that answer without a window are dispatched before the
    /// unknown-subcommand rule and the window-server check, or the previous
    /// function's `ssh` would start the GUI (or be refused with 64) from inside
    /// a shell.
    #[test]
    fn the_subcommands_are_dispatched_before_the_unknown_subcommand_rule() {
        let main = include_str!("../../bateri/src/main.rs");
        let rule = main.find("is_unknown_subcommand(&arg)").expect("the rule");
        for call in ["ssh_argv()", "ssh_fell_back()", "ssh_hold()", "tool_hold()"] {
            let at = main.find(call).unwrap_or_else(|| panic!("{call}"));
            assert!(at < rule, "{call} is dispatched before the rule");
        }
    }
}
