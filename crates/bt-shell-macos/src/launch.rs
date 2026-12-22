//! What a terminal pane is born with and what its close leaves: the start directory and first
//! input, its persistent identity, a replayed history ([`Launch`]), the line a pane says when it
//! does not come back whole ([`Note`]), and the handle its close returns ([`Closing`]).
//!
//! The pane's own vocabulary, apart from the windows and tabs that hold panes: whoever opens a
//! pane — bateri's tabs, or an application that embeds one — speaks it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bt_core::{
    CursorMotion, InitialInput, PaneUuid, ReduceMotion, Scrollbar, Settings, ShellIntegration,
    ShutdownHandle, SmoothScroll, Teardown,
};
use bt_gpu::{DOCK_ROWS, ScrollbarMode};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSScroller, NSScrollerStyle, NSWorkspace};

use crate::child;
use bt_shell_common::child::PaneRuns;

/// Who the application that opens a pane is, where bateri would say "bateri" —
/// given by whoever opens the pane, never guessed from the running program
/// (an application that embeds a pane is not bateri's executable, and a
/// guess would fail quietly).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The application's name where a pane names whose it is: a downloaded
    /// file's quarantine record, which Gatekeeper shows.
    pub app_name: String,
    /// The program the shell integration's `ssh` function runs through
    /// `BATERI_BIN` (`bateri ssh-hold`, which the running bateri answers; the
    /// previous function asked `ssh-argv` and `ssh-fell-back`, which a shell
    /// started before an update still does) — bateri's own executable. `None`:
    /// the wrapper's `ssh` runs plain `ssh`.
    pub helper: Option<PathBuf>,
    /// The shell integration's zsh scripts (bateri's `Resources/shell/zsh`).
    /// `None`: no integration — the pane is a plain terminal, without the
    /// dock and the command blocks.
    pub zsh_wrapper_dir: Option<PathBuf>,
    /// The same for fish (bateri's `Resources/shell/fish`, the directory that
    /// holds `vendor_conf.d` and what it reads, `dock.fish` among them). `None`: a fish pane gets
    /// no integration, as a zsh pane without [`Self::zsh_wrapper_dir`].
    pub fish_wrapper_dir: Option<PathBuf>,
    /// The same for bash (bateri's `Resources/shell/bash`, the directory that holds
    /// `bateri.bash`, the file `ENV` is pointed at, and what it reads). `None`: a bash pane gets
    /// no integration.
    pub bash_wrapper_dir: Option<PathBuf>,
}

impl Identity {
    /// The script directory of a shell kind.
    pub(crate) fn script_dir(&self, kind: child::ShellKind) -> Option<PathBuf> {
        match kind {
            child::ShellKind::Zsh => self.zsh_wrapper_dir.clone(),
            child::ShellKind::Fish => self.fish_wrapper_dir.clone(),
            child::ShellKind::Bash => self.bash_wrapper_dir.clone(),
        }
    }
}

/// What shell integration gives a new pane's shell: the environment the wrapper is read
/// through, the arguments the shell must be started with, and the dock rows the session is
/// born with. One value, because the three are one decision: a shell started with the
/// environment but without the arguments (or the reverse) reads nothing, and a dock reserved
/// for a shell that never draws it is not given back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Integration {
    /// Added to the child's environment. Empty: no integration, and then so is the rest.
    pub env: Vec<(String, String)>,
    /// Arguments after the shell's own name (bash's `--posix`; none for zsh and fish).
    pub shell_args: Vec<String>,
    /// The dock share reserved while the session is born ([`dock_rows_at_birth`]).
    pub dock_rows: u16,
}

/// Our own process's environment, as far as the wrappers hand it back to the user: variables
/// the terminal replaces to get the wrapper read, and the script restores.
///
/// **Eager**: these are our own process's variables, not entries open to the user's world, and
/// in the hermetic arm their values never reach the child anyway.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProcessEnv {
    /// `ZDOTDIR` (zsh).
    pub(crate) zdotdir: Option<OsString>,
    /// `XDG_DATA_DIRS` (fish).
    pub(crate) data_dirs: Option<OsString>,
    /// `ENV` (bash).
    pub(crate) env: Option<OsString>,
}

impl ProcessEnv {
    pub(crate) fn current() -> Self {
        Self {
            zdotdir: std::env::var_os("ZDOTDIR"),
            data_dirs: std::env::var_os("XDG_DATA_DIRS"),
            env: std::env::var_os("ENV"),
        }
    }
}

/// The wrapper's integration `wrapper` ([`integration_env`]) completed: the
/// helper beside it ([`with_helper`]) and the dock share it makes
/// ([`dock_rows_at_birth`]).
pub(crate) fn with_dock(
    identity: &Identity,
    setting: ShellIntegration,
    wrapper: Integration,
    instance: Option<&str>,
) -> Integration {
    let env = with_helper(wrapper.env, identity.helper.clone(), instance);
    let dock_rows = dock_rows_at_birth(&env, setting);
    Integration {
        env,
        shell_args: wrapper.shell_args,
        dock_rows,
    }
}

