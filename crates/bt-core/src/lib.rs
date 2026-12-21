//! bt-core — the platformless core of the terminal model.
//!
//! The VT state machine, grid, scrollback, PTY and reader thread live here;
//! `alacritty_terminal` is **encapsulated**: no alacritty type appears in the
//! `pub` API, the outside sees only `Session`, `Cell`, `UnderlineStyle`, `Cursor`, `Block`,
//! `Blocks`,
//! `SelectionPoint`, `Pointer`, `SelectKind`, `CellHalf`, `Arrow`, `FunctionKey`, `TextKey`,
//! `Wheel`, `ScrollIntent`,
//! search's `SearchQuery`, `SearchStatus`, `SearchRun`, `SearchRuns`,
//! the scroll bar's `ScrollPosition`, `TrackMark`, `TrackBlock`, `TrackMarks`,
//! the block marks' `BlockHandle`, `BlockInfo` and `BlockReport`,
//! `ScrollGlide`, `LinearRgba`, `Theme`,
//! `ShellState`, `ShellPhase`, the mirror's `DockState`, `DockStatus`, `DockFault`,
//! `Highlight`, `HighlightStyle`, `HighlightColor`, the context line's
//! `DockContext`, the dock surface's `Dock`, the typing animations'
//! `DockEdit`, `EditCells` and the text's column (`DOCK_TEXT_COL`),
//! `Wake` and the settings model's `Settings`, `SettingsEdit`, `Parsed`, `Diagnostic`,
//! `CursorMotion`, `ReduceMotion`, `SmoothScroll`, `ScrollBounce`, `ConfirmClose`, `RestoreWindows`,
//! `KeepRunning`, `Scrollbar` and the tables
//! of valid values (`NAMES`, `*_RANGE`) (the full list is the `pub use` block
//! below) and, in `pencere`, a pane's desk for the view
//! protocol — the types of the protocol crate it hands the shell. `Osc52` is the counterpart of
//! alacritty's type of the same name, not that type itself. The move to our
//! own grid (00X) is done behind this boundary and does not know the renderer.
//! `toml_edit` likewise stays inside: there is no TOML type on the `pub`
//! surface of the settings model and the theme file; the theme's colors are
//! `0xRRGGBB`, not alacritty's `Rgb`.
//!
//! What the boundary carries is a **decision**, not pixels (the one exception
//! is a kitty graphics image, whose RGBA pixels are the thing itself and cross
//! as `Picture`s): `Cursor` gives the
//! cursor's position and the color of the text left under its block ("the text
//! under the cursor must stay readable" is a terminal semantic), and the
//! drawing side knows which pixels will take that color — **the decision is
//! here, the painting is there**. The criterion for the split is the cell's
//! divisibility: when the cursor block is between two cells the boundary
//! passes through the middle of a cell and a cell decision made here cannot
//! see it. The command block (`Block`) is the second example of the same rule:
//! line spacing and color cross the boundary, the exit code does not — a
//! branch in the renderer that recognizes escape sequences or exit codes is in
//! the wrong place.
//!
//! Contract: this crate sees no macOS-specific library — no `objc2*`,
//! `core-text`, `metal` — and stays buildable on Linux; the Vulkan gate is
//! //! built on top of this separation. The Unix PTY and the POSIX calls it
//! brings (`libc`, `rustix`: the PTY, shared memory objects, opening a file
//! without blocking) are allowed and do not close that gate.
//!
//! The audit is `make audit` (`Makefile`, runs in every `make check`) and is a
//! proxy at the dependency level; the real gate is building with
//! `--target x86_64-unknown-linux-gnu`, closed until `rustup` arrives.

mod block_index;
mod cluster;
mod color;
mod commands;
mod complete;
mod compose;
mod dock;
mod flow;
mod graphics;
mod grid_input;
mod handler;
mod history;
mod identity;
mod input;
mod link;
mod notify;
mod ordinary;
pub mod pencere;
mod picture;
mod png_out;
mod pointer;
mod program_status;
mod reader;
mod reset;
mod search;
mod session;
mod settings;
mod shell;
mod skim;
mod snapshot;
mod theme;
mod wake;