/// What a pane that runs `runs` has of the shell integration. `integration_of` is the decision for
/// a shell ([`integration_env`]), the user's with `None`. A program a command started (`bateri
/// split -- sh`) has none: it prints no mark, and a dock share is not given back
/// ([`Integration::dock_rows`]), so it would stay as an input line nothing writes to.
pub(crate) fn integration_for(
    runs: &PaneRuns,
    integration_of: impl FnOnce(Option<&Path>) -> Integration,
) -> Integration {
    match runs {
        PaneRuns::UserShell | PaneRuns::Shell(_) => integration_of(runs.shell()),
        PaneRuns::Program { .. } => Integration::default(),
    }
}

/// What a pane that runs `runs` says of its shell in its environment: `SHELL` is the shell a
/// command named alone (`bateri split -- zsh`), so a program in the pane that asks which shell it
/// is in finds the one the pane is, and not the user's login shell. The user's own shell and a
/// program leave it as it is.
pub(crate) fn shell_env(runs: &PaneRuns) -> Vec<(String, String)> {
    runs.shell()
        .and_then(Path::to_str)
        .map(|shell| vec![("SHELL".to_owned(), shell.to_owned())])
        .unwrap_or_default()
}

/// What shell integration adds to the child — nothing if not set up.
///
/// **The whole decision is here and pure**: which shell, which setting, where
/// the script is, whether the shell is new enough. Whoever opens a pane asks it
/// the same way; bateri's timed run never does (its gate is the application's).
///
/// `shell`, `script_dir` and `bash_version` are **closures**: in the session of a user who
/// says `"off"` none is ever consulted, `script_dir` is asked only for the kind of shell the
/// user runs, and `bash_version` — which starts a process — only for a bash whose script is
/// there to be used. `bash_version` answers for the shell at the path it is given
/// ([`child::bash_version`]); below [`child::BashVersion::MIN_INTEGRATION`] or without an
/// answer the bash is left as it is, **entirely**: no environment, no arguments, no dock share.
/// The share is reserved when the session is born and is not given back when the shell prints
/// no mark, so the version has to be known before the birth.
///
/// The return is a value, not an `Option`: the environment set up can be not one pair but
/// several and the caller chains it next to `locale_env()`.
pub(crate) fn integration_env(
    setting: ShellIntegration,
    completion_list: bool,
    shell: impl FnOnce() -> Option<PathBuf>,
    script_dir: impl FnOnce(child::ShellKind) -> Option<PathBuf>,
    bash_version: impl FnOnce(&Path) -> Option<child::BashVersion>,
    process: ProcessEnv,
) -> Integration {
    if !setting.installs_wrapper() {
        return Integration::default();
    }
    // A shell we do not recognize silently falls back: the terminal works as
    // today, only the marks do not arrive.
    let Some(shell) = shell() else {
        return Integration::default();
    };
    let Some(kind) = child::ShellKind::of(&shell) else {
        return Integration::default();
    };
    // A non-UTF-8 path is the same silent fallback: `SessionOptions.env`
    // wants a `String` and a session without integration is better than a
    // half-set-up one.
    let Some(dir) = script_dir(kind).and_then(|dir| dir.into_os_string().into_string().ok()) else {
        return Integration::default();
    };
    let (mut env, shell_args) = match kind {
        child::ShellKind::Zsh => (zsh_env(dir, process.zdotdir), Vec::new()),
        child::ShellKind::Fish => (fish_env(&dir, process.data_dirs), Vec::new()),
        child::ShellKind::Bash => {
            if !bash_version(&shell).is_some_and(child::BashVersion::integrates) {
                return Integration::default();
            }
            (bash_env(&dir, process.env), vec!["--posix".to_owned()])
        }
    };
    if env.is_empty() {
        return Integration::default();
    }
    // **Sent only where there is no dock** (the same shape as `BATERI_ZDOTDIR`
    // being conditional): in the default arm we add not a single byte to the
    // environment and the script's "no variable → the prompt is the terminal's" rule becomes the default's **only** record. If it were
    // written in two places, when one changed the other would silently age.
    //
    // The variable's name states the decision, not its result: the script
    // derives **three** things from it (should the prompt be reset, should the
    // mirror be set up, should the branch be printed) and all three are the
    // answer to "is there a dock in this session". The terminal gives the
    // decision, the shell is not asked (`ShellIntegration::wants_dock`). fish
    // and bash are no exception: their docks read the line from the grid, so
    // they need no mirror, only the script's prompt. A server's terminal gets the same decision
    // from the same predicate (`kablo::Backend::dock`, as `BATERI_DOCK=off` in its environment).
    if !setting.wants_dock() {
        env.push(("BATERI_DOCK".to_owned(), "off".to_owned()));
    }
    // `[shell] completion_list`, by the same rule: only the setting that differs from the
    // default is sent. The list does not depend on the dock, so neither does this.
    if !completion_list {
        env.push(("BATERI_COMPLETE".to_owned(), "off".to_owned()));
    }
    Integration {
        env,
        shell_args,
        dock_rows: 0,
    }
}

/// zsh's half of [`integration_env`]: `ZDOTDIR` points at the wrapper's
/// directory, with the user's own beside it.
fn zsh_env(dir: String, zdotdir: Option<OsString>) -> Vec<(String, String)> {
    // The user's original `ZDOTDIR`: the script will put it back. All three
    // arms say "the second pair should not go" but their reasons differ:
    let original = match zdotdir {
        // An empty value counts as undefined (`decide_locale`'s rule) —
        // "putting back" an empty `ZDOTDIR` would create a variable pointing
        // at `$HOME`.
        None => None,
        Some(value) if value.is_empty() => None,
        Some(value) => match value.into_string() {
            // **A self-pointing value** (found in code review): if the
            // `ZDOTDIR` in the environment already points at the script's
            // directory (set by hand or leaked), handing it back as "the
            // user's original value" makes the script reload its own
            // `.zshenv` and recurse to zsh's `FUNCNEST` limit; the session is
            // left without `ZDOTDIR`. The script has a layer for this too, this is the first layer.
            Ok(value) if value == dir => None,
            Ok(value) => Some(value),
            // **A non-UTF-8 value rejects the integration entirely** and this
            // arm is the reason it wants `var_os` instead of `var`
            // (found in code review): `var().ok()` dropped it to `None`,
            // i.e. it counted as "the user had no `ZDOTDIR`" and the script
            // **deleted** the variable at the end of the session — the user's
            // entire configuration would be lost without a diagnostic. Every
            // neighboring edge (a non-UTF-8 script path, an unrecognized
            // `$SHELL`) falls back by rejecting the integration; `decide_locale`
            // also deliberately separates "absent" from "unusable".
            Err(_) => return Vec::new(),
        },
    };
    let mut env = vec![("ZDOTDIR".to_owned(), dir)];
    if let Some(original) = original {
        env.push(("BATERI_ZDOTDIR".to_owned(), original));
    }
    env
}

/// bash's half of [`integration_env`]: `ENV` names the wrapper's file, which a bash started
/// with `--posix` reads (the only startup file an interactive shell reads in that mode), and the
/// user's own `ENV` travels beside it for the script to put back.
///
/// `dir` is the wrapper's directory; the file in it is `bateri.bash`. An empty `ENV` counts as
/// undefined, as an empty `ZDOTDIR` does. **A self-pointing value** is dropped for the reason
/// the zsh arm gives: handed back as "the user's original value" it would be this very file. A
/// non-UTF-8 value rejects the integration entirely (an empty return): the script would
/// otherwise delete a variable of the user's it never saw.
fn bash_env(dir: &str, user_env: Option<OsString>) -> Vec<(String, String)> {
    let file = Path::new(dir).join("bateri.bash");
    let Some(file) = file.to_str() else {
        return Vec::new();
    };
    let original = match user_env {
        None => None,
        Some(value) if value.is_empty() => None,
        Some(value) => match value.into_string() {
            Ok(value) if value == file => None,
            Ok(value) => Some(value),
            Err(_) => return Vec::new(),
        },
    };
    let mut env = vec![("ENV".to_owned(), file.to_owned())];
    if let Some(original) = original {
        env.push(("BATERI_ENV".to_owned(), original));
    }
    env
}

/// fish's half of [`integration_env`]: our directory goes first in
/// `XDG_DATA_DIRS`, where fish reads `vendor_conf.d` from, and the script takes
/// it out again.
///
/// `dir` is the wrapper's directory; the entry is its parent, the directory
/// that holds `fish/`. `BATERI_FISH_DIR` names the entry so the script can find
/// it in the list.
///
/// **An unset `XDG_DATA_DIRS` is not "just ours".** fish computes its
/// `vendor_conf.d`, `functions` and `completions` search paths from the
/// variable at startup, so a list holding only our directory would drop the
/// two the specification names as the default for an unset variable
/// (`/usr/local/share` and `/usr/share`) for the whole session. They are
/// written after ours instead, and `BATERI_XDG_UNSET` tells the script that
/// taking ours out means unsetting the variable again. An empty value counts as
/// unset, as an empty `ZDOTDIR` does.
fn fish_env(dir: &str, data_dirs: Option<OsString>) -> Vec<(String, String)> {
    // The list is `:`-separated, so an entry cannot hold one.
    let Some(entry) = child::fish_data_dir(Path::new(dir))
        .and_then(Path::to_str)
        .filter(|entry| !entry.contains(':'))
    else {
        return Vec::new();
    };
    let theirs = match data_dirs {
        None => None,
        Some(value) if value.is_empty() => None,
        // Rejecting is the neighboring arms' rule for an unusable value: a
        // list we could not hand back would be lost to the user's children.
        Some(value) => match value.into_string() {
            Ok(value) => Some(value),
            Err(_) => return Vec::new(),
        },
    };
    let mut env = vec![("BATERI_FISH_DIR".to_owned(), entry.to_owned())];
    match theirs {
        Some(theirs) => env.push(("XDG_DATA_DIRS".to_owned(), format!("{entry}:{theirs}"))),
        None => {
            env.push((
                "XDG_DATA_DIRS".to_owned(),
                format!("{entry}:/usr/local/share:/usr/share"),
            ));
            env.push(("BATERI_XDG_UNSET".to_owned(), "1".to_owned()));
        }
    }
    env
}