pub use cluster::{ClusterId, Clusters};
pub use color::{LinearRgba, Theme, contrast_ratio};
pub use commands::{CommandId, CommandPhase, CommandState};
pub use complete::{
    Completion, CompletionAnswer, CompletionGroup, CompletionKind, CompletionRequest, Completions,
};
pub use dock::{
    Dock, DockBudget, DockButton, DockCaret, DockCols, DockEdit, EDIT_MAX, EditCells,
    FooterControl, FooterHit, PORTS_GLYPHS, PROGRAM_GLYPHS, STATS_GLYPHS, STATS_THRESHOLDS,
    StatsLevel, StatsMetric, StatsThreshold, TEXT_COL as DOCK_TEXT_COL, UPLOAD_GLYPHS, footer_hit,
    footer_span, footer_spans, footer_trailing,
};
pub use flow::{BACKLOG_LIMIT, BACKLOG_LOW, Flow, INBOX_LIMIT, INBOX_LOW};
pub use graphics::{Dirty, Edits, Picture, PictureLayer, Pictures};
pub use history::{CommandRecord, MEMORY_LIMIT as COMMAND_MEMORY_LIMIT, RecordState};
pub use identity::{LC_TERMINAL, PaneUuid, TERM_PROGRAM, TERM_PROGRAM_VERSION, pane_env};
pub use input::{
    Arrow, FunctionKey, KeyEvent, KeyInput, KeyPhase, KeySide, Keycap, Keypad, MouseButton,
    MouseModifiers, TextKey,
};
pub use notify::Notification;
pub use ordinary::{Ended, Ordinary};
pub use picture::pictured;
pub use png_out::encode_png;
pub use pointer::PointerShape;
pub use program_status::{ProgramActivity, ProgramReport, State as ProgramState};
pub use reset::keeping_history as reset_keeping_history;
pub use reset::modes_only as reset_modes;
pub use search::{
    SearchCover, SearchDirection, SearchQuery, SearchReport, SearchRun, SearchRuns, SearchStatus,
    escape as escape_search,
};
pub use session::{
    Activity, Block, BlockHandle, BlockInfo, BlockReport, Blocks, Cell, CellHalf, ChildLaunch,
    ChildPid, Click, Cursor, DirtyFlag, DockKey, InitialInput, LEAD_CHARS, Leads, LinkHit,
    LinkHover, LinkKind, LinkPoint, LinkSpan, LinkStamp, Osc52, PathCandidate, Pointer, PtyOps,
    PtySize, SHUTDOWN_GRACE, ScrollGlide, ScrollIntent, ScrollPosition, SelectKind, SelectionPoint,
    SelectionRun, SelectionRuns, Session, SessionOptions, ShutdownHandle, Silence, Stream,
    StreamExit, Teardown, TerminalOptions, TrackBlock, TrackMark, TrackMarks, TtyReading,
    UnderlineStyle, Wheel, load_shell, smoke_shell,
};
pub use settings::{
    CURSOR_BLINK_INTERVAL, CURSOR_BLINK_RANGE, CURSOR_GLOW, CURSOR_GLOW_RANGE, CURSOR_RADIUS,
    CURSOR_RADIUS_RANGE, CaretShape, CaretStyle, Changes, Chord, CommandLevel, ConfirmClose,
    ContentEdge, CursorBlink, CursorMotion, Diagnostic, DockArrival, DownloadConflict, Erase,
    FontOptions, HOTKEY_DEFAULT_NAME, HOTKEY_SIZE_RANGE, HostMark, HostRule, HotkeyPosition,
    HotkeyScreen, HotkeySpaces, HotkeyWindowSettings, IconColors, KeepRunning, Key, KeyEntry,
    Keypress, LETTER_SPACING_RANGE, LINE_HEIGHT_RANGE, MAX_LETTER_SPACING, MAX_LINE_HEIGHT,
    MAX_SHORTCUTS, MIN_SPACING, MINIMUM_CONTRAST, MINIMUM_CONTRAST_RANGE, MarkSubject,
    MinimizedPanes, Modifier, Mods, NamedKey, Parsed, PlainKey, PlainValue, ReduceMotion,
    RemoteFiles, RemoteIntegration, RemoteStatsMode, RemoteStatsSettings, RestoreWindows,
    SCROLLBACK_MAX, STATS_INTERVAL_RANGE, SYSTEM_THEME, ScrollBounce, Scrollbar, Settings,
    SettingsEdit, ShellIntegration, Shortcut, ShortcutError, SmoothScroll, SplitStyle, TabDetails,
    TabPosition, TabRunning, UnfocusedCaret, app_source_address, bare_host, expand_home, host_mark,
    plain_key, plain_keys,
};
pub use shell::{
    ButtonState, DockContext, DockEnvironment, DockFault, DockState, DockStatus,
    EnvironmentRequest, FIRST_BLOCK, FooterPort, Highlight, HighlightColor, HighlightStyle,
    PaneTitle, ProgramBar, ProgramTone, Reconnect, RemoteKind, RemoteLink, RemoteSetupFault,
    RemoteStats, RemoteTarget, STATS_HISTORY, ShellEnvironment, ShellPhase, ShellState, StatsForm,
    Transfer, TransferAction, TransferControls, TransferKind, TransferTone, TtyModes,
    counter_period, decode_percent, finished_counter, first_command_begun, first_command_ended,
    next_tick, running_counter, tilde,
};
pub use wake::Wake;

/// The cell is fixed-size and the size is pinned here: **alacritty's** cell
/// (not our [`Cell`] — that one is a frame output, this one is a grid record) =
/// `c` 4 + `fg` 4 + `bg` 4 + `flags` 2 + padding + `Option<Arc<CellExtra>>` 8
/// = 24 bytes.
/// Sparse data (grapheme cluster, underline color, hyperlink) is already in a
/// side table — `CellExtra`. This number is what grows a 10,000-line
/// scrollback per tab.
///
/// Honestly on scope: the measured type is not ours, and this assert blocks no
/// move in this repo — it is a **version canary**: if `cargo update` silently
/// changes the per-cell memory, it breaks the build and hands the decision to a
/// human. When our own cell arrives (00X) the assert moves to it.
const _: () = assert!(size_of::<alacritty_terminal::term::cell::Cell>() == 24);