/// Adds `BATERI_BIN` to a session's shell integration: the path of the
/// helper program ([`Identity::helper`], bateri's own executable in bateri), which the wrapper's `ssh` function runs
/// (`bateri ssh-hold`, where the running bateri decides what the call is). Only where the wrapper is installed — an
/// empty `env` stays empty, so neither the timed run nor a shell without a script nor
/// `[shell] integration = "off"` gets it — and only a UTF-8 path
/// (`SessionOptions.env` wants a `String`; without it the function falls back
/// to plain `ssh`). With it, `BATERI_SSH_INSTANCE`: the masters' instance
/// directory name, which names the running bateri the pane was born under
/// (`ssh-hold` finds its socket there and nowhere else) — none without masters
/// (the timed run), and then `ssh` is a plain one.
pub(crate) fn with_helper(
    mut env: Vec<(String, String)>,
    bin: Option<PathBuf>,
    instance: Option<&str>,
) -> Vec<(String, String)> {
    if env.is_empty() {
        return env;
    }
    if let Some(bin) = bin.and_then(|bin| bin.into_os_string().into_string().ok()) {
        env.push(("BATERI_BIN".to_owned(), bin));
        if let Some(instance) = instance {
            env.push(("BATERI_SSH_INSTANCE".to_owned(), instance.to_owned()));
        }
    }
    env
}

/// The dock share to reserve while the session is born.
///
/// **All conditions are necessary and separate questions.** If `integration`
/// is empty the wrapper was never set up — hermetic run, `"off"`, an
/// unrecognized shell, a non-UTF-8 script path — i.e. there is no mirror to
/// fill the dock. `wants_dock` is **the user's choice**: at the `"blocks"`
/// tier the wrapper is set up (blocks and marks are its whole reason) but the
/// input line stays in the grid, i.e. no share is reserved. And a wrapper
/// that was told `BATERI_DOCK=off` ([`integration_env`]) draws no dock
/// whatever the setting says, so the share is not reserved for it either: the
/// two answers come from one decision, not two that could drift.
///
/// Deriving one from the other would bring back a closed defect:
/// **two prompts** on screen (the user's in the grid, the dock's
/// below) and a caret jumping between them.
pub(crate) fn dock_rows_at_birth(
    integration: &[(String, String)],
    setting: ShellIntegration,
) -> u16 {
    let told_off = integration
        .iter()
        .any(|(key, value)| key == "BATERI_DOCK" && value == "off");
    if integration.is_empty() || !setting.wants_dock() || told_off {
        0
    } else {
        DOCK_ROWS
    }
}

/// Three-valued `[motion] reduce_motion` + the system's answer → a single
/// `bool`.
///
/// **The combination is here because this is the layer that sees the system:**
/// `bt-gpu` does not see AppKit (the layer rule) and `bt-core`'s settings
/// model is already the counterpart of a file, not of an accessibility
/// setting. A **resolved** `bool` descends below (the `Renderer::set_font`
/// precedent). `system` is a **closure**, not a `bool`: in the session of a
/// user who says `"on"`/`"off"` the system is never consulted.
pub(crate) fn reduce_motion(setting: ReduceMotion, system: impl FnOnce() -> bool) -> bool {
    match setting {
        ReduceMotion::On => true,
        ReduceMotion::Off => false,
        ReduceMotion::System => system(),
    }
}

/// The system's Reduce Motion (System Settings ▸ Accessibility ▸ Display).
pub(crate) fn system_reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// `[terminal] scrollbar` + the system's scroll bar preference → the bar's
/// one resolved form ([`ScrollbarMode`]). `overlay` is a **closure** — "Show
/// scroll bars" in System Settings ([`overlay_scrollers`]): macOS already
/// resolves "Automatically based on mouse or trackpad" for the devices
/// attached, so no device detection is written here. Overlay scrollers are
/// the self-hiding form (`Auto`), legacy ones the permanent one (`Always`).
pub(crate) fn scrollbar(setting: Scrollbar, overlay: impl FnOnce() -> bool) -> ScrollbarMode {
    match setting {
        Scrollbar::Auto => ScrollbarMode::Auto,
        Scrollbar::Always => ScrollbarMode::Always,
        Scrollbar::Never => ScrollbarMode::Never,
        Scrollbar::System if overlay() => ScrollbarMode::Auto,
        Scrollbar::System => ScrollbarMode::Always,
    }
}

/// Whether the system shows overlay scrollers (`NSScroller.preferredScrollerStyle`).
pub(crate) fn overlay_scrollers(mtm: MainThreadMarker) -> bool {
    NSScroller::preferredScrollerStyle(mtm) == NSScrollerStyle::Overlay
}

/// `[motion] smooth_scroll` + Reduce Motion + `cursor_motion` → a single
/// `bool`: does the wheel go smooth.
///
/// If any of the three turns motion off, line stepping — scrolling does not
/// *add* animation for one who turned motion off (the same as
/// `cursor_motion = "snap"`'s relation to Reduce Motion). Quantization is
/// **at the source**, not in `bt-gpu`'s `Motion`: the `false` arm stays as
/// today's line path. `reduce` is [`reduce_motion`]'s resolved answer.
pub(crate) fn smooth_scroll(settings: &Settings, reduce: bool) -> bool {
    settings.smooth_scroll == SmoothScroll::On
        && !reduce
        && settings.cursor_motion != CursorMotion::Snap
}

/// A pane's closing that has begun (`TerminalPane::begin_close`), and so a
/// tab's and a window's, made of their panes'.
pub(crate) enum Closing {
    /// This call started it; the handle knows the result.
    Started(ShutdownHandle),
    /// The closing had begun before (like ⌘Q while the window is closing):
    /// nothing to wait for, the first call knew the real result.
    AlreadyDone,
}

impl Closing {
    /// Waits until `deadline` at the latest ([`ShutdownHandle::wait_until`]).
    pub(crate) fn wait_until(self, deadline: Instant) -> Teardown {
        match self {
            Self::Started(handle) => handle.wait_until(deadline),
            Self::AlreadyDone => Teardown::AlreadyDone,
        }
    }
}

/// The new shell's birth information — the two decisions the birth package
/// (`PaneLaunch::launch`) takes from the caller (`AppDelegate::open_window`).
pub(crate) struct Launch {
    /// Start directory (the active tab's directory, else home).
    pub(crate) working_directory: Option<PathBuf>,
    /// The shell's first input and whether it runs: ⌘T in a
    /// remote tab runs it, a restored remote pane leaves it ready;
    /// `None` → an ordinary local shell.
    pub(crate) initial_input: Option<InitialInput>,
    /// The pane's persistent identity; `None` → a new one. A restored
    /// pane keeps its saved one, so `bateri://tab/<id>` and
    /// `TERM_SESSION_ID` survive the quit.
    pub(crate) uuid: Option<PaneUuid>,
    /// A previous session's scrollback, replayed before the shell starts
    /// (`SessionOptions::replay`); `None` → an empty grid.
    pub(crate) replay: Option<Vec<u8>>,
    /// Variables the opener adds to the shell's environment. The locale's and
    /// the shell integration's own win over them on a clash, and `TERM` and
    /// the identity family are never overridden (`Session::spawn`).
    pub(crate) env: Vec<(String, String)>,
    /// A terminal a server keeps that the pane's first program shows instead of a shell
    /// starting first ([`Held`]); `None` → the shell is the first program.
    pub(crate) held: Option<Held>,
    /// What the pane runs ([`PaneRuns`]).
    pub(crate) runs: PaneRuns,
    /// The program the pane was opened for, run in place of a shell ([`ProgramStart`]); `None` →
    /// the pane's first program is a shell, or the pipe to a terminal.
    pub(crate) program: Option<ProgramStart>,
    /// What bateri made the pane for, when it is one of bateri's own tools and no terminal of the
    /// person's ([`Tool`]); `None` → an ordinary pane.
    pub(crate) tool: Option<Tool>,
}

/// A pane that is one of bateri's own tools. It has a process, as every pane has, but the process
/// is `bateri tool-hold` and says nothing: the pane's face is a page bateri draws. A tool is
/// the application's and not the person's work, so it is not a pane of the person's terminals in
/// any way that matters later: it is not kept in kablo, it is not saved with the layout and it
/// does not come back, and closing it asks nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    /// The page inspector of the pane with this id: it shows the page that pane draws.
    Inspector { target: u64 },
}

/// A ⌘-click on a file or a folder, which the program the person chose opens in a floating pane
/// ([`bt_shell_common::open_with`]): what the pane that was clicked asks its owner for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenProgram {
    /// The program's name.
    pub(crate) name: String,
    /// What it is asked to open.
    pub(crate) target: OpenTarget,
    /// Whether the thing is on the server the pane shows a terminal of, and not on this Mac.
    pub(crate) server: bool,
}

/// What a program is started to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    /// A file or a folder.
    Path {
        /// Whether the path is a file or a folder.
        thing: bt_shell_common::open_with::Thing,
        /// The absolute path, as the check found it: this Mac's, or the server's.
        path: String,
        /// The line the click named (`path:12`), when it did.
        line: Option<u32>,
    },
    /// A web address ([`bt_shell_common::links::is_web_address`] says it is one).
    Address(String),
}

/// The program a pane was opened for — the file or folder a ⌘-click opened — and what it runs
/// with. Born with the pane and kept by it: nothing of it is written to the session's layout or
/// sent to a holder, and a restored pane is a shell ([`PaneRuns::Program`]).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProgramStart {
    /// The words, the program first ([`bt_shell_common::open_with`]).
    pub(crate) argv: Vec<String>,
    /// The folder it starts in on the machine it runs on, when that is a server: this Mac's is
    /// the pane's [`Launch::working_directory`].
    pub(crate) directory: Option<String>,
    /// The environment the person's shell has on the machine the program runs on, added to the
    /// program's own ([`bt_shell_common::child::login_env`]): started in a shell's place, the
    /// program reads no startup file. Empty when the shell was not asked or gave no answer.
    pub(crate) env: Vec<(String, String)>,
    /// What the header over the pane says of it while it is on its way ([`Opens`]).
    pub(crate) opens: Opens,
}

/// What a pane opened for a program says in its header before the program has shown anything
/// ([`crate::program_wait`]): the words the program's own view will stand under, known from the
/// click — so the header names the program from the pane's first moment and keeps its name
/// where it is when the view comes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Opens {
    /// The server the program runs on, as the pane it was clicked in calls it; `None` on this
    /// computer.
    pub(crate) place: Option<String>,
    /// The program's name.
    pub(crate) program: String,
    /// The name of the file or the folder: the last part of its path.
    pub(crate) what: String,
}

impl Opens {
    /// The words for `program` opening the web address `url` on `place`: the address's host (and
    /// its port), which is what a person knows a site by.
    pub(crate) fn of_address(place: Option<String>, program: &str, url: &str) -> Self {
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        Self {
            place,
            program: program.to_owned(),
            what: host.to_owned(),
        }
    }

    /// The words for `program` opening `path` on `place`. A path that ends in `/` (a folder
    /// written so, the root) is named by its last part that is one, and the root by itself.
    pub(crate) fn of(place: Option<String>, program: &str, path: &str) -> Self {
        let what = path
            .rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or(path)
            .to_owned();
        Self {
            place,
            program: program.to_owned(),
            what,
        }
    }
}

/// Printed without the environment: its values are the person's, secrets among them, and a
/// record that ends up in a message says how many variables it has and no more.
impl std::fmt::Debug for ProgramStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgramStart")
            .field("argv", &self.argv)
            .field("directory", &self.directory)
            .field("env", &self.env.len())
            .field("opens", &self.opens)
            .finish()
    }
}

/// A pane whose **first program** is the pipe to a terminal a server keeps
/// (`bateri ssh-hold --first`), opened on the same server as the pane it grows from. The
/// `ssh` line is not typed into a shell that is there first: the program is the `ssh` and
/// the shell follows it when the terminal ends, as it follows a typed one — so nothing is
/// written to a shell, the server's login is the one the source pane has, and the pane
/// reads its remote session from the program's own marks ([`bt_core::first_command_begun`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    /// The `ssh` arguments of the terminal to open, as the source pane's session had them
    /// (the program's name left out).
    pub(crate) args: Vec<String>,
    /// A terminal the server **already keeps** that the pane shows again — a restored pane
    /// ([`restored_launch`](crate::app)): the pipe asks for it by name instead of making
    /// one, and the arguments are only what its command line says of the server (the pane
    /// reads its remote session from it). `None`: a terminal to make.
    pub(crate) resume: Option<Resume>,
    /// The pane is the terminal's and no more: it closes when the terminal ends instead of
    /// handing over to a shell (`ssh-hold --close-at-end`). A pane a program on a server asked
    /// for, whose program is the point of it; a pane that was asked to stay (`--keep-open`)
    /// and every pane the user opened leave the shell. The pane keeps it for session restore,
    /// which starts the pipe again with it.
    pub(crate) close_at_end: bool,
    /// Who asked for the pane, in the words its tab's card says them ("Claude (t4)"): a pane a
    /// program on a server asked for. Kept by the pane for its card and session restore; never
    /// on the pipe's command line, which only says what the pipe does.
    pub(crate) opener: Option<String>,
}

/// A terminal a server keeps that a pane's pipe shows again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resume {
    /// The server's account.
    pub(crate) account: String,
    /// The terminal's name on the server.
    pub(crate) terminal: String,
}

/// The program a [`Held`] pane starts: bateri's own executable (`BATERI_BIN` of the
/// integration's environment, which also names the instance the program finds bateri by)
/// running `ssh-hold --first`, with the arguments the shell it hands over to is started
/// with. `None` without the integration: the program would find nobody, and a pane that
/// does not have the wrapper has no `ssh` that is kept anywhere.
pub(crate) fn held_command(
    held: &Held,
    environment: &[(String, String)],
    shell_args: &[String],
) -> Option<(String, Vec<String>)> {
    let value = |key: &str| {
        environment
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    value("BATERI_SSH_INSTANCE")?;
    let program = value("BATERI_BIN")?;
    let mut args = vec![
        bt_shell_common::hold::SUBCOMMAND.to_owned(),
        "--first".to_owned(),
    ];
    for arg in shell_args {
        args.push("--shell-arg".to_owned());
        args.push(arg.clone());
    }
    if let Some(resume) = &held.resume {
        args.extend([
            "--terminal".to_owned(),
            resume.terminal.clone(),
            "--account".to_owned(),
            resume.account.clone(),
        ]);
    }
    if held.close_at_end {
        args.push("--close-at-end".to_owned());
    }
    args.push("--".to_owned());
    args.extend(held.args.iter().cloned());
    Some((program, args))
}

/// The dim line a pane says when it does not come back whole — no pane
/// comes back as a half screen, or as a new shell, without saying so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// The terminal that ran here on a server is no longer kept: it was ended with the
    /// bateri that showed it (`keep_running = "update"` after a crash), or the record
    /// of it is gone.
    Server,
}

impl Note {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Note::Server => {
                "bateri: the terminal that ran here on the server is no longer kept; this is a new shell"
            }
        }
    }

    /// The note as a line of its own: dim, and the pen reset after it.
    pub(crate) fn line(self) -> Vec<u8> {
        let mut line = b"\x1b[0m\x1b[2m".to_vec();
        line.extend_from_slice(self.text().as_bytes());
        line.extend_from_slice(b"\x1b[0m\r\n");
        line
    }
}

/// `history` (if any) with `note` under it, on a line of its own: the
/// replay of a pane that fell back to a new shell.
pub(crate) fn fallen_back(history: Option<Vec<u8>>, note: Note) -> Vec<u8> {
    let mut replay = history.unwrap_or_default();
    if !replay.is_empty() && !replay.ends_with(b"\n") {
        replay.extend_from_slice(b"\r\n");
    }
    replay.extend_from_slice(&note.line());
    replay
}

#[cfg(test)]
mod tests {
    /// What a pane opened for a program says before the program does: the program, and the
    /// file or the folder by its own name — the last part of the path that is one, whatever
    /// the path ends in — with the server when there is one.
    #[test]
    fn a_waiting_pane_names_the_program_and_what_it_opens_by_its_own_name() {
        let opens = super::Opens::of(None, "textpen", "/home/u/notes/message.txt");
        assert_eq!(
            (
                opens.place.as_deref(),
                opens.program.as_str(),
                opens.what.as_str()
            ),
            (None, "textpen", "message.txt")
        );
        let opens = super::Opens::of(Some("rasp".to_owned()), "textpen", "/home/u/Projects/");
        assert_eq!(
            (opens.place.as_deref(), opens.what.as_str()),
            (Some("rasp"), "Projects")
        );
        // The root has no part to be named by: it is named as it is written.
        assert_eq!(super::Opens::of(None, "textpen", "/").what, "/");
    }

    /// A pane opened for a web address names the site by its host, not by the last part of the
    /// address: a person knows `localhost:8790`, not `index.html?x=1`.
    #[test]
    fn a_waiting_pane_names_a_web_address_by_its_host() {
        for (url, what) in [
            ("http://localhost:8790", "localhost:8790"),
            ("https://example.com/a/b?c=d#e", "example.com"),
            ("https://user:pw@example.com:8443/x", "example.com:8443"),
            ("https://example.com?x=1", "example.com"),
        ] {
            let opens = super::Opens::of_address(None, "browserpen", url);
            assert_eq!(opens.what, what, "{url}");
            assert_eq!(opens.program, "browserpen");
        }
        let opens = super::Opens::of_address(Some("rasp".to_owned()), "browserpen", "http://a/");
        assert_eq!(opens.place.as_deref(), Some("rasp"));
    }

    /// The dock of `-- zsh` and of no `-- sh`: a shell is asked the one decision there is, by its
    /// path, and a program is not asked at all.
    #[test]
    fn what_a_pane_runs_decides_its_integration_and_a_program_has_none() {
        let shell = super::Integration {
            env: vec![("ZDOTDIR".to_owned(), "/w".to_owned())],
            shell_args: vec!["--posix".to_owned()],
            dock_rows: 3,
        };
        let asked = |runs: &super::PaneRuns| {
            let mut got = None;
            let integration = super::integration_for(runs, |path| {
                got = Some(path.map(std::path::Path::to_path_buf));
                shell.clone()
            });
            (integration, got)
        };
        assert_eq!(
            asked(&super::PaneRuns::UserShell),
            (shell.clone(), Some(None))
        );
        let fish = std::path::PathBuf::from("/opt/bin/fish");
        assert_eq!(
            asked(&super::PaneRuns::Shell(fish.clone())),
            (shell.clone(), Some(Some(fish)))
        );
        for keep_open in [false, true] {
            assert_eq!(
                asked(&super::PaneRuns::Program { keep_open }),
                (super::Integration::default(), None)
            );
        }
    }

    #[test]
    fn a_pane_that_runs_a_named_shell_says_so_in_its_environment_and_no_other_does() {
        let fish = std::path::PathBuf::from("/opt/bin/fish");
        assert_eq!(
            super::shell_env(&super::PaneRuns::Shell(fish)),
            [("SHELL".to_owned(), "/opt/bin/fish".to_owned())]
        );
        assert!(super::shell_env(&super::PaneRuns::UserShell).is_empty());
        for keep_open in [false, true] {
            assert!(super::shell_env(&super::PaneRuns::Program { keep_open }).is_empty());
        }
    }

    #[test]
    fn a_held_pane_starts_the_pipe_with_the_shell_it_hands_over_to() {
        let environment = vec![
            ("ZDOTDIR".to_owned(), "/w".to_owned()),
            ("BATERI_BIN".to_owned(), "/Applications/bateri".to_owned()),
            ("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()),
        ];
        let held = super::Held {
            args: vec!["-p".to_owned(), "2222".to_owned(), "--first".to_owned()],
            close_at_end: false,
            resume: None,
            opener: None,
        };
        assert_eq!(
            super::held_command(&held, &environment, &["--posix".to_owned()]),
            Some((
                "/Applications/bateri".to_owned(),
                [
                    "ssh-hold",
                    "--first",
                    "--shell-arg",
                    "--posix",
                    "--",
                    "-p",
                    "2222",
                    "--first"
                ]
                .map(str::to_owned)
                .to_vec()
            )),
            "the arguments of `ssh` follow the `--`, whatever they look like"
        );
        // Without the binary or the instance the pipe would find nobody.
        assert_eq!(super::held_command(&held, &environment[..1], &[]), None);
        assert_eq!(super::held_command(&held, &environment[..2], &[]), None);
        assert_eq!(super::held_command(&held, &[], &[]), None);
    }

    /// A pane a program on a server asked for closes with its terminal: the flag is on the
    /// command line before the `--`, and only then. Who asked is the pane's, not the pipe's.
    #[test]
    fn a_pane_that_closes_with_its_terminal_says_so_to_the_pipe() {
        let environment = vec![
            ("BATERI_BIN".to_owned(), "/Applications/bateri".to_owned()),
            ("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()),
        ];
        let held = super::Held {
            args: vec!["rasp".to_owned()],
            resume: Some(super::Resume {
                account: "ada@rasp:22".to_owned(),
                terminal: "t9".to_owned(),
            }),
            close_at_end: true,
            opener: Some("Claude (t4)".to_owned()),
        };
        let (_, args) = super::held_command(&held, &environment, &[]).expect("a command");
        assert_eq!(
            args,
            [
                "ssh-hold",
                "--first",
                "--terminal",
                "t9",
                "--account",
                "ada@rasp:22",
                "--close-at-end",
                "--",
                "rasp"
            ]
        );
        let stays = super::Held {
            close_at_end: false,
            ..held
        };
        let (_, args) = super::held_command(&stays, &environment, &[]).expect("a command");
        assert!(!args.iter().any(|arg| arg == "--close-at-end"));
    }

    /// A restored pane's pipe asks for the terminal it showed by name, and the arguments after
    /// the `--` are only what its command line says of the server (the pane's remote session is
    /// read from it): the account has a space in it, and stays one argument.
    #[test]
    fn a_restored_pane_asks_for_its_terminal_by_name() {
        let environment = vec![
            ("BATERI_BIN".to_owned(), "/Applications/bateri".to_owned()),
            ("BATERI_SSH_INSTANCE".to_owned(), "0a1b2c3d".to_owned()),
        ];
        let held = super::Held {
            args: vec!["-p".to_owned(), "2222".to_owned(), "ada@prod".to_owned()],
            close_at_end: false,
            resume: Some(super::Resume {
                account: "ada@prod:2222 via jump:22".to_owned(),
                terminal: "b-0123".to_owned(),
            }),
            opener: None,
        };
        let (program, args) = super::held_command(&held, &environment, &[]).expect("a command");
        assert_eq!(program, "/Applications/bateri");
        assert_eq!(
            args,
            [
                "ssh-hold",
                "--first",
                "--terminal",
                "b-0123",
                "--account",
                "ada@prod:2222 via jump:22",
                "--",
                "-p",
                "2222",
                "ada@prod"
            ]
        );
    }

    use super::{Note, fallen_back};

    /// The fallback's note sits on a line of its own under the history,
    /// dim, and resets what the history left on.
    #[test]
    fn the_fallback_note_has_a_line_of_its_own() {
        let kind = Note::Server;
        let note = format!("\x1b[0m\x1b[2m{}\x1b[0m\r\n", kind.text());
        assert_eq!(kind.line(), note.as_bytes());
        assert_eq!(fallen_back(None, kind), note.as_bytes());
        assert_eq!(fallen_back(Some(Vec::new()), kind), note.as_bytes());
        assert_eq!(
            fallen_back(Some(b"$ ls\r\n".to_vec()), kind),
            [&b"$ ls\r\n"[..], note.as_bytes()].concat()
        );
        assert_eq!(
            fallen_back(Some(b"\x1b[1m$ half".to_vec()), kind),
            [&b"\x1b[1m$ half\r\n"[..], note.as_bytes()].concat()
        );
    }
}
