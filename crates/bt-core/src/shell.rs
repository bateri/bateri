//! The OSC marks the shell prints, the session state they hold, the **command
//! block ledger** and **ZLE's display mirror**.
//!
//! The scanner has **three OSC arms** and all three are fed from the same byte
//! stream: [`MARK_OSC`] carries the session's phase and block identities,
//! [`DOCK_OSC`] the line editor's (ZLE's) current display, [`CWD_OSC`] the working
//! directory. All three sit in one state machine, because the stream is one:
//! separate scanners would frame the same sequence three times and the framing
//! rule (the three points below) would exist in three copies.
//!
//! **The fourth arm is not OSC but CSI** and differs from the others in two
//! ways: the only sequences it recognizes are `CSI 2 J`, `CSI ? 2004 h` and
//! `CSI 16 t` (the cell's size in pixels asked for: an event the reader
//! answers), and it **has no payload**. What it gives is not a payload but how many times
//! "clear the screen on purpose" went by ([`Scanner::take_screen_clears`]) and
//! each time a line editor switched
//! bracketed paste on — the remote shell's login signal, an event in stream
//! order rather than a count ([`ScanEvent::PasteOn`]). It sits in the same
//! state machine because the framing is still one: a scanner stuck in a
//! malformed CSI would swallow the `ESC ] 133;…` that follows, and blocks,
//! suppression and the dock would die **silently**. Until now `ESC [` fell to
//! `Ground`; that arm was harmless only because it did not see the sequence it
//! was looking for, otherwise a `]` inside a CSI could open a new OSC for us.
//!
//! Why the terminal **itself** watches this sequence: alacritty handles
//! `ClearMode::All` on the primary screen with `clear_viewport()`
//! (`term/mod.rs:1794`), that is, it **pushes the visible lines into
//! scrollback**. The screen empties but `history_size()` grows; if the "fill the
//! gap with scrollback" rule cannot tell the two apart, it would undo
//! Ctrl-L.
//!
//! Five responsibilities, one module: extracting marks from bytes
//! ([`parse_mark`]), keeping the session phase from the marks ([`ShellState`]),
//! keeping a fate per block identity and deciding whether the stripe is drawn
//! ([`BlockLog`], [`ShellLog::stripe`]), reducing the mirror's five variables to
//! a decoded record ([`DockState`]) and keeping the dock's context line — the
//! directory and the branch ([`DockContext`]). All five in one place, because the
//! **same** mark stream feeds all five; if they were split, `D`'s exit code
//! would be handed from one module to the other by hand. The ledger's ceiling
//! derives from `scrollback` and the "an unknown identity is not drawn" decision
//! is here too — the only thing the renderer will see is a decoded color.
//!
//! **The mirror's and the context's lifetimes are separate** and this distinction
//! is written into the types: [`DockState`] arrives per keystroke and is reset at
//! `line-finish`, [`DockContext`] arrives per prompt and stays on screen while a
//! command runs.
//!
//! This module is **pure**: it holds no `Session`, no `Wake`, no lock. A byte
//! slice goes in, a mark comes out. That the scanner can request no frame is not
//! a rule but the shape of the type — the place that feeds it (`read()`, the
//! reader thread) runs **before** `advance()`; if it could request a frame, it
//! would draw the old grid and the new state in the same frame.
//!
//! **Why we have our own scanner:** `vte` does not recognize OSC 133 and the
//! `Handler` trait has no "unknown OSC" hook, so even a type wrapping `Term`
//! cannot see this sequence.
//! We scan the bytes on their way to the parser. The same reasoning holds for
//! [`DOCK_OSC`] and [`CWD_OSC`]: `vte` does **not recognize** either, it drops
//! the payload into the `_` arm of `osc_dispatch` and discards it
//! (`vte-0.15.0/src/ansi.rs`, `unhandled`; the numbers it interprets are 0, 2, 4,
//! 8, 10–12, 22, 50, 52, 104 and 110–112). The payload reaches there in full —
//! `osc_raw` is an unbounded `Vec` under `std` and the 1024 `MAX_OSC_RAW` applies
//! only in the `no_std` arm — but is not read where it arrives. For the
//! directory this is not an alacritty event being **dropped**: OSC 7 produces no
//! event, so the empty arm of `Event::Title` could not have stood in for this
//! arm.
//!
//! **The cost, by name:** before dropping the payload, that `_` arm builds a
//! diagnostic string with one `write!` per byte, and because it builds the
//! string **before** `debug!`, the log level does not short-circuit it. So each
//! keystroke's mirror causes one more allocation on the parser side,
//! proportional to the payload length.
//!
//! This is not our defect but alacritty's behavior toward **every** OSC it does
//! not recognize; we only introduced a sequence that often hits that path. There
//! are two escapes: **removing** the sequence from the stream (breaks the
//! scanner's "does not touch the bytes" promise and cannot be done in place
//! because a sequence can cross a chunk boundary) or **changing the carrier to
//! DCS** (`put` neither buffers nor formats the payload; an **unevaluated**
//! alternative, not an eliminated one). Both are
//! post-measurement work: the cost is **not on the frame path** but on the reader
//! thread, and the shell-side base64 encoding of the same keystroke is already
//! the dominant term. It stands as a known limit; the per-keystroke cost is
//! not measured yet.
//!
//! **Framing is at parity with `vte`** and this is mandatory: the sequence
//! boundary the scanner sees must be the same as the grid sees, otherwise the
//! two sides read two different stories from the same stream. Three rules from
//! the state table of `vte-0.15.0/src/lib.rs`:
//!
//! - A sequence begins with `ESC ]` (`advance_esc`, `0x5D`) — and bytes can
//!   enter between `ESC` and `]`: `advance_esc` `execute`s C0s other than
//!   0x18/0x1A and **does not change state**, and it does not recognize bytes
//!   above 0x7F at all. So `ESC \r ] 133;A BEL` is a valid mark on the grid.
//! - **Four** bytes end a sequence: `BEL` (0x07), `CAN` (0x18), `SUB` (0x1A) and
//!   a **bare `ESC`** (0x1B). The last is a surprise: `advance_osc_string`, on
//!   seeing ESC, dispatches the sequence **immediately** without waiting for the
//!   `\` of `ESC \`. So `ESC ] 133;A ESC [ 0 m` is a valid mark too, and because
//!   `ESC` takes every state to `Escape`, the "jump to the next ESC" scan is
//!   complete.
//! - C0 control bytes inside the sequence (0x00–0x06, 0x08–0x17, 0x19,
//!   0x1C–0x1F) **do not enter the payload**; `vte` silently drops them. We drop
//!   them too, otherwise a `D;0\r` payload with a pasted line ending would look
//!   corrupt to us.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use unicode_width::UnicodeWidthChar;

use crate::complete::{self, CompletionEvent, CompletionRequest};
use crate::dock::{self, DockPoint};
use crate::grid_input::GridPos;
use crate::notify::{self, NOTIFY_OSC, NOTIFY_PAYLOAD_LIMIT, Notification, Pending};
use crate::program_status::{
    self, PROGRESS_OSC, PROGRESS_PAYLOAD_LIMIT, ProgramStatus, Report, STATUS_OSC,
    STATUS_PAYLOAD_LIMIT,
};
use crate::session::{CellHalf, SelectKind};
use crate::settings::{HostMark, HostRule, MarkSubject, RemoteStatsMode};
use crate::skim;

/// A single OSC 133 mark the shell writes into the stream.
///
/// All four are independent of the shell: neither zsh, nor bash, nor fish
/// appears in the type. Adding a new shell is only writing a script.
///
/// **Only two variants carry the identity** (`A` and `D`), because they open
/// and close the block; `B` and `C` sit *inside* the block and repeating the
/// identity would do nothing but add bytes to the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// `A` — the prompt starts here; the block opens here too.
    ///
    /// `click_events` is fish's own field (`A;click_events=1`): the shell
    /// takes a mouse click on its command line as an SGR report and moves its
    /// caret there ([`ShellLog::click_events`]).
    PromptStart { id: Option<u32>, click_events: bool },
    /// `B` — the prompt is done, what follows is the command the user typed.
    PromptEnd,
    /// `C` — the command started running, what follows is output.
    CommandStart,
    /// `D` — the command ended. The code is **optional**: the shell may print `D`
    /// bare, and an unreadable parameter does not refute the fact that the command
    /// ended — "finished but I don't know the code" is the right answer. The
    /// identity is optional too, for the same reason: an identity-less `D` still
    /// advances the state, it just has nowhere to write into the ledger.
    CommandEnd { exit: Option<i32>, id: Option<u32> },
}

/// Which remote shell a remote mark comes from: `P`, the local block of the
/// `ssh` command that opened the connection, and `S`, the remote shell's own
/// process id.
///
/// **`P` alone is not enough**: one command line can open two connections
/// (`ssh a; ssh b`, a `for` loop) and both servers count from one — under one
/// `P` the second session's `rblock/P.1` would reopen the first's and repaint
/// its rows. The pid tells the two shells apart; `P` stays the gate of the
/// remote clock ([`ShellLog::running_blocks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RemoteShell {
    pub(crate) parent: u32,
    pub(crate) pid: u32,
}

/// A mark of **our remote shell**: any of the four letters
/// carrying `bt_remote=<P>.<S>.<n>` — [`RemoteShell`] and `n`, the remote
/// shell's own counter.
///
/// **A separate type, not a [`Mark`] with one more field**: the local gates
/// (`ours`, `command_open`, the held `line-finish`, the remote state, the
/// three [`ScanOutcome`] bits) must never see it, and a value the local
/// [`ShellLog::apply`] cannot receive is the guarantee — no condition in it to
/// forget. Its ledger is [`ShellLog::remote`].
///
/// **The field is on all four letters**, unlike `bt_block=` (only `A`/`D`): an
/// identity-less `B`/`C` from the server would drive the local phase in the
/// window before the remote probe has set the remote state (the local gate
/// fires only while it is set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RemoteMark {
    pub(crate) shell: RemoteShell,
    /// `n`: the remote block.
    pub(crate) id: u32,
    /// The letter and, on `D`, the code; its own identities are `None`.
    pub(crate) mark: Mark,
}

/// Which ledger a block anchor points to: `bateri://block/<n>` (the local
/// shell, [`ShellLog::local`]) or `bateri://rblock/<P>.<S>.<n>` (our remote
/// shell, [`ShellLog::remote`]).
///
/// The namespaces are **separate** because the two counters are: the remote
/// shell counts from one like the local one, and `rblock/1` read as `block/1`
/// would paint a remote row with a local command's colour. The shell is part
/// of the key for the same reason one level up: two ssh sessions' `rblock/1`s
/// are two blocks.
///
/// A third namespace is no shell's: `bateri://sblock/<k>.<role>`, a block of
/// a **restored** history ([`crate::snapshot`]). Its colour travels in the
/// key, because no ledger of this session knows it — and the new shell
/// counts from one, so the old `block/N` would paint the wrong block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockKey {
    Local(u32),
    Remote {
        shell: RemoteShell,
        id: u32,
    },
    /// `id` is unique within one saved history only; `stripe` is never
    /// [`Stripe::Running`] (the snapshot writes only finished blocks).
    Saved {
        id: u32,
        stripe: Stripe,
    },
}

/// A bare id is the local shell's block ([`BlockKey::Local`]): the namespace
/// the dock's grid reads were written for.
impl From<u32> for BlockKey {
    fn from(id: u32) -> Self {
        Self::Local(id)
    }
}

/// The running block of each ledger — the frame path's `running` argument
/// ([`ShellLog::running_blocks`]), read once per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunningBlocks {
    pub(crate) local: Option<u32>,
    /// The remote block running under the open local `ssh` block.
    pub(crate) remote: Option<(RemoteShell, u32)>,
}

impl RunningBlocks {
    /// Whether `key` is the running block of its ledger — the **single**
    /// answer [`ShellLog::stripe`], [`ShellLog::duration`] and the frame's
    /// clock read.
    pub(crate) fn is(self, key: BlockKey) -> bool {
        match key {
            BlockKey::Local(id) => self.local == Some(id),
            BlockKey::Remote { shell, id } => self.remote == Some((shell, id)),
            BlockKey::Saved { .. } => false,
        }
    }
}

/// Everything the session knows about the shell.
///
/// `Copy` and small: [`crate::Session::shell_state`] hands it out by copying
/// from under the lock (the precedent is [`crate::Session::theme`]).
///
/// **There is no level `enum`.** The product-language "level 0" (no integration)
/// is, in code, the **absence** of this type (`Option<ShellState>`); if a
/// separate record were kept, the two would contradict each other on the far
/// side of SSH — integration installed locally but no marks arriving from the
/// remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellState {
    /// What the shell is doing right now.
    pub phase: ShellPhase,
    /// The exit code of the most recently finished command; `None` if no command has
    /// finished yet or if the shell printed the code in an unreadable form.
    pub last_exit: Option<i32>,
}

/// The shell's current phase — one for each of the four marks.
///
/// `A` and `B` are **not merged**: the boundary between "the prompt is being
/// drawn" and "the user is typing" is the first question of the Input Dock.
/// Keeping the distinction here is free, winning it back later is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPhase {
    /// `A` — the prompt is being drawn.
    Prompt,
    /// `B` — the prompt is done, the user is typing their command.
    Input,
    /// `C` — the command is running, its output is flowing onto the screen.
    Running,
    /// `D` — the command finished, the new prompt has not arrived yet. The code is in `last_exit`.
    Finished,
}

/// [`ShellLog::history_cut`]'s answer: where the quit-time snapshot stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryCut {
    /// The shell is at `Input`: before the top row of this block's anchor.
    Anchor(u32),
    /// No shell state at all: before the cursor's row.
    BeforeCursor,
    /// A command is running or between commands: through the cursor's row.
    ThroughCursor,
}

/// A block's fate — the raw record the ledger keeps.
///
/// `Pending` does **not mean** "running": an Enter pressed on an empty prompt
/// also produces `A`, but since no command ran, `D` never arrives. The information
/// that tells the two apart is in [`ShellState::phase`] and the function that
/// makes the distinction is [`ShellLog::stripe`]; the ledger only records what it
/// sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// `A` arrived, `D` did not.
    Pending {
        /// When the command started — [`Outcome::Finished`]'s `started`,
        /// stamped by the block's first `C`.
        started: u32,
    },
    /// `D` arrived; `exit` is `None` if the shell printed the code in an unreadable form.
    Finished {
        exit: Option<i32>,
        /// The time between `C` and `D`, in milliseconds.
        ///
        /// **Inside** the block, not in a side table: it has the same lifetime as the
        /// fate and the ring's eviction drops both together. The `u32` ceiling is
        /// 49 days; the counter of a command that runs longer saturates, it does not
        /// wrap.
        ///
        /// Zero for a block that never saw the duration: if `D` arrives without `C`
        /// (a `D` after an identity-less `A`, or half an integration), instead of
        /// writing a made-up duration it falls below the threshold, that is, the
        /// counter is not drawn.
        ///
        /// **Known limit: what is measured is not the command itself but the span
        /// between `C` and `D`.** Our hooks that print the two marks are appended
        /// **last** with `add-zsh-hook` (their reasons are in `bateri.zsh`: the anchor's
        /// closing in `preexec`, the `psvar` slot in `precmd`), so the user's own hooks
        /// run before both. The result goes both ways and partly cancels out: `C` is
        /// printed late (the duration shrinks), `D` is printed after the user's
        /// `precmd`s (the duration grows). The margin is the duration of the hooks —
        /// tens of milliseconds in a setup like starship that runs a binary per prompt.
        ///
        /// **Our own work is not inside the margin:** `D` is `precmd`'s first job —
        /// **before** the branch's `git` fork, OSC 7 and `psvar`.
        elapsed_ms: u32,
        /// When the command started, in wall-clock **seconds** since the Unix
        /// epoch; `0` = unknown. Stamped on the block's first `C` from the
        /// same wall clock ([`wall_secs`]) and kept by
        /// `D`, so a finished block can still say what time it ran.
        ///
        /// **Seconds in a `u32`, not an `Instant` or milliseconds:** it is a
        /// time of day to show, not a duration to measure (that is
        /// `elapsed_ms`), it crosses processes in the blob, and four bytes keep
        /// the record at 16 — `Option<u32>` would make it 20, a `u64` of
        /// milliseconds 24. `0` doubles as "none": a block that saw no `C`
        /// (an Enter on an empty prompt, half an integration) and a finished
        /// one carried by a blob that did not record starts. The ceiling is
        /// the year 2106; past it the clock reads as unknown, not wrapped.
        ///
        /// **Known limit:** our `C` carries no identity, so a second
        /// integration's `C` printed for an empty prompt (iTerm2's `precmd`
        /// arm) stamps that block too. It stays `Pending` without running,
        /// and such a block has no stripe — the time is never shown.
        started: u32,
    },
}

/// The ledger's per-entry budget — the **verified** form of the number in
/// [`BlockLog`]'s doc.
///
/// Rust uses the niche in `Option<i32>`'s tag for [`Outcome`]'s discrimination,
/// so the size is not a number that can be added up by hand: `Finished`'s
/// fields come to 16 and the tag costs nothing, because `Pending`'s one field
/// fits beside the niche. Adding a field to `Finished` silently grows 16, and
/// with it the memory paid per tab in a 10,000-line scrollback; `Pending` has
/// room left beside the niche, and while a field fits there the budget does
/// not move. When the assert breaks, both this place and `BlockLog`'s budget
/// sentence are updated in the same commit.
const _: () = assert!(size_of::<Outcome>() == 16);

/// A block's **drawable** state; it descends to a color from the theme in
/// [`crate::Session::frame`].
///
/// Three values, because three colors are drawn today. The name of the undrawn
/// state is not in this enum but in the `None` of the function that produces it:
/// "not drawn in any unknown state" is not a color choice, it is a drawing
/// decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stripe {
    /// The command is running — its color is the theme's `accent`.
    Running,
    /// Finished with a zero exit code.
    Success,
    /// Finished with a nonzero exit code.
    Error,
}

/// ZLE's display mirror — everything the dock will draw, **decoded**.
///
/// Five display variables are carried ([`DOCK_OSC`]'s payload; alongside them
/// `KEYMAP` and, since multi-line input, `PREBUFFER`) and here they descend to strings, a
/// column and a list of ranges. If only `BUFFER` were carried, suppression would
/// turn into information loss: `POSTDISPLAY` is the autosuggestions suggestion,
/// `region_highlight` is syntax highlighting's color — the two most common
/// plugins, and without them the dock would show the user **less** than they
/// see.
///
/// **It is a reused buffer, not a record.** The scanner refreshes its own copy in
/// place on every keystroke, [`ShellLog`] takes it under the lock with
/// [`Clone::clone_from`] and [`crate::Session::dock_state`] hands it out again
/// with `clone_from`; in all three steps the strings keep their capacities with
/// `clear()` + `push_str`. In steady state there are **zero** allocations per
/// keystroke — the criterion is the per-frame cost rule and this type
/// is read every frame.
///
/// `Clone` is written by hand: `derive` produces only `clone` and the default
/// `clone_from` is "`*self = source.clone()`", so it would silently lose this
/// type's one important property — reusing capacity.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DockState {
    /// Whether the dock is drawable and, if not, why.
    pub status: DockStatus,
    /// `PREDISPLAY` — the non-editable text ZLE puts **before** the line.
    pub predisplay: String,
    /// `BUFFER` — the text the user typed, editable.
    pub buffer: String,
    /// `POSTDISPLAY` — the non-editable text appended **after** the line;
    /// today's only producer is zsh-autosuggestions' suggestion.
    pub postdisplay: String,
    /// `PREBUFFER` — the earlier lines of a multi-line command that ZLE has
    /// **accepted** (`for`, heredoc, `\`-continuation); always ends with `\n` and
    /// is no longer editable. The mirror's seventh, **optional** body; empty
    /// with an old script.
    ///
    /// **Outside the display space:** [`Self::cursor`], [`Self::display_chars`],
    /// [`Self::last_ink`] and `region_highlight` do not count it — zsh's
    /// spaces do not count it either. The dock draws it **above** the editable
    /// lines, selectable and copyable but read-only (the flow of
    /// [`crate::dock::dock_layout`] is `PREBUFFER ++ display`); its being filled
    /// lowers suppression's upper floor to the anchor's row
    /// ([`SuppressedInput::from_anchor`]).
    pub prebuffer: String,
    /// The caret's **character** offset, **in the same space** as
    /// [`Highlight::start`]: counted from the start of the string
    /// `PREDISPLAY ++ BUFFER ++ POSTDISPLAY`.
    ///
    /// zsh's `$CURSOR` counts from the start of `BUFFER`; the shift is done on this
    /// side of the boundary so that the two offset fields stay in one space. If they
    /// stood in separate spaces, the moment the drawing side forgot to shift one by
    /// the `PREDISPLAY` length it would shift the caret by the prompt's length — and
    /// since `PREDISPLAY` is non-empty, this would happen on **every line**.
    ///
    /// Characters, not bytes: the dock's question is "which cell do I draw at".
    pub cursor: usize,
    /// `region_highlight` — the display's colored ranges, **normalized** into the
    /// single space in [`Highlight::start`]'s doc.
    pub highlights: Vec<Highlight>,
    /// The character count of `PREDISPLAY ++ BUFFER ++ POSTDISPLAY` — the length of
    /// the same space as [`Self::cursor`].
    ///
    /// **Stored because it was already counted:** the decoder computes all three
    /// lengths to clamp the offsets. Its consumer is [`ShellLog::suppressed_input`]
    /// and from there `Session::frame` — the suppressed range's **lower** end
    /// derives from this. Recounting per frame would add an O(n) walk to `frame()`
    /// before the `Term` lock.
    pub display_chars: usize,
    /// The last non-blank character of the display's **last line**; `None` if that
    /// line is blank (also after `echo a\n`).
    ///
    /// Suppression's **freshness gate** uses this: it is compared with the last
    /// inked cell of the **last** line of the grid's last input line, and on a
    /// mismatch the mirror is considered stale and suppression is dropped. Blanks
    /// are **excluded**, because a blank cell never crosses the boundary (`frame()`'s
    /// skip gate) and for a user typing `ls ` it would give a false alarm every
    /// frame.
    ///
    /// It is stored here because the decoder already has the text in hand;
    /// rescanning per frame would add O(n) before the `Term` lock.
    pub last_ink: Option<char>,
    /// Whether ZLE is in the **insert** keymap: whether a pressed printable key
    /// becomes text ([`INSERT_KEYMAPS`]).
    ///
    /// Its only consumer is the paste's narrow exception
    /// ([`crate::Session::can_be_typed`]) and it is mandatory there: the whole
    /// justification of the exception is "if the user typed this text by hand it
    /// would give the same result" and that sentence is true only in the insert
    /// keymap. In `vicmd` the same bytes are commands — `dd` on the clipboard
    /// deletes a line.
    ///
    /// **A `bool`, not a name:** it crosses the boundary decoded (the same rule as
    /// the rest of `DockState`) and storing the name would mean holding one more
    /// `String` per frame. The classification is at decode time, in one place.
    ///
    /// The default is `false` and this is the **safe direction**: a window running
    /// with an old script that never sends the field loses the exception, that
    /// is, goes back to the wrapped paste — the behavior before the exception
    /// existed.
    pub insert_keymap: bool,
    /// The user input this mirror **answers**: the input generation read at the
    /// moment the mirror was decoded (`Session`'s `key_gen`).
    ///
    /// The freshness gate's temporal half: if the generation has not advanced since
    /// then, the mirror of the user's last input has arrived and there is no need to
    /// look at what the grid says. It sits **next to the content**, not in a free
    /// flag: the frame path reads it in the same leaf-lock turn as the text, so a
    /// stale read brings the stale stamp with it and the gate falls back to content
    /// comparison — the wrong direction is safe.
    ///
    /// The only writer is [`ShellLog::apply_scan_answering`]; in the copy the
    /// scanner stages it is meaningless and zero.
    ///
    /// **The `Idle` mirror is stamped too** (`End` arm): the dock's typing
    /// animations ([`crate::DockEdit`]) bound the number of glyphs to animate by the
    /// difference of this stamp, and the base of the first keystroke after Enter is
    /// the `Idle` mirror. A base with a zero stamp would defeat that bound, and the
    /// first paste at the prompt would animate letter by letter. The freshness gate
    /// never reads `Idle` ([`ShellLog::suppressed_input`] requires `Live`), so it has
    /// no effect on it.
    pub answers: u64,
    /// Whether the mirror is read by cluster (`SessionOptions::cluster`): the
    /// dock's layout ([`crate::dock::layout_with`]) and [`Self::last_ink`] count an
    /// emoji sequence as one cluster.
    ///
    /// **Not the mirror's content but its reading**, and constant for the session: the
    /// scanner writes it into its own copy at startup ([`Scanner::cluster`]),
    /// `clone_from` carries it, [`Self::reset`] does not touch it. The reason it sits
    /// here is that all consumers already hold this record — the dock's drawing, hit
    /// testing, line count and the freshness gate; a separate argument would add a
    /// parameter to all of those signatures.
    pub cluster: bool,
}

impl Clone for DockState {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    fn clone_from(&mut self, source: &Self) {
        self.status = source.status;
        self.predisplay.clear();
        self.predisplay.push_str(&source.predisplay);
        self.buffer.clear();
        self.buffer.push_str(&source.buffer);
        self.postdisplay.clear();
        self.postdisplay.push_str(&source.postdisplay);
        self.prebuffer.clear();
        self.prebuffer.push_str(&source.prebuffer);
        self.cursor = source.cursor;
        self.display_chars = source.display_chars;
        self.last_ink = source.last_ink;
        self.insert_keymap = source.insert_keymap;
        self.answers = source.answers;
        self.cluster = source.cluster;
        self.highlights.clear();
        self.highlights.extend_from_slice(&source.highlights);
    }
}

impl DockState {
    /// Whether both states draw the same line: every field but the `answers`
    /// stamp, which says when the line arrived, not what it says. The
    /// exhaustive destructuring is the point — a field added later cannot be
    /// forgotten here.
    pub(crate) fn same_line(&self, other: &Self) -> bool {
        let Self {
            status,
            predisplay,
            buffer,
            postdisplay,
            prebuffer,
            cursor,
            highlights,
            display_chars,
            last_ink,
            insert_keymap,
            answers: _,
            cluster,
        } = self;
        *status == other.status
            && *predisplay == other.predisplay
            && *buffer == other.buffer
            && *postdisplay == other.postdisplay
            && *prebuffer == other.prebuffer
            && *cursor == other.cursor
            && *highlights == other.highlights
            && *display_chars == other.display_chars
            && *last_ink == other.last_ink
            && *insert_keymap == other.insert_keymap
            && *cluster == other.cluster
    }

    /// Empties the text and the ranges; the capacities stay.
    ///
    /// The state is written by the **caller**: not leaving stale text is the shared
    /// job of both callers (`End`, `Unavailable`), which state to move to is not.
    fn reset(&mut self) {
        self.predisplay.clear();
        self.buffer.clear();
        self.postdisplay.clear();
        self.prebuffer.clear();
        self.cursor = 0;
        self.display_chars = 0;
        self.last_ink = None;
        // Safe direction: the keymap of a line we cannot show is unknown too, and
        // "I don't know" must send the paste to the wrapped path.
        self.insert_keymap = false;
        self.answers = 0;
        self.highlights.clear();
    }
}

/// The dock's **context line**: the working directory and the git branch.
///
/// A **separate type** from [`DockState`] and this separation is mandatory, not a
/// layout preference: the mirror arrives per keystroke and is reset at
/// `line-finish` ([`DockState::reset`]), while the context arrives **per prompt**
/// and has to stay on screen while a command runs. If they were in one type,
/// every reset of the mirror would erase the context too — the directory would
/// vanish the moment the user pressed Enter. Also, the mirror's record is
/// refreshed wholesale in the scanner with `clone_from` and the directory comes
/// from **another arm** (OSC 7): in one type every mirror update would overwrite
/// the directory.
///
/// The same buffer discipline as [`DockState`]: `clone_from` keeps capacities,
/// so there is no per-frame allocation.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DockContext {
    /// The shell's working directory, the **full path**; it comes from OSC 7 and is
    /// empty if it never arrived.
    pub cwd: String,
    /// [`Self::cwd`] as the folder row says it, with the home as `~` ([`tilde`]); empty while the
    /// two are the same. Written with it, so the row's frames allocate nothing.
    pub short_cwd: String,
    /// The git branch; **empty** if not a repository or unreadable. On a detached
    /// HEAD the short SHA instead of the branch — the shell does not say which it
    /// is, it only sends the name to show.
    pub branch: String,
    /// The remote session's target (host, kind, argv to re-run and its line);
    /// `None` when there is no remote session.
    ///
    /// Its writer is `bt-shell`'s process-table probe
    /// ([`crate::Session::set_remote`]); it is cleared automatically on `C`, `D` and
    /// `A` ([`ShellLog::apply`]). It is inside the context because the frame path
    /// takes the context under the lock with `clone_from` and does the drawing
    /// after the lock: if it were `ShellLog`'s own field, it would take either a
    /// `String` allocation per frame or holding the lock through the drawing.
    pub remote: Option<RemoteTarget>,
    /// [`Self::remote`] as shown ([`RemoteTarget::label`]): the host, plus the
    /// port when the user asked for one other than 22. Meaningful only while
    /// [`Self::remote`] is filled ([`Self::remote_label`]).
    ///
    /// Written where the target is ([`ShellLog::set_remote`]) and kept here
    /// rather than formatted per read, like [`Self::remote_mark`]: the context
    /// line plans on every frame and every pointer move, and its plan is made
    /// of borrows.
    pub remote_label: String,
    /// The **resolved** mark of the active remote host; meaningful only
    /// while [`Self::remote`] is filled, [`HostMark::None`] locally.
    ///
    /// The pattern is not here but in `ShellLog`, and resolution happens at two edges
    /// (a change of the remote state and of the list): the frame path sees no
    /// pattern, it only reads this.
    pub remote_mark: HostMark,
    /// The remote side's OSC 7 directory; empty if it did not arrive.
    /// **Read only while [`Self::remote`] is filled** — it is also written while
    /// inactive (an OSC 7 with a foreign authority), so that the probe can conclude
    /// after OSC 7.
    pub remote_cwd: String,
    /// The reconnect offer of a dropped ssh; `None` otherwise.
    ///
    /// Set up in a single arm: the remote session is active, the kind is ssh and
    /// **our** identified `D` carries 255 ([`ShellLog::apply`]) — the target moves
    /// here in the same place where the remote state is deleted. Three edges clear
    /// it: the next `Running` transition, a new remote target
    /// ([`ShellLog::set_remote`]) and any user input
    /// ([`crate::Session::send_input`]). `A` does not clear it: the offer is born
    /// exactly at that prompt.
    ///
    /// Inside the context, for the same reason as [`Self::remote`]: the dock's
    /// placeholder takes it in the frame path in the same lock turn as the context.
    pub reconnect: Option<Reconnect>,
    /// The status line of an upload to a remote directory; `None` if there is
    /// no upload.
    ///
    /// Its writer is `bt-shell`'s upload queue ([`crate::Session::set_transfer`]);
    /// neither `C`/`D`/`A` nor input clears it — the queue has its own lifetime and
    /// when it finishes the line shows the result for a while and goes away. It is
    /// **separate** from the remote state, because it has to be visible when ssh has
    /// closed too ("connection closed"): it carries the host and the mark itself.
    pub transfer: Option<Transfer>,
    /// The remote host's load indicator; `None` while there is no
    /// sample, on an error and with `stats = "off"`.
    ///
    /// Its writer is `bt-shell`'s sampler ([`crate::Session::set_remote_stats`],
    /// generation and equality gated). It belongs to the remote state and goes
    /// with it: `C`/`D`/`A` and a new remote target clear it
    /// ([`Self::clear_remote`], [`ShellLog::set_remote`]) — otherwise a new host
    /// would show the previous one's numbers until its first sample.
    pub stats: Option<RemoteStats>,
    /// The pane shows a terminal a server keeps, and the remote form's `host`
    /// is the door to that server's card ([`crate::FooterControl::Server`]). A
    /// plain `ssh` — an `ssh` the application sets nothing up on — has none, and its
    /// name is only a name.
    ///
    /// Its writer is `bt-shell`'s pane ([`crate::Session::set_server`]), generation
    /// gated like [`Self::stats`]; it belongs to the remote state and goes with
    /// it ([`Self::clear_remote`], [`ShellLog::set_remote`]).
    pub server: bool,
    /// The remote session's connection is down and the terminal waits for it:
    /// a terminal the server keeps (kablo) outlives the connection, and while it
    /// is gone the context row says what is happening and what ⏎ does
    /// ([`RemoteLink`]). `None` while the connection is there — the usual
    /// state, and the only one a session that is not a kept terminal ever has.
    ///
    /// Its writer is `bt-shell`'s pane ([`crate::Session::set_remote_link`]),
    /// from what the application's bridge to the server reports; it belongs to
    /// the remote state and goes with it like [`Self::stats`]. While it is set
    /// the caret is not drawn (the grid is a picture of a moment that has
    /// passed) and the load indicator's numbers are as old as the connection.
    pub link: Option<RemoteLink>,
    /// The name of the computer that took the terminal, while [`Self::link`] is
    /// [`RemoteLink::Taken`]: what the row says it was opened on. Empty when it gave none.
    pub link_by: String,
    /// Why bateri's remote bootstrap fell back to a plain login shell: the shell integration did not start on the server, so the
    /// remote folder stays unknown and the pane's label says why
    /// ([`crate::Session::remote_setup_fault`]). `None` otherwise. It comes from
    /// the stream (`8133;f`, [`RemoteSetupFault::from_code`]) and belongs to the
    /// remote state like [`Self::remote_cwd`]: written whether or not the probe
    /// has landed, cleared with it.
    pub remote_setup: Option<RemoteSetupFault>,
    /// The guide bar of the running program that reads the keyboard itself
    /// (a REPL), shown in the context row's place while the band is the
    /// context row alone; `None` for every other command — an unrecognized
    /// program gets no band at all.
    ///
    /// Its writer is `bt-shell`'s program probe ([`crate::Session::set_program`],
    /// generation gated and only while the raw bit holds); it belongs to the
    /// command like the remote state and goes with it on `C`, `D` and `A`
    /// ([`Self::clear_remote`]). Inside the context for [`Self::remote`]'s
    /// reason: the frame path takes it in the same `clone_from`.
    pub program: Option<ProgramBar>,
    /// The **resolved** mark of the guide bar's host ([`ProgramBar::host`],
    /// a database client's server): [`Self::remote_mark`]'s twin, from the
    /// same `[remote] hosts` list and at the same two edges — the bar's
    /// write and the list's change ([`ShellLog::set_program`],
    /// [`ShellLog::set_host_rules`]). [`HostMark::None`] without a bar or a
    /// host.
    pub program_mark: HostMark,
    /// The TCP ports the pane's programs listen on, ascending and without
    /// repeats — the context row's innermost trailing item (`↗ :3000  :6006`),
    /// in every form. Empty when none listens or the setting is off. In a
    /// remote session the server's ports join them ([`FooterPort::open`]).
    ///
    /// Its writer is `bt-shell`'s port probe ([`crate::Session::set_ports`]);
    /// it belongs to the pane's processes, not to a command: a server started
    /// in the background keeps its port across prompts, and it goes only when
    /// its process stops listening.
    pub ports: Vec<FooterPort>,
    /// The active Python environment and the Node version, as the local
    /// form shows them (`(.venv) 3.12  ~/proj | main | node 22.11`); empty
    /// strings for what is not active or not shown.
    ///
    /// Its writer is `bt-shell`'s resolver ([`crate::Session::set_environment`],
    /// generation gated): the shell reports its variables with the branch
    /// ([`ShellEnvironment`]) and the resolver reads the files they name. It
    /// belongs to the prompt's directory and variables, not to a command:
    /// it stays while a command runs and changes only with the next report.
    pub environment: DockEnvironment,
    /// The context row's part under the mouse — the **one** hover slot of its
    /// controls: an upload button's fill darkens. A field of
    /// its own, so the rows' refreshes (an upload's progress) do not write it.
    /// Its writer is `bt-shell`'s pointer ([`crate::Session::set_footer_hover`]);
    /// a part that is not drawn ignores it.
    pub footer_hover: Option<crate::FooterControl>,
}

/// A listening port as the context row shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FooterPort {
    pub port: u16,
    /// Whether it opens from this Mac as it is — a local port, a server's
    /// port reachable from here or one already forwarded: drawn in the
    /// theme's `success`. `false`: a server's port only reachable through the
    /// ssh connection (bound to its loopback, or blocked from here) — drawn
    /// dim, and opening it forwards it first.
    pub open: bool,
}

/// What a program's guide bar says ([`DockContext::program`]): which
/// program, where it comes from and how to leave it —
/// `Python 3.14.5 · venv  ~/proj/.venv/bin/python3   ⌃D exit`.
///
/// **Text, already decided**: `bt-shell` recognizes the program from the
/// process table and writes these strings; this side only lays them out
/// (`dock::render_context`) — which part drops first on a narrow row is
/// the drawing's rule, what the parts say is the recognizer's.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProgramBar {
    /// The program and its version (`Python 3.14.5`, `Node v22.13.0`);
    /// never shortened — a cut version reads as another one.
    pub title: String,
    /// What manages it (`venv`, `nvm`, `conda base`); empty when nothing
    /// does.
    pub detail: String,
    /// Where it runs from, `~`-shortened; empty when unknown. Shortened from
    /// the left on a narrow row.
    pub path: String,
    /// How to leave (`⌃D exit`), right-aligned; the first part to drop.
    pub hint: String,
    /// The server the program is connected to, as the `[remote] hosts`
    /// marks see it (a database client's: `db.prod`; a Kubernetes context:
    /// `prod-eu`); empty when the bar is no server's. Not drawn —
    /// [`DockContext::program_mark`] is its resolution, the bar's color.
    pub host: String,
    /// How [`Self::host`] meets the patterns: a server's host as ssh's
    /// (`user@` dropped), a Kubernetes context whole — its `@` is no user's.
    pub subject: MarkSubject,
    pub tone: ProgramTone,
}

/// The color a guide bar takes — its title and the dock's top hairline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgramTone {
    /// The mark of the bar's host ([`DockContext::program_mark`]), the
    /// theme's `info` when unmarked: the remote status bar's colors, so
    /// both bars read as the same kind of guide and a production database
    /// is as red as a production machine.
    #[default]
    Info,
    /// The theme's `error`, whatever the mark: a root shell's bar — every
    /// key typed there runs as root, which is the one thing the bar says.
    Error,
}

impl Clone for ProgramBar {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    /// The frame path takes the context every frame with `clone_from`: a
    /// derived `Clone` would reallocate four strings every frame.
    fn clone_from(&mut self, source: &Self) {
        self.title.clone_from(&source.title);
        self.detail.clone_from(&source.detail);
        self.path.clone_from(&source.path);
        self.hint.clone_from(&source.hint);
        self.host.clone_from(&source.host);
        self.subject = source.subject;
        self.tone = source.tone;
    }
}

/// Why the remote bootstrap (`assets/shell/remote/`) did not start the
/// shell integration — the bootstrap's fixed codes, never the server's text
/// (`ESC ] 8133 ; f ; {code} BEL`, [`parse_dock`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteSetupFault {
    /// `write`: the files could not be written under
    /// `~/.local/share/bateri/shell/` (a read-only home, a full disk).
    Write,
    /// `decode`: the server has no base64 decoder the bootstrap knows.
    Decode,
    /// `shell`: the login shell is not zsh, bash or fish.
    Shell,
}

impl RemoteSetupFault {
    /// The wire code; [`Self::from_code`]'s inverse.
    #[cfg(test)]
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Decode => "decode",
            Self::Shell => "shell",
        }
    }

    /// The wire code → the fault; an unknown code (a newer bootstrap) is `None`.
    pub fn from_code(code: &[u8]) -> Option<Self> {
        match code {
            b"write" => Some(Self::Write),
            b"decode" => Some(Self::Decode),
            b"shell" => Some(Self::Shell),
            _ => None,
        }
    }
}

/// What the context row says about a kept terminal that is not live
/// ([`DockContext::link`]): its server's connection is down, or another computer took the
/// terminal. The text is the row's, the writer decides which: the bridge is trying again by
/// itself, it waits for the user to log in, or the terminal went to another Mac.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteLink {
    /// The connection is being made again, on a clock the user can skip: `⏎ try now`.
    Reconnecting,
    /// The server wants a password (or a code) nobody has saved: `⏎ log in`.
    /// Nothing is tried until the user does.
    LoginNeeded,
    /// Another computer took the terminal: `Opened on MacBook · ⏎ bring back`. The name is the
    /// computer's own ([`DockContext::link_by`]); ⏎ takes the terminal back.
    Taken,
}

impl RemoteLink {
    /// What the context row says after the host, as three pieces to be written one after the
    /// other (so that drawing it costs no allocation): in full, or — when the full text does not
    /// fit — the state alone. A UI string. `by` is the name of the computer that took the terminal
    /// as [`computer_label`] made it, for [`RemoteLink::Taken`] only.
    pub fn parts(self, by: &str, full: bool) -> [&str; 3] {
        match (self, full) {
            (Self::Reconnecting, true) => ["Reconnecting…", " · ⏎ try now", ""],
            (Self::Reconnecting, false) => ["Reconnecting…", "", ""],
            (Self::LoginNeeded, true) => ["Needs your password", " · ⏎ log in", ""],
            (Self::LoginNeeded, false) => ["Needs your password", "", ""],
            (Self::Taken, full) => [
                "Opened on ",
                if by.is_empty() { ANOTHER_COMPUTER } else { by },
                if full { " · ⏎ bring back" } else { "" },
            ],
        }
    }

    /// What the context row says after the host, in full.
    pub fn text(self, by: &str) -> String {
        self.parts(by, true).concat()
    }

    /// What it says when the full text does not fit: the state alone.
    pub fn short(self, by: &str) -> String {
        self.parts(by, false).concat()
    }

    /// How many cells [`Self::parts`] takes, one a character.
    pub fn width(self, by: &str, full: bool) -> usize {
        self.parts(by, full)
            .iter()
            .map(|part| part.chars().count())
            .sum()
    }
}

/// What the row calls a computer that gave no name.
const ANOTHER_COMPUTER: &str = "another computer";

/// A computer's name as the context row writes it ([`DockContext::link_by`]): one cell a
/// character, like the host beside it — a name is whatever its owner typed, so a control character
/// goes and a character that is not one cell wide is a `?`. Empty for a name that is nothing; the
/// row then says `another computer`.
pub(crate) fn computer_label(name: &str) -> String {
    let label: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| if ch.width() == Some(1) { ch } else { '?' })
        .collect();
    if label.trim().is_empty() {
        String::new()
    } else {
        label
    }
}

/// The form of the load indicator that is drawn —
/// [`RemoteStatsMode`] without `Off`: with `Off` there is no value at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatsForm {
    /// `cpu ▂▃▅▇▅▃▂▁ 23%  mem 61%`.
    #[default]
    Sparkline,
    /// `cpu 23%  mem 61%`.
    Numbers,
    /// `●`, or only the values past their threshold.
    Alerts,
}

impl RemoteStatsMode {
    /// The drawn form; `None` for `Off`.
    pub fn form(self) -> Option<StatsForm> {
        match self {
            Self::Sparkline => Some(StatsForm::Sparkline),
            Self::Numbers => Some(StatsForm::Numbers),
            Self::Alerts => Some(StatsForm::Alerts),
            Self::Off => None,
        }
    }
}

/// The number of CPU samples the sparkline shows.
pub const STATS_HISTORY: usize = 8;

/// One sample of the remote host's load, as the context row draws it:
/// `Copy` and fixed-size, so the frame path's context copy allocates
/// nothing for it.
///
/// The percentages are **rounded** by the writer (`bt-shell-common`'s sampler):
/// the shown value is the compared value, so a change below a percent asks for
/// no frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteStats {
    pub form: StatsForm,
    /// CPU %, `0..=100`; `None` on the first sample — CPU is the difference of
    /// two counter readings.
    pub cpu: Option<u8>,
    /// Memory in use, %.
    pub mem: u8,
    /// The root file system's use, %.
    pub disk: u8,
    /// The sparkline's levels (`0..=7`, U+2581 + level), **oldest first**; only
    /// the first [`Self::len`] are meaningful. Filled only in
    /// [`StatsForm::Sparkline`]: an invisible history change must not ask for
    /// a frame.
    pub history: [u8; STATS_HISTORY],
    /// How many of [`Self::history`] are filled.
    pub len: u8,
}

impl RemoteStats {
    /// The meaningful part of the history, oldest first.
    pub fn history(&self) -> &[u8] {
        &self.history[..usize::from(self.len).min(STATS_HISTORY)]
    }
}

/// Equality is over what is **drawn**: the history's slots past [`RemoteStats::len`]
/// do not take part — a derived comparison would let a stale byte there
/// request a frame that changes nothing (the equality gate).
impl PartialEq for RemoteStats {
    fn eq(&self, other: &Self) -> bool {
        self.form == other.form
            && self.cpu == other.cpu
            && self.mem == other.mem
            && self.disk == other.disk
            && self.history() == other.history()
    }
}

impl Eq for RemoteStats {}

/// The dock's status line for the upload queue: in place of the context line `{host}  {body}{controls}` and progress on
/// the top hairline.
///
/// The body's text is formatted in `bt-shell` (bytes, speed, time, file count);
/// the buttons' labels, on the other hand, are born in this crate from the state
/// here ([`TransferControls`]), because the label's length is an input to the
/// layout. This crate draws the line and **clips** it — if `body` does not fit it
/// is shortened with `…`, the buttons are not shortened and if they do not fit
/// they drop in order (half a button cannot be clicked). Which column is which
/// button is told by [`crate::transfer_button_at`]; drawing and the mouse read
/// the same layout.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Transfer {
    /// The target as shown ([`RemoteTarget::label`]) — what the context line
    /// shows for the same session. Display only: [`Self::mark`] is resolved
    /// from the bare host, not from this.
    pub host: String,
    /// The host's resolved mark: the color of `host` and of the progress bar.
    pub mark: HostMark,
    /// The status text (`↑ 1 of 2 · backup.tar.gz  18.2 / 44.6 MB · …`).
    pub body: String,
    /// The tone of the [`Self::lead`] characters at the start of the body; the rest is
    /// dim: the result line carries the result's color — success
    /// `success`, error text `error`, cancel and progress dim.
    pub tone: TransferTone,
    /// The number of leading characters drawn in [`Self::tone`]: in a failure line
    /// `Failed — {reason}` is red, the ` · k of n uploaded` after it is dim.
    pub lead: usize,
    /// The number of leading characters a short line says — the card a pane with no dock
    /// shows the line on: what goes and how much of it has, without the rate and the time
    /// left after it. `0` → the whole body.
    pub short: usize,
    /// The state of the buttons at the right of the line; no buttons if the item
    /// count is zero (result line).
    pub controls: TransferControls,
    /// Progress by the bytes of the whole queue, in **ten-thousandths**
    /// (`0..=10_000`); `None` → no bar (result line). An integer, because the
    /// context is `Eq` and the frame path compares it; at ten-thousandths it is under
    /// half a pixel in a 4K window.
    pub progress: Option<u16>,
    /// What the line is: an upload queue's, or one of the three moments of the first
    /// connection to a server ([`TransferKind`]).
    pub kind: TransferKind,
}

/// What a [`Transfer`] line is. The first connection to a server bateri has not set up is
/// asked and done in the same row, in the upload row's language — putting bateri on a server is
/// an upload — so the row, its edge, its glow and its buttons are the upload line's own; only
/// the words and the buttons differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferKind {
    /// An upload queue's line: [`Transfer::body`] and [`TransferControls`].
    #[default]
    Upload,
    /// The question, after the login: [`Transfer::ask_words`] with *Plain ssh* (`Esc`) and *Set Up*
    /// (`Enter`). The edge is the host's mark and casts its light.
    Ask,
    /// bateri goes up: [`Transfer::body`] and [`Transfer::progress`], one *Cancel* (`Esc`).
    Setup,
    /// bateri is there: [`Transfer::DONE`], the edge and its light `success`, no buttons.
    Done,
}

impl Transfer {
    /// What the question says before the server's name.
    pub const ASK_BEFORE_HOST: &'static str = "Set up bateri on ";

    /// The question of the first connection, which is the whole of its row (the server's name is
    /// in it, in the mark's colour, not a head of its own): what is done, then why it is worth
    /// it. It is [`Transfer::body`], and [`Self::ladder`] gives its two lengths.
    pub fn ask_words(host: &str) -> String {
        format!(
            "{}{host}? Terminals here keep running if the connection drops.",
            Self::ASK_BEFORE_HOST
        )
    }

    /// The line of the moment bateri is set up on the server, longest first.
    pub const DONE: [&'static str; 2] = [
        "\u{2713} Set up \u{b7} terminals here keep running",
        "\u{2713} Set up",
    ];

    /// The words the line may say, longest first; empty when it says [`Self::body`]. The
    /// question's are its two sentences, then the first alone: the row shows the first that
    /// fits, then drops the keys' names, and never the buttons.
    pub fn ladder(&self) -> Ladder<'_> {
        match self.kind {
            TransferKind::Ask => match self.body.split_once("? ") {
                Some((first, _)) => Ladder::of(&[&self.body, &self.body[..first.len() + 1]]),
                None if self.body.is_empty() => Ladder::of(&[]),
                None => Ladder::of(&[&self.body]),
            },
            TransferKind::Done => Ladder::of(&Self::DONE),
            TransferKind::Upload | TransferKind::Setup => Ladder::of(&[]),
        }
    }

    /// Whether the line has buttons at all.
    pub fn has_buttons(&self) -> bool {
        match self.kind {
            TransferKind::Upload => self.controls.items > 0,
            TransferKind::Ask | TransferKind::Setup => true,
            TransferKind::Done => false,
        }
    }
}

/// The words a [`Transfer`] line may say: at most two, longest first.
#[derive(Clone, Copy)]
pub struct Ladder<'a> {
    rungs: [&'a str; 2],
    len: usize,
}

impl<'a> Ladder<'a> {
    fn of(rungs: &[&'a str]) -> Self {
        let mut ladder = Ladder {
            rungs: [""; 2],
            len: rungs.len().min(2),
        };
        ladder.rungs[..ladder.len].copy_from_slice(&rungs[..ladder.len]);
        ladder
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The longest words.
    pub fn first(&self) -> Option<&'a str> {
        self.rungs[..self.len].first().copied()
    }

    /// The shortest words.
    pub fn last(&self) -> Option<&'a str> {
        self.rungs[..self.len].last().copied()
    }

    /// The words, longest first.
    pub fn iter(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.rungs[..self.len].iter().copied()
    }
}

impl Clone for Transfer {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    /// The reason for [`RemoteTarget::clone_from`]: the frame path copies the context
    /// every frame, so the strings' capacity must be kept.
    fn clone_from(&mut self, source: &Self) {
        self.host.clone_from(&source.host);
        self.mark = source.mark;
        self.body.clone_from(&source.body);
        self.tone = source.tone;
        self.lead = source.lead;
        self.controls = source.controls;
        self.progress = source.progress;
        self.kind = source.kind;
    }
}

/// The leading tone of the upload line's body ([`Transfer::tone`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferTone {
    /// Dim (`dim`): progress and cancel.
    #[default]
    Quiet,
    /// The foreground: a question that waits for the person.
    Plain,
    /// The theme's `success`: the queue finished.
    Success,
    /// The theme's `error`: the queue finished with an error.
    Error,
}

/// The state of the upload line's buttons: the labels and the
/// number of buttons are born from this ([`crate::dock`]'s layout).
///
/// The list's openness is **here**, with the line: the line is rewritten on
/// every refresh and if that state lived on a path of its own, either that
/// path or the refresh would overwrite the other. Its change goes through
/// [`crate::Session::set_transfer`]'s equality gate, so a frame is requested
/// only when the state changes. The button under the mouse is not: it is the
/// context row's one hover slot ([`DockContext::footer_hover`]), a field the
/// refresh does not write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferControls {
    /// The number of items visible in the list — finished, flowing and waiting.
    /// `0` → no buttons, `1` → only `Cancel`, more → `Show transfers (N)` +
    /// `Cancel all`.
    pub items: u16,
    /// The list (popover) is open: the list button is in the pressed tone; its label does not change.
    pub list_open: bool,
}

/// The job of one of the upload line's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferAction {
    /// Open the queue's list.
    List,
    /// Cancel the whole queue.
    Cancel,
}

/// A button's state in drawing: the tone of the fill and the border is `bt-gpu`'s
/// decision (alpha is a drawing state, not the palette's).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonState {
    #[default]
    Idle,
    /// Under the mouse.
    Hover,
    /// Pressed — today only the open list's button.
    Pressed,
}

/// The reconnect offer: the placeholder's host and mark, the line
/// ⏎ will send.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconnect {
    /// The dropped target's host, the key of its mark ([`RemoteTarget::host`]).
    pub host: String,
    /// The port the dropped target was given ([`RemoteTarget::port`]); `None`
    /// shows the bare host in the placeholder while ⏎ still sends the line,
    /// port and all.
    pub port: Option<u16>,
    /// The host's **resolved** mark; re-resolved when the list changes
    /// ([`ShellLog::set_host_rules`]).
    pub mark: HostMark,
    /// The escaped line to re-run ([`RemoteTarget::line`]).
    pub line: String,
}

impl Clone for Reconnect {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    /// The reason for [`RemoteTarget::clone_from`]: the frame path copies the context
    /// every frame, so the strings' capacity must be kept.
    fn clone_from(&mut self, source: &Self) {
        self.host.clone_from(&source.host);
        self.port = source.port;
        self.mark = source.mark;
        self.line.clone_from(&source.line);
    }
}

impl Reconnect {
    /// What the placeholder calls the dropped target ([`host_label`]).
    pub fn label(&self) -> Cow<'_, str> {
        host_label(&self.host, self.port)
    }
}

impl Clone for DockContext {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    fn clone_from(&mut self, source: &Self) {
        self.cwd.clear();
        self.cwd.push_str(&source.cwd);
        self.short_cwd.clear();
        self.short_cwd.push_str(&source.short_cwd);
        self.branch.clear();
        self.branch.push_str(&source.branch);
        // Capacity is kept: allocation happens only at the **edge** of the remote session
        // (`Option::clone_from` descends to `RemoteTarget::clone_from` on `Some`/`Some`).
        self.remote.clone_from(&source.remote);
        self.remote_label.clear();
        self.remote_label.push_str(&source.remote_label);
        self.remote_mark = source.remote_mark;
        self.remote_cwd.clear();
        self.remote_cwd.push_str(&source.remote_cwd);
        self.reconnect.clone_from(&source.reconnect);
        self.transfer.clone_from(&source.transfer);
        self.stats = source.stats;
        self.link = source.link;
        self.link_by.clone_from(&source.link_by);
        self.server = source.server;
        self.remote_setup = source.remote_setup;
        self.program.clone_from(&source.program);
        self.program_mark = source.program_mark;
        self.ports.clone_from(&source.ports);
        self.environment.clone_from(&source.environment);
        self.footer_hover = source.footer_hover;
    }
}

/// What the shell says of its environment at a prompt — the fields of
/// `8133;b` after the branch, as its variables hold them; an empty string for
/// an unset one.
///
/// **Raw, and resolved elsewhere**: `bt-shell` reads the files these name
/// ([`crate::Session::environment_request`]) and writes what the context row
/// shows ([`DockEnvironment`]). This side reads no file and runs nothing:
/// the report crosses the reader thread, and a `cd` into a slow mount must
/// not stall the stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ShellEnvironment {
    /// `VIRTUAL_ENV`: the active virtual environment's directory.
    pub virtual_env: String,
    /// `VIRTUAL_ENV_PROMPT`: the name the environment's `activate` puts in
    /// front of the prompt.
    pub virtual_env_prompt: String,
    /// `CONDA_PREFIX`: the active conda environment's directory.
    pub conda_prefix: String,
    /// `CONDA_PROMPT_MODIFIER`: what conda puts in front of the prompt —
    /// `(base) `, or empty when the user told conda not to (`changeps1`).
    pub conda_prompt: String,
    /// The `node` the shell would run here, as its own command lookup finds
    /// it; empty when there is none.
    pub node: String,
}

impl ShellEnvironment {
    /// The report's fields in wire order.
    fn fields(&self) -> [&String; 5] {
        [
            &self.virtual_env,
            &self.virtual_env_prompt,
            &self.conda_prefix,
            &self.conda_prompt,
            &self.node,
        ]
    }

    /// The report's fields in wire order, for the decoder.
    fn fields_mut(&mut self) -> [&mut String; 5] {
        [
            &mut self.virtual_env,
            &mut self.virtual_env_prompt,
            &mut self.conda_prefix,
            &mut self.conda_prompt,
            &mut self.node,
        ]
    }
}

impl Clone for ShellEnvironment {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    fn clone_from(&mut self, source: &Self) {
        for (field, from) in self.fields_mut().into_iter().zip(source.fields()) {
            field.clear();
            field.push_str(from);
        }
    }
}

/// The active environment as the context row shows it
/// ([`DockContext::environment`]): `(.venv) 3.12` at the head of the local
/// form, `node 22.11` after the branch.
///
/// **Text, already decided** ([`ProgramBar`]'s contract): `bt-shell` resolves
/// the shell's report ([`ShellEnvironment`]) against the files and writes
/// these strings; this side only lays them out (`dock::render_context`) —
/// which part drops first on a narrow row is the drawing's rule.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DockEnvironment {
    /// The active Python environments as their tools put them in front of
    /// the prompt — `(.venv)`, `(ml)`, `(.venv) (base)`; empty for none.
    /// Never shortened: a cut name reads as another environment.
    pub python: String,
    /// The version of the Python that runs, `3.12`; empty when unknown.
    pub python_version: String,
    /// The version of the `node` that runs here, `22.11`; empty outside a
    /// Node project, or when it cannot be read without running it.
    pub node: String,
    /// What the project asks for when [`Self::node`] does not satisfy it —
    /// `.nvmrc 22`; empty otherwise. Its presence is the warning.
    pub node_wanted: String,
}

impl DockEnvironment {
    /// Whether any of it shows.
    pub fn is_empty(&self) -> bool {
        self.python.is_empty() && self.node.is_empty()
    }

    fn fields(&self) -> [&String; 4] {
        [
            &self.python,
            &self.python_version,
            &self.node,
            &self.node_wanted,
        ]
    }
}

impl Clone for DockEnvironment {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    // The frame path copies the context once per frame: capacities stay.
    fn clone_from(&mut self, source: &Self) {
        for (field, from) in [
            &mut self.python,
            &mut self.python_version,
            &mut self.node,
            &mut self.node_wanted,
        ]
        .into_iter()
        .zip(source.fields())
        {
            field.clear();
            field.push_str(from);
        }
    }
}

/// What the environment's resolver works from
/// ([`crate::Session::environment_request`]): the shell's last report, the
/// directory it was made in and its generation, which the answer carries
/// back ([`crate::Session::set_environment`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvironmentRequest {
    pub generation: u64,
    pub cwd: String,
    pub reported: ShellEnvironment,
}

impl DockContext {
    /// The directory as the folder row says it ([`Self::short_cwd`]).
    pub(crate) fn shown_cwd(&self) -> &str {
        if self.short_cwd.is_empty() {
            &self.cwd
        } else {
            &self.short_cwd
        }
    }

    /// Uzak oturumun host'u; yerelde `None`. The **key** (marks, integration,
    /// saved passwords): what is shown is [`Self::remote_label`].
    pub fn remote_host(&self) -> Option<&str> {
        self.remote.as_ref().map(|target| target.host.as_str())
    }

    /// The remote session's name as the context line and the title show it
    /// ([`host_label`]); `None` locally.
    pub fn remote_label(&self) -> Option<&str> {
        self.remote.is_some().then_some(self.remote_label.as_str())
    }

    /// Deletes the remote state; `true` **if the title's input changed** (there was a
    /// host). The remote slot goes too: it is not the next session's directory.
    /// So does the program's guide bar: like the remote state it belongs to
    /// the command, and the same three marks end it.
    fn clear_remote(&mut self) -> bool {
        self.program = None;
        self.program_mark = HostMark::None;
        self.remote_cwd.clear();
        self.remote_setup = None;
        self.remote_mark = HostMark::None;
        self.remote_label.clear();
        // The load belongs to the host.
        self.stats = None;
        self.link = None;
        self.link_by.clear();
        self.server = false;
        self.remote.take().is_some()
    }
}

/// The two terminal modes of the PTY that say whether the remote session is
/// past its login: read from the master with `tcgetattr` by the
/// platform shell (`bt-shell-common::jobs::tty_modes`; `bt-core` has no
/// `libc`), decided here.
///
/// Measured (macOS, the master's `tcgetattr` gives the slave's flags): ssh's
/// host key question is canonical with echo, its password prompt canonical
/// without echo, the logged-in session neither (ssh's raw mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtyModes {
    /// `ICANON`.
    pub canonical: bool,
    /// `ECHO`.
    pub echo: bool,
}

impl TtyModes {
    /// Whether a program reads the keyboard itself: neither canonical nor
    /// echoing — a line editor (a REPL, an agent's prompt, ssh's session)
    /// takes every key as it comes. Both bits, because a password question
    /// turns echo off and keeps the line discipline, and a command that only
    /// prints or reads one line touches neither.
    pub fn raw(self) -> bool {
        !self.canonical && !self.echo
    }

    /// Whether these modes are a logged-in session's: raw ([`Self::raw`]).
    /// A question (host key, password, a passphrase) is canonical.
    pub fn logged_in(self) -> bool {
        self.raw()
    }
}

/// The remote session's kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteKind {
    #[default]
    Ssh,
    Mosh,
}

/// The remote session's target — what the probe found, as a whole.
///
/// ⌘T and reconnect **re-run** the same command: the host alone is not enough
/// (without port, `-i`, `-J` a second connection cannot be made). `bt-core` sees
/// no pid or `libc`, what is carried is a string; the escaping rule is
/// `bt-shell`'s too (`quote`), only its result ([`Self::line`]) sits here.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemoteTarget {
    /// As the user typed it (`prod`, `deploy@10.0.0.5`); the `ssh://` scheme and the
    /// port are dropped. The **key** of everything about the host (its mark, the
    /// integration decision, the saved password, the preview folder): the port is
    /// not part of it, and what is shown is [`Self::label`].
    pub host: String,
    /// The port the user named on the command line (`-p`, `-o Port`, the
    /// `ssh://` form), `None` if they named none or mosh. A `Port` in
    /// `~/.ssh/config` is not known here.
    pub port: Option<u16>,
    pub kind: RemoteKind,
    /// The argv to re-run — for ssh the local forwardings (`-L -R -D`), `-M` and `-f`
    /// are stripped; for mosh `mosh` + the script's arguments.
    pub argv: Vec<String>,
    /// [`Self::argv`] as a readable line, escaped for the shell.
    pub line: String,
}

#[cfg(test)]
impl RemoteTarget {
    /// The tests' target: `ssh {host}`.
    pub(crate) fn ssh(host: &str) -> Self {
        Self {
            host: host.to_owned(),
            port: None,
            kind: RemoteKind::Ssh,
            argv: vec!["ssh".to_owned(), host.to_owned()],
            line: format!("ssh {host}"),
        }
    }
}

impl RemoteTarget {
    /// The name every surface shows for the target — the context line, the
    /// title, the reconnect placeholder, the transfer line and the transfer
    /// texts ([`host_label`]).
    pub fn label(&self) -> Cow<'_, str> {
        host_label(&self.host, self.port)
    }
}

/// ssh's own default; a target on it shows no port.
const DEFAULT_SSH_PORT: u16 = 22;

/// A host as shown, with the port when the user asked for one other than 22:
/// `prod`, `10.0.0.5:2222`, `deploy@10.0.0.5:2222`. An IPv6 address is
/// bracketed once it has a port, as it is written in a URI
/// (`deploy@[::1]:2222`), since the port's colon would join the address's.
///
/// The one place that spells the port; the key stays the bare host
/// ([`RemoteTarget::host`]).
pub(crate) fn host_label(host: &str, port: Option<u16>) -> Cow<'_, str> {
    let Some(port) = port.filter(|port| *port != DEFAULT_SSH_PORT) else {
        return Cow::Borrowed(host);
    };
    let (user, name) = host.split_at(host.rfind('@').map_or(0, |at| at + 1));
    if name.contains(':') && !name.starts_with('[') {
        Cow::Owned(format!("{user}[{name}]:{port}"))
    } else {
        Cow::Owned(format!("{user}{name}:{port}"))
    }
}

impl Clone for RemoteTarget {
    fn clone(&self) -> Self {
        let mut fresh = Self::default();
        fresh.clone_from(self);
        fresh
    }

    /// The frame path takes the context every frame with `clone_from`: the default of
    /// a derived `Clone` (`*self = source.clone()`) would reallocate the argv and two
    /// strings every frame. `Vec<String>::clone_from` keeps the elements' capacity.
    fn clone_from(&mut self, source: &Self) {
        self.host.clone_from(&source.host);
        self.port = source.port;
        self.kind = source.kind;
        self.argv.clone_from(&source.argv);
        self.line.clone_from(&source.line);
    }
}

/// The remote shell's directory as its **title** says it, the fallback when it
/// sends no OSC 7 (user decision 2026-10-02): Debian's and Ubuntu's stock
/// `.bashrc` sets the title to `user@host: dir` at every prompt, so the title
/// follows `cd`; oh-my-zsh's `termsupport` sets `user@host:dir` (`%n@%m:%~`, no
/// space), so the space after the colon is optional. Only that shape counts and
/// the directory must be absolute or `~`-rooted; anything else (vim's title, a
/// free-form one) is `None` and the remote folder stays unknown.
pub(crate) fn title_directory(title: &str) -> Option<&str> {
    stock_title(title).map(|(_, dir)| dir)
}

/// The host and the directory of a shell's stock title ([`title_directory`]'s shape).
fn stock_title(title: &str) -> Option<(&str, &str)> {
    let (who, dir) = title.split_once(':')?;
    let dir = dir.strip_prefix(' ').unwrap_or(dir);
    let (user, host) = who.split_once('@')?;
    let plain = |part: &str| {
        !part.is_empty()
            && !part
                .chars()
                .any(|c| c.is_whitespace() || c == ':' || c == '@')
    };
    let dir = dir.trim_end();
    (plain(user) && plain(host) && (dir.starts_with('/') || dir == "~" || dir.starts_with("~/")))
        .then_some((host, dir))
}

/// `path` as a person says it: the home directory as `~`, below it `~/rest`, anything else whole.
/// A home with no components of its own (`/`) shortens nothing. The one rule for the dock's folder
/// row, the summary card and the command palette.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    let rest = home
        .filter(|home| home.is_absolute() && home.components().count() > 1)
        .and_then(|home| path.strip_prefix(home).ok());
    match rest {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

/// A pane's name ([`title_of`]). A pane's header says `who` alone, because the dock's folder row
/// under it says where; a tab's row and every other list say both ([`Self::whole`]), with the place
/// a step quieter where the type allows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneTitle {
    /// What runs there: a program's own title or the shell's name; empty on a server whose shell
    /// has not been named, where the place says everything.
    pub who: String,
    /// Where, when only the shell has spoken: its folder's name, on a server the server's and then
    /// the folder's.
    pub place: Option<String>,
    /// The server the pane stands on, as shown; `None` on this computer. A tab's row says
    /// [`Self::place`] in the server's colour, and a program's title with the server in its tip.
    pub server: Option<String>,
}

impl PaneTitle {
    fn only(who: String) -> Self {
        Self {
            who,
            place: None,
            server: None,
        }
    }

    /// The name in one line.
    pub fn whole(&self) -> String {
        match &self.place {
            Some(place) if self.who.is_empty() => place.clone(),
            Some(place) => format!("{} {place}", self.who),
            None => self.who.clone(),
        }
    }

    /// How many bytes at the end of [`Self::whole`] are the place, with the space before it.
    pub fn place_len(&self) -> usize {
        match &self.place {
            Some(place) if self.who.is_empty() => place.len(),
            Some(place) => place.len() + 1,
            None => 0,
        }
    }

    /// What a pane's header says: what runs there, or on a server whose shell has not been named
    /// the place.
    pub fn head(&self) -> String {
        if self.who.is_empty() {
            self.whole()
        } else {
            self.who.clone()
        }
    }

    /// What a group made for this tab is named after ([`Self::whole`] would name it `zsh api`):
    /// where it stands, the server rather than the server's folder, else what runs there.
    pub fn group_seed(&self) -> &str {
        match (&self.place, &self.server) {
            (Some(_), Some(server)) => server,
            (Some(place), None) => place,
            (None, _) => &self.who,
        }
    }
}

/// What [`title_of`] is told of the place it runs in.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Here<'a> {
    /// The name of the shell at the pane's prompt; `None` while a command runs, and in a pane
    /// whose program is not the login shell.
    pub(crate) shell: Option<&'a str>,
    /// The name of the shell in front of the terminal a server keeps for this pane, as the server
    /// says it; `None` for a plain `ssh`, which has no such word, and while a program is in front.
    pub(crate) server_shell: Option<&'a str>,
    /// Our remote shell is at its prompt: no program is in front on the server, and a title that is
    /// not the shell's own is one a program left behind.
    pub(crate) server_prompt: bool,
    /// The title the pane had when its remote session began: the local shell's, the prompt's or the
    /// command's own (`ssh rasp`, as oh-my-zsh and others name what runs). Nothing replaces it while
    /// the server's shell sets no title, and a program there that saved it brings it back as it
    /// leaves (`CSI 23 t`), so it is known by what it says.
    pub(crate) before_remote: Option<&'a str>,
}

/// The last component of a directory; the home directory itself is `~`, and `~` and `/` stay as
/// they are.
fn folder_of(dir: &str, home: Option<&Path>) -> String {
    let path = Path::new(dir);
    if home.is_some_and(|home| home == path) {
        return "~".to_owned();
    }
    match path.file_name() {
        Some(name) if dir != "~" => name.to_string_lossy().into_owned(),
        _ => dir.to_owned(),
    }
}

/// A pane's name — priority order:
///
/// 1. **The application's OSC 0/2 title** (vim, ssh, Claude Code, a command's name as oh-my-zsh
///    sets it). An empty title is ignored: `\e]2;\a` is not a title, it would leave the tab
///    nameless.
/// 2. **The shell's own name and its folder** (`zsh bateri-term`), when nothing but the shell has
///    spoken: no title, or its stock `user@host:dir` ([`stock_title`]), which every prompt of
///    oh-my-zsh and Debian's bash sends and which says nothing of the pane a tab's narrow row can
///    show. The folder is the last component (OSC 7, or the title's own directory); the home
///    directory itself is `~`, the root `/`.
/// 3. Without a shell's name (a command runs, the pane's program is not the login shell): the
///    folder alone, else `bateri`.
///
/// **While a remote session is active** (`remote` = the target as shown, [`host_label`]) the local
/// directory is never consulted. A program's title is itself, and [`PaneTitle::server`] says where
/// it runs: a tab's tile carries that as a dot, since the dock goes away on the alternate screen
/// (vim on the remote). With nothing but the shell having spoken the place is the server's name,
/// `{host}` (`{host}:{port}` for a port the user named), then the folder a stock title says, none at
/// the server's home; the shell's name stands before it when it is known. **Only a remote session
/// says a pane is on another computer.** The name in a stock title says nothing of it: a computer's
/// name follows the network it is on, so a shell at its prompt can name this computer in a way it
/// no longer answers to.
///
/// Pure and fed from four slots; the reader is [`crate::Session::pane_title`]. The home directory is
/// an argument, because this crate reads no environment — the application supplies the value
/// ([`crate::SessionOptions::home`]).
pub(crate) fn title_of(
    osc_title: Option<&str>,
    cwd: Option<&str>,
    home: Option<&Path>,
    remote: Option<&str>,
    here: Here<'_>,
) -> PaneTitle {
    let osc_title = osc_title.filter(|title| !title.trim().is_empty());
    let away = |host: &str, dir: &str, shell: Option<&str>| PaneTitle {
        who: shell.unwrap_or_default().to_owned(),
        place: Some(if dir == "~" {
            host.to_owned()
        } else {
            format!("{host} · {}", folder_of(dir, None))
        }),
        server: Some(host.to_owned()),
    };
    if let Some(host) = remote {
        let said = osc_title.filter(|title| here.before_remote != Some(*title));
        return match said.map(|title| (title, stock_title(title))) {
            Some((_, Some((_, dir)))) => away(host, dir, here.server_shell),
            Some((title, None)) if !here.server_prompt => PaneTitle {
                server: Some(host.to_owned()),
                ..PaneTitle::only(title.to_owned())
            },
            _ => away(host, "~", here.server_shell),
        };
    }
    let stock = osc_title.and_then(stock_title);
    if let (Some(title), None) = (osc_title, stock) {
        return PaneTitle::only(title.to_owned());
    }
    // The shell's own word first: a stock title can be one a server left when its session ended.
    let folder = cwd
        .filter(|cwd| !cwd.is_empty())
        .or(stock.map(|(_, dir)| dir))
        .map(|dir| folder_of(dir, home));
    match (here.shell, folder) {
        (Some(shell), place) => PaneTitle {
            who: shell.to_owned(),
            place,
            server: None,
        },
        (None, Some(folder)) => PaneTitle::only(folder),
        (None, None) => PaneTitle::only("bateri".to_owned()),
    }
}

/// The mirror's current state — the single answer to whether the dock is drawn.
///
/// `Unavailable` is a separate variant, **not** inside `Idle`: the two do not
/// show the same thing. In `Idle` there is no line to draw (ZLE is not editing),
/// in `Unavailable` there **is one but we cannot show it** — and the difference
/// decides the suppression decision: a line we cannot show must stay on
/// the grid, otherwise the user sees what they typed nowhere. A `Skip` arm
/// not signaling the caller is exactly what produced this symptom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockStatus {
    /// ZLE is not editing a line: no mirror ever arrived or `line-finish` arrived.
    #[default]
    Idle,
    /// The fields are fresh and valid.
    Live,
    /// A mirror arrived but could not be read, or a line read from the grid
    /// is too tall to be read; the fields are **empty**.
    Unavailable(DockFault),
    /// The mirror was **read and is valid**, but the display carries a control
    /// character the dock **does not draw** (the `\x01` of `Ctrl-V Ctrl-A`): the dock
    /// would leave that column blank, while ZLE prints a readable `^A` on the grid.
    ///
    /// The data is sound, the **surface is narrow**; a line we cannot show and its
    /// caret stay on the grid. (Until multi-line input it had a sibling, a display with line
    /// breaks, `Multiline`; it was removed when the dock learned to draw multiple
    /// lines, and `\n` is not counted as a control character by this arm.)
    /// Before this arm arrived, the fate of a control character was left to the
    /// freshness gate's **coincidence**: if `^A` was the last character of the line
    /// the two sides did not match and the line stayed on the grid, but if it was in
    /// the middle (`\x01foo`) both sides said `'o'`, the gate passed and the line went
    /// to the dock — `^A`'s column was blank, so the user saw what they typed
    /// **nowhere**. The arm makes the decision independent of position.
    ///
    /// **Tab is outside this arm** and the reason is information: a tab says nothing,
    /// the blank column in the dock is not a loss — it opens into blank on the grid
    /// too. Without the exception a Ctrl-V Tab line would fall from the dock to the
    /// grid.
    ///
    /// **The return rule is automatic:** the state is recomputed on every mirror
    /// payload, so when the control character is deleted the next mirror is `Live`.
    /// It has to depend on the line's shape, not on the keystroke — if it said
    /// "return on the next key" the caret would go back and forth between the grid and
    /// the dock. **The arm's lifetime is tied to a placeholder**: the day the dock
    /// draws a control character as `^X`, like zsh, this arm is deleted.
    Control,
}

/// Why the line could not be read.
///
/// The three are separate, because they say different things: `Overflow` that
/// the limit is narrow (and the limit is a design number derived in
/// [`DOCK_PAYLOAD_LIMIT`]'s doc), `Malformed` that the channel is corrupt,
/// `Tall` that the line outgrew the screen it is read from. If reduced to a
/// single variant the answer to "do I need to raise the limit" would be lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockFault {
    /// The payload exceeded [`DOCK_PAYLOAD_LIMIT`].
    Overflow,
    /// The payload could not be decoded: field count, base64 or UTF-8.
    Malformed,
    /// A line read from the grid ([`ShellLog::dock_grid`]) is taller than the
    /// screen, so its top is out of the frame's reach
    /// ([`crate::grid_input::Unlocated::Taller`]).
    Tall,
}

/// One record of `region_highlight`: a range of the display and its style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Highlight {
    /// The start of the range, as a **character** offset.
    ///
    /// The space is single and normalized: offsets are counted from the start of the
    /// string `PREDISPLAY ++ BUFFER ++ POSTDISPLAY`. zsh uses two spaces — if the
    /// record starts with `P` the offset is from the start of `PREDISPLAY`, otherwise
    /// from the start of `BUFFER` (`zshzle(1)`, `region_highlight`) — and merging
    /// them on **this** side of the boundary frees the drawing side from knowing
    /// `PREDISPLAY`'s length: what crosses the boundary is decoded.
    pub start: usize,
    /// The end of the range, exclusive.
    pub end: usize,
    pub style: HighlightStyle,
}

/// A range's style — the half of zsh's "character highlighting" specification
/// that we recognize.
///
/// An unrecognized component (`blink`, `dim`, an unknown name) **drops silently**,
/// it does not drop the record: the mirror's job is to carry what the user sees,
/// and to stumble on an attribute we do not recognize and leave the whole range
/// colorless would be to lose the information entirely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HighlightStyle {
    pub fg: Option<HighlightColor>,
    pub bg: Option<HighlightColor>,
    pub bold: bool,
    pub underline: bool,
    /// `standout` — zsh's reverse video; the counterpart of SGR 7.
    pub standout: bool,
    /// Italic. zsh's `region_highlight` has no such word, so the mirror never
    /// sets it; the grid source ([`ShellLog::dock_grid`]) does, because the
    /// cells it reads carry SGR 3.
    pub italic: bool,
}

/// The color of a style component; it is **not** bound to the theme here.
///
/// Resolution is in `frame()`, when the [`crate::Theme`] is in hand: the color
/// space is linearized as it crosses the boundary and
/// this module has no theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightColor {
    /// 0–255; the first 16 are the theme's [`crate::Theme::ansi`], above that the 256-color cube.
    Indexed(u8),
    /// `#rrggbb` → `0xRRGGBB`.
    Rgb(u32),
}

/// The minimum number of blocks the ledger will hold.
///
/// The ceiling derives from `scrollback` (below) and that **can be zero**: even
/// in a session that keeps no scrollback, the color of the blocks on screen is
/// needed. That is why the floor exists, and it is a **design constant**, not a
/// measurement (the precedent is [`PAYLOAD_LIMIT`]): far above a screenful of
/// prompts even in the largest reasonable window.
const BLOCK_LOG_FLOOR: usize = 256;

/// The `block identity → fate` ledger; a fixed ring.
///
/// **No eviction signal is awaited** and this is not a deficiency but an absence
/// of data: when the anchor's row is reset on the grid it drops silently and
/// alacritty does not publish that. The ring therefore solves eviction **by
/// design** — by overwriting the oldest.
///
/// Identities are **incremented one by one** by the shell, so the ring always
/// holds a contiguous range of identities and lookup is index arithmetic; a linear
/// scan would be multiplied by the number of visible blocks per frame.
///
/// **The ceiling derives from `scrollback`** and is not a fixed number: since at
/// least one row (the prompt) falls to each block, that is the upper bound on the
/// number of blocks that can be visible in scrollback. If a fixed ceiling were
/// chosen it would either fall below scrollback and leave still-on-screen blocks
/// colorless or hold space for nothing. 16 bytes per record: 160 KB at the
/// default 10,000 rows. (It used to be 8 bytes; [`Outcome::Finished`] took the
/// elapsed time next to the exit code, then both variants the start's time of
/// day. The number is tied to the `const` assert next to [`Outcome`] — a budget
/// that was written but not verified would silently go stale exactly on this
/// line.)
///
/// **Known limit:** the ceiling is set when the session is born; if `scrollback`
/// is enlarged live the ring does not grow and as many old blocks as the
/// difference lose their color — the stripe is **not drawn**, not drawn wrongly.
#[derive(Clone)]
pub(crate) struct BlockLog {
    /// `entries[i]` is the fate of the block whose identity is `first + i`.
    entries: VecDeque<Outcome>,
    /// The identity of `entries[0]`; meaningless while the ledger is empty.
    first: u32,
    capacity: usize,
    /// Which picture of the ledger this is ([`LedgerRevision`]): renewed by
    /// every change a stripe can see.
    revision: u64,
}

/// The source of [`BlockLog::revision`]: one counter for the process, so two
/// ledgers — a fresh one and the one it replaced — never share a revision
/// whatever they hold.
static REVISIONS: AtomicU64 = AtomicU64::new(0);

/// A revision no ledger has had.
fn next_revision() -> u64 {
    REVISIONS.fetch_add(1, Ordering::Relaxed) + 1
}

/// What one walk of a ledger found for the command memory ([`BlockLog::ran_since`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Walk {
    /// The identities that ran, oldest first.
    pub(crate) ids: Vec<u32>,
    /// Where the next walk starts once all of `ids` are taken.
    pub(crate) end: u32,
    /// The counter had restarted: what the memory holds of this ledger is another shell's.
    pub(crate) reset: bool,
}

/// Where the command memory's walks ended ([`ShellLog::fresh_commands`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursors {
    pub(crate) local: Option<u32>,
    pub(crate) remote: Option<(RemoteShell, u32)>,
}

/// The commands the ledgers hold that the memory has not read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fresh {
    pub(crate) local: Walk,
    /// Our remote shell's ledger, when one is on.
    pub(crate) remote: Option<(RemoteShell, Walk)>,
    /// Where the newest local command was started.
    pub(crate) cwd: String,
}

impl BlockLog {
    pub(crate) fn new(scrollback: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            first: 0,
            capacity: Self::capacity_for(scrollback),
            revision: next_revision(),
        }
    }

    /// The ledger changed in a way a stripe can see: a new revision
    /// ([`LedgerRevision`]).
    fn touch(&mut self) {
        self.revision = next_revision();
    }

    /// Deriving the ceiling from `scrollback` — the **single** source of
    /// [`BlockLog::new`] and [`BlockLog::set_capacity`].
    ///
    /// If it were written separately in two places, the floor (`BLOCK_LOG_FLOOR`)
    /// could be forgotten in one and a live-shrunk `scrollback` could bring the
    /// ledger down to zero.
    fn capacity_for(scrollback: usize) -> usize {
        scrollback.max(BLOCK_LOG_FLOOR)
    }

    /// When `scrollback` changes at save time, it moves the ceiling too.
    ///
    /// The ceiling used to be set only when the session was born and `scrollback` is
    /// a **live-applied** setting: the excess of an enlarged history stayed colorless
    /// (found in review). On shrinking, the excess is dropped from the
    /// oldest — the ring's own eviction rule, no second policy.
    fn set_capacity(&mut self, scrollback: usize) {
        self.capacity = Self::capacity_for(scrollback);
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
            self.first = self.first.wrapping_add(1);
            self.touch();
        }
    }

    /// Empties the ledger; the ceiling stays.
    fn clear(&mut self) {
        self.entries.clear();
        self.first = 0;
        self.touch();
    }

    /// Writes the block opened with `A` into the ledger.
    fn start(&mut self, id: u32) {
        self.touch();
        // An identity inside the range being opened a second time: we reopen the block,
        // we do not delete the ledger. The ones after it are now invalid — those
        // identities are left over from a previous round.
        if let Some(at) = self.index_of(id) {
            self.entries.truncate(at + 1);
            self.entries[at] = Outcome::Pending { started: 0 };
            return;
        }
        // If it is not contiguous the ledger cannot interpret this identity and carrying
        // the old one would show the blocks of two separate counters in one range.
        //
        // **Both are defensive arms.** Our counter is monotonic across the shell
        // instance and `exec zsh` does not "reset" it: `.zshrc` calls `__bateri_restore`
        // before the first prompt, so the reborn shell inherits the user's `ZDOTDIR`,
        // never loads the wrapper and prints not a single mark. The way to land here
        // would be a `bt_block=` we did not print — that is the second reason the field
        // is ours alone.
        if self.entries.is_empty() || id != self.first.wrapping_add(self.entries.len() as u32) {
            self.entries.clear();
            self.first = id;
        }
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
            self.first = self.first.wrapping_add(1);
        }
        self.entries.push_back(Outcome::Pending { started: 0 });
    }

    /// Stamps the start of the block `C` started: the ledger's last record,
    /// if it is still open and unstamped.
    ///
    /// **Open:** a `C` after an identity-less `A` finds the previous block
    /// finished as the last record, and that block's time is not this
    /// command's. **Unstamped:** the first `C` wins, the clock's rule
    /// ([`BlockTrack::command`]) — a second integration's `C`, or one from the
    /// `^C` arm of its `precmd`, does not move the start.
    fn stamp(&mut self, started: u32) {
        if let Some(Outcome::Pending { started: slot @ 0 }) = self.entries.back_mut() {
            *slot = started;
        }
    }

    /// Processes the code and duration of the block closed with `D`; an identity not
    /// in the ledger is ignored. The start stays what `C` stamped.
    fn finish(&mut self, id: u32, exit: Option<i32>, elapsed_ms: u32) {
        if let Some(at) = self.index_of(id) {
            self.touch();
            let (Outcome::Pending { started } | Outcome::Finished { started, .. }) =
                self.entries[at];
            self.entries[at] = Outcome::Finished {
                exit,
                elapsed_ms,
                started,
            };
        }
    }

    /// A **not running** block's stripe — the one table of "unknown is not
    /// drawn" ([`ShellLog::stripe`]): `Pending`, an unreadable code and an id
    /// the ledger lost are `None`.
    fn finished_stripe(&self, id: u32) -> Option<Stripe> {
        match self.get(id)? {
            Outcome::Finished { exit: Some(0), .. } => Some(Stripe::Success),
            Outcome::Finished { exit: Some(_), .. } => Some(Stripe::Error),
            Outcome::Finished { exit: None, .. } | Outcome::Pending { .. } => None,
        }
    }

    /// The block's fate; `None` if not in the ledger, and in that state the stripe is not drawn.
    fn get(&self, id: u32) -> Option<Outcome> {
        self.index_of(id).map(|at| self.entries[at])
    }

    /// The block the ledger **opened most recently**; `None` while the ledger is empty.
    ///
    /// Since identities are contiguous and increasing, the last record is the last
    /// `A` — the single answer to "which block is running" ([`BlockTrack::running`]).
    fn last(&self) -> Option<(u32, Outcome)> {
        let at = self.entries.len().checked_sub(1)?;
        Some((self.first.wrapping_add(at as u32), self.entries[at]))
    }

    /// The blocks that **ran** from `from` on, oldest first — the command memory's walk
    /// ([`Walk`]). `from` is where the last walk ended; `None`, an identity the ring has
    /// dropped or one past its end (the counter restarted: `reset`) start from the oldest.
    ///
    /// A block that ran is one whose start was stamped or whose duration was seen: a prompt
    /// answered with nothing is not a command. The **newest** block that did not run is the
    /// prompt the user is typing at — it may become a command, so the walk ends before it.
    fn ran_since(&self, from: Option<u32>) -> Walk {
        let len = self.entries.len();
        let Some((last, _)) = self.last() else {
            return Walk {
                ids: Vec::new(),
                end: from.unwrap_or(0),
                reset: false,
            };
        };
        let (mut at, reset) = match from {
            None => (0, false),
            Some(from) => match from.checked_sub(self.first) {
                None => (0, false),
                Some(behind) if behind as usize <= len => (behind as usize, false),
                Some(_) => (0, true),
            },
        };
        let mut ids = Vec::new();
        let mut end = last.wrapping_add(1);
        while at < len {
            let id = self.first.wrapping_add(at as u32);
            let ran = match self.entries[at] {
                Outcome::Pending { started } => started != 0,
                Outcome::Finished {
                    started,
                    elapsed_ms,
                    ..
                } => started != 0 || elapsed_ms > 0,
            };
            if ran {
                ids.push(id);
            } else if at + 1 == len {
                end = id;
            }
            at += 1;
        }
        Walk { ids, end, reset }
    }

    /// The identity's place in the ring; an identity outside the range is `None`.
    ///
    /// `checked_sub`: a block that dropped past the ceiling (identity smaller than
    /// `first`) must not wrap around to the end of the ring.
    fn index_of(&self, id: u32) -> Option<usize> {
        let at = id.checked_sub(self.first)? as usize;
        (at < self.entries.len()).then_some(at)
    }
}

/// The ledgers' copy the quit-time snapshot resolves anchors with
/// ([`ShellLog::saved_stripes`]).
pub(crate) struct SavedStripes {
    local: BlockLog,
    remote: Option<(RemoteShell, BlockLog)>,
    running: RunningBlocks,
}

impl SavedStripes {
    /// The colour a saved anchor carries; `None` → the row is saved without
    /// one. A block **running** at quit is `None` too: the command dies with
    /// the shell, `accent` would claim it still runs and there is no neutral
    /// role — "unknown is not drawn".
    pub(crate) fn stripe(&self, key: BlockKey) -> Option<Stripe> {
        if self.running.is(key) {
            return None;
        }
        match key {
            BlockKey::Local(id) => self.local.finished_stripe(id),
            BlockKey::Remote { shell, id } => self
                .remote
                .as_ref()
                .filter(|(saved, _)| *saved == shell)
                .and_then(|(_, blocks)| blocks.finished_stripe(id)),
            BlockKey::Saved { stripe, .. } => Some(stripe),
        }
    }
}

/// One shell's block trail: the phase, the running command's clock and the
/// ledger — the triple a stripe, a counter and "which block is running" are
/// read from.
///
/// **Two instances** ([`ShellLog::local`], [`ShellLog::remote`]): our remote
/// shell's marks drive the same rules on their own trail, so the remote rows
/// get stripes and counters while the local phase (the dock's caret, the
/// clock, the remote session) stays the `ssh` command's. The rules are the
/// local ones, written once: the first `C` plants the clock, `A` resets it,
/// only an identified `D` consumes it.
pub(crate) struct BlockTrack {
    /// The shell's current state; `None` = no mark yet.
    pub(crate) state: Option<ShellState>,
    /// The start instant of the running command; `None` while no command is running.
    ///
    /// **A single field, not per block:** only one command runs at a time, because
    /// between `C` and `D` the shell does not print the next prompt. Putting an
    /// `Instant` in every ledger entry would be a dead cost paid per tab in a
    /// 10,000-line scrollback.
    ///
    /// `Instant`, not system time: even if the user changes the clock or daylight
    /// saving passes, the duration does not run backwards ([`RunClock`]).
    pub(crate) running_since: Option<RunClock>,
    pub(crate) blocks: BlockLog,
}

/// The running command's clock: an `Instant` and how long the command had
/// already run when this process took it over. A carried command crosses
/// with its wall-clock start ([`Carried`]) and an `Instant` cannot be set
/// back by any amount — macOS' does not count sleep, so a night spent
/// closed (a quit with `keep_running = "quit"`) can be more than it can
/// subtract, and the counter would silently go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunClock {
    since: Instant,
    before: Duration,
}

impl RunClock {
    /// A command starting now.
    fn now() -> Self {
        Self::ran_for(Duration::ZERO)
    }

    /// A command that has run for `ran` already.
    pub(crate) fn ran_for(ran: Duration) -> Self {
        Self {
            since: Instant::now(),
            before: ran,
        }
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.before.saturating_add(self.since.elapsed())
    }
}

impl BlockTrack {
    fn new(scrollback: usize) -> Self {
        Self {
            state: None,
            running_since: None,
            blocks: BlockLog::new(scrollback),
        }
    }

    /// Forgets the trail (a new remote shell); the ledger keeps its ceiling.
    fn clear(&mut self) {
        self.state = None;
        self.running_since = None;
        self.blocks.clear();
    }

    /// The first mark **creates** the state.
    fn state(&mut self) -> &mut ShellState {
        self.state.get_or_insert(ShellState {
            phase: ShellPhase::Prompt,
            last_exit: None,
        })
    }

    /// `A`: the prompt; an identified one opens the block.
    ///
    /// **The clock's second reset point and a defensive arm.** If the prompt is
    /// being printed no command is running, so the clock here is stale by
    /// definition. If only `D` consumed it, a lost `D` (an OSC cut halfway, an
    /// identity-less close) would leave the clock standing and the **next**
    /// block's `D` would consume it: an instant command would look like it took
    /// "4m 12s" (found in review). The reset's direction is safe — the
    /// worst case is the counter never appearing, not a made-up duration.
    fn prompt(&mut self, id: Option<u32>) {
        self.state().phase = ShellPhase::Prompt;
        self.running_since = None;
        if let Some(id) = id {
            self.blocks.start(id);
        }
    }

    /// `C`: the command runs. Where the clock is planted: `C` says the command
    /// **started running**; the printing of the prompt or the time the user
    /// spent typing must not enter the counter.
    ///
    /// **The first `C` wins, later ones do not overwrite.** The user's shell may
    /// have a second OSC 133 source (iTerm2's `~/.iterm2_shell_integration.zsh`,
    /// VS Code, Ghostty) and it prints `C` too — measured, on the user's machine
    /// **two** `C`s arrive per command. If we overwrote, the duration would start
    /// from the second mark; worse, a `C` arriving mid-command (the ^C arm of
    /// iTerm2's `precmd`) would reset the clock. The only place for resetting is
    /// the prompt (`A`).
    ///
    /// The block's start (its time of day, [`Outcome::Finished`]'s `started`)
    /// is stamped where the clock is planted, but **once per block**: an
    /// identity-less `A` resets the clock and the next `C` plants it again,
    /// while the start stays the command's first `C` ([`BlockLog::stamp`]).
    fn command(&mut self) {
        self.state().phase = ShellPhase::Running;
        if self.running_since.is_none() {
            self.running_since = Some(RunClock::now());
            self.blocks.stamp(wall_secs());
        }
    }

    /// `D`: the command ended.
    ///
    /// We refresh the code **in every state**: filling an unreadable code with
    /// the old one would be labeling the finished command with someone else's
    /// code.
    ///
    /// **The clock is consumed only by an identified `D`**: an identity-less `D`
    /// cannot write into the ledger, and if it consumed the clock anyway the
    /// duration we measured would **go to waste**. This is not hypothetical, it
    /// was measured on the user's machine: with iTerm2's shell integration
    /// installed every command produces two `D`s — first its identity-less one,
    /// then ours; the identity-less one took the clock, ours found it empty and
    /// the duration was written as **zero** ("the duration does not show when it
    /// finishes"). `take` is still mandatory but inside the identity: if it
    /// remained, between two commands (the `Finished` phase, which contains a
    /// `git` fork) a finished command would still be counted as running.
    fn end(&mut self, exit: Option<i32>, id: Option<u32>) {
        let state = self.state();
        state.phase = ShellPhase::Finished;
        state.last_exit = exit;
        if let Some(id) = id {
            let elapsed = self
                .running_since
                .take()
                .map_or(0, |since| millis(since.elapsed()));
            self.blocks.finish(id, exit, elapsed);
        }
    }

    /// The identity of the **running** block; `None` if no command is running.
    ///
    /// Two conditions together: the phase is `Running` **and** the ledger's last
    /// record is still open. Without the second, a `C` arriving after an
    /// identity-less `A` would put the phase in `Running`, while the ledger's last
    /// record would be the previous (finished) block and that block would be
    /// painted as if running.
    fn running(&self) -> Option<u32> {
        if self.state?.phase != ShellPhase::Running {
            return None;
        }
        match self.blocks.last()? {
            (id, Outcome::Pending { .. }) => Some(id),
            (_, Outcome::Finished { .. }) => None,
        }
    }

    /// [`ShellLog::stripe`] on this trail; `running`: `id` is this trail's
    /// running block.
    fn stripe(&self, id: u32, running: bool) -> Option<Stripe> {
        if running {
            return Some(Stripe::Running);
        }
        self.blocks.finished_stripe(id)
    }

    /// [`ShellLog::duration`] on this trail; `running` as in [`Self::stripe`].
    fn duration(&self, id: u32, running: bool) -> Option<Duration> {
        if running {
            // A running block but no clock: half of the integration arrived (`A` is
            // there, `C` is not). No counter instead of a made-up duration.
            return self.running_since.map(|since| since.elapsed());
        }
        match self.blocks.get(id)? {
            Outcome::Finished { elapsed_ms, .. } => Some(Duration::from_millis(elapsed_ms.into())),
            Outcome::Pending { .. } => None,
        }
    }
}

/// Mouse selection in the dock's input line: the two ends, the step
/// and the resolved range — in **character indices of the selectable text**,
/// `PREBUFFER ++ BUFFER` (`dock::selectable`).
///
/// **It lives next to the mirror, not in it** ([`ShellLog::dock_selection`]). If
/// it were inside [`DockState`], the frame path's diff (`dock::change` /
/// `diff`) would compare it too and every drag step would `Reset` the typing
/// effects; moreover the scanner refreshes the mirror wholesale with `clone_from`
/// and would overwrite the selection on every keystroke. The selection is still
/// **tied** to the mirror: it is dropped when `BUFFER` or `PREBUFFER` changes
/// ([`ShellLog::apply_dock`]), because the indices would now point at another
/// text.
///
/// The range is resolved once when the ends change (`dock::selection_range`) and
/// stored here: the frame path searches no word, it only reads two numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DockSelection {
    /// The press point; drag and Shift+click do not move it.
    anchor: DockPoint,
    /// The drag's end.
    head: DockPoint,
    kind: SelectKind,
    /// `[start, end)`; `start == end` for an empty selection.
    range: (usize, usize),
    /// The mirror's clustering flag ([`DockState::cluster`]): the ends and the
    /// ⇧←/⇧→ step are on cluster boundaries. It travels with the
    /// selection, so extension does not ask for it again.
    cluster: bool,
}

impl DockSelection {
    /// `buffer` is the `BUFFER` the selection belongs to: the range is resolved against it.
    pub(crate) fn new(
        kind: SelectKind,
        anchor: DockPoint,
        head: DockPoint,
        buffer: &str,
        cluster: bool,
    ) -> Self {
        Self {
            anchor,
            head,
            kind,
            range: dock::selection_range(buffer, kind, anchor, head, cluster),
            cluster,
        }
    }

    /// Moves the end to `head`; anchor and step stay (drag, Shift+click).
    pub(crate) fn extended(self, head: DockPoint, buffer: &str) -> Self {
        Self::new(self.kind, self.anchor, head, buffer, self.cluster)
    }

    /// The selected range; `None` if empty — a click without a drag selects nothing.
    pub(crate) fn range(&self) -> Option<(usize, usize)> {
        (self.range.0 < self.range.1).then_some(self.range)
    }

    /// The boundary a **single click** without a drag falls on — the click-to-caret
    /// target. Only for an empty `Simple` selection: double and triple
    /// click do not move the caret. A mouse dragged and brought back to where it
    /// started also leaves an empty `Simple` and moves the caret — the behavior of
    /// text fields.
    pub(crate) fn click(&self) -> Option<usize> {
        (self.kind == SelectKind::Simple && self.range.0 == self.range.1).then_some(self.range.0)
    }

    /// ⇧← / ⇧→: moves the selection's **moving end** by one character;
    /// if there is no selection, it starts from `caret`. The result is always
    /// `Simple` — a selection started with a word or line step grows with a letter
    /// step on the keyboard (the behavior of text fields).
    ///
    /// The **moving end** is from the head's direction relative to the anchor: if it
    /// is to the left of the anchor, the range's start, otherwise its end. In an
    /// empty range (a selection narrowed by the keyboard) the two ends are the same
    /// point and the step is from there.
    ///
    /// The step is a **character** but does not fall between a combining mark and its
    /// base: the keyboard form of `dock::selection_range`'s `boundary` rule,
    /// otherwise `é`'s accent could be selected apart from its base. With clustering
    /// on (`cluster`) the step is a **cluster**: half of `🇹🇷` cannot be selected.
    pub(crate) fn stepped(
        current: Option<Self>,
        caret: usize,
        forward: bool,
        buffer: &str,
        cluster: bool,
    ) -> Self {
        let chars: Vec<char> = buffer.chars().collect();
        let len = chars.len();
        let (fixed, active) = match current {
            Some(selection) => {
                let (start, end) = selection.range;
                // Halves are not ordered (`CellHalf` is not `Ord`): left < right.
                let order = |point: DockPoint| (point.index, point.half == CellHalf::Right);
                let backward = order(selection.head) < order(selection.anchor);
                if backward { (end, start) } else { (start, end) }
            }
            None => {
                let caret = caret.min(len);
                // If the caret is **inside** a cluster (ZLE can put it there) ⇧←'s fixed end is
                // the back of the cluster: otherwise `boundary` would lower it to the start of
                // the cluster and the first step would give an empty selection (found in review).
                let fixed = if cluster && !forward {
                    dock::cluster_span(chars.iter().copied(), caret, true)
                        .filter(|&(start, _)| start < caret)
                        .map_or(caret, |(_, end)| end)
                } else {
                    caret
                };
                (fixed, caret)
            }
        };
        let zero_width = |index: usize| {
            chars
                .get(index)
                .is_some_and(|&ch| dock::column_width(ch) == 0)
        };
        let mut moved = active;
        let span = |index| dock::cluster_span(chars.iter().copied(), index, true);
        if cluster {
            // The moving end is on a cluster's boundary (range from [`boundary`]); the next
            // boundary is the back of the cluster, the previous one is the start of the
            // previous.
            moved = if forward {
                span(moved).map_or(moved, |(_, end)| end)
            } else {
                moved
                    .checked_sub(1)
                    .and_then(span)
                    .map_or(moved, |(start, _)| start)
            };
        } else if forward {
            if moved < len {
                moved += 1;
                while moved < len && zero_width(moved) {
                    moved += 1;
                }
            }
        } else if moved > 0 {
            moved -= 1;
            while moved > 0 && zero_width(moved) {
                moved -= 1;
            }
        }
        let point = |index| DockPoint {
            index,
            half: CellHalf::Left,
        };
        Self::new(
            SelectKind::Simple,
            point(fixed),
            point(moved),
            buffer,
            cluster,
        )
    }
}

/// The shell ledger the reader thread writes and the frame path reads.
///
/// Two records under a **single** leaf lock: the same mark stream feeds both and
/// the same frame reads both. Separate locks could catch the same frame between
/// the two halves of a mark.
/// The expected result of an editing command: `BUFFER` and the caret, stamped
/// with the **generation** at which the command was sent.
///
/// The repeat of a held ⌫ can arrive faster than the mirror; if the gate looked at
/// the stale mirror and closed, the repeat would go to ZLE as a code point and
/// in `🇹🇷🇺🇸` the second ⌫ would delete only the `🇷`. We define the command's
/// effect ourselves (`d;S;E;L`: `[S,E)` is deleted, the caret is `S`), so the
/// result is certain; the only ways it can come out wrong are the widget rejecting
/// the command or a write from outside the shell, and both change the length —
/// the next command's `L` does not match, the widget does nothing: a repeat is
/// lost, a cluster is not split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DockPrediction {
    /// The generation born when the command was sent ([`crate::Session`]'s
    /// `key_gen`); in any other generation the prediction is invalid.
    pub(crate) generation: u64,
    pub(crate) buffer: String,
    /// Character index in `BUFFER`.
    pub(crate) caret: usize,
}

pub(crate) struct ShellLog {
    /// The user's home directory ([`crate::SessionOptions::home`]): the folder row's `~`.
    pub(crate) home: Option<PathBuf>,
    /// The name of the pane's login shell ([`crate::Session::set_shell_name`]).
    pub(crate) shell_name: Option<String>,
    /// The name of the shell at the server's prompt ([`crate::Session::set_server_shell`]).
    pub(crate) server_shell: Option<String>,
    /// The title the pane had when its remote session began ([`crate::Session::set_remote`];
    /// [`Here::before_remote`]).
    pub(crate) title_before_remote: Option<String>,
    /// The local shell's trail: its phase (`None` = no integration), the
    /// running command's clock and the block ledger ([`BlockTrack`]).
    pub(crate) local: BlockTrack,
    /// Our **remote** shell's trail ([`RemoteMark`]): the stripes
    /// and counters of the rows the server's prompt anchored with
    /// `bateri://rblock/<P>.<S>.<n>`.
    ///
    /// **Not tied to the remote state** ([`DockContext::remote`]): a remote `A`
    /// can arrive before the probe has set it, and the stripes stay in the
    /// history after ssh ends, like local ones. It is
    /// cleared when the remote shell changes ([`Self::remote_shell`]) — an old
    /// session's rows are then not drawn, rather than drawn with the new
    /// session's codes. It says where the server's shell is only while it is the
    /// open local command's ([`Self::remote_is_current`]): a dropped connection
    /// leaves no remote `D`, and a running remote block must not tick an idle window.
    pub(crate) remote: BlockTrack,
    /// Whose the remote trail is; `None` before the first remote mark.
    pub(crate) remote_shell: Option<RemoteShell>,
    /// The local command generation ([`Self::command`]) our remote shell last spoke in
    /// ([`Self::remote_is_current`]). `None` before the first remote mark.
    pub(crate) remote_heard: Option<u64>,
    /// ZLE's display mirror. Under the same lock, because it is fed from the same
    /// stream and read by the same frame: a separate lock could catch the frame at a
    /// moment when the phase and the mirror contradict each other — like suppressing
    /// the grid in the `Input` phase and drawing the previous line in the dock.
    pub(crate) dock: DockState,
    /// The dock's context line: directory and branch. **Next to** the mirror, not in
    /// it ([`DockContext`]); same lock, separate lifetime.
    pub(crate) context: DockContext,
    /// The pattern list of `[remote] hosts`; the remote host's mark
    /// ([`DockContext::remote_mark`]) is resolved from it, at two edges.
    pub(crate) host_rules: Vec<HostRule>,
    /// The dock's mouse selection; `None` → no selection. **Next to** the mirror (see
    /// [`DockSelection`]'s doc) and under the same lock: the writer that deletes it
    /// when `BUFFER` changes (the reader thread) and the frame that reads the range
    /// see it in the same turn.
    pub(crate) dock_selection: Option<DockSelection>,
    /// The **wheel-selected** top of the dock's vertical window; `None`
    /// → the window follows the caret ([`crate::dock::render_with`]).
    ///
    /// If in an input past the ceiling the window only followed the caret, the mouse
    /// could never reach the rows above. **Next to** the mirror, with the selection's
    /// reason ([`Self::dock_selection`]): the scanner refreshes the mirror wholesale.
    /// Its lifetime is tied to the caret staying in place — it is dropped when
    /// `BUFFER`, `PREBUFFER` or the caret changes (typing, an arrow key) and the
    /// window returns to the caret; a change of suggestion does not drop it.
    pub(crate) dock_scroll: Option<usize>,
    /// Whether the shell bound the editing widget **at this prompt**
    /// (`8133;w`) — the editing gate's fourth condition
    /// ([`crate::Session::can_edit_dock`]).
    ///
    /// **Next to** the mirror, not in it: the scanner refreshes [`DockState`]
    /// wholesale with `clone_from` on every `u` payload and the capability arrives
    /// once per prompt, so if it were inside it would be erased at the first
    /// keystroke. Its lifetime is the prompt's: `line-finish` (`e`) and the start of
    /// the prompt (`A`) clear it. `A` is a second belt — so that an exit where
    /// `line-finish` did not run (an interrupted line) does not carry the capability
    /// to the next prompt's `w`; the wrong direction is "no editing".
    pub(crate) dock_editable: bool,
    /// Whether the shell said **at this prompt** that its input line is read
    /// from the grid (`8133;g`) rather than mirrored: the shell has no line
    /// editor state to hand over, but it draws the line, and the frame reads
    /// the cells ([`crate::grid_input`]) and publishes them to [`Self::dock`]
    /// as if a mirror had arrived.
    ///
    /// Its lifetime is the prompt's, like [`Self::dock_editable`]'s: every `A`
    /// (an identity-less one too — fish prints its own on each redraw, and the
    /// script's `g` comes after it in the prompt string) and `line-finish`
    /// (`e`, after which the line belongs to the grid) clear it. A prompt that
    /// never prints `g` keeps the mirror's behaviour byte for byte.
    pub(crate) dock_grid: bool,
    /// Whether the shell announced **at this prompt** that it reads a mouse
    /// click on its command line as an SGR report and moves its caret there
    /// (fish 4.1's `A;click_events=1`). With [`Self::dock_grid`] it is what
    /// lets a click in the dock reach the line the shell owns
    /// ([`Self::grid_click`]).
    ///
    /// Its lifetime is the prompt's, and **every `A` sets it from its own
    /// fields**: fish prints one on each redraw, after the script's `A` and
    /// before the prompt string with the script's `g`, so the last `A` of a
    /// prompt is the one that tells. A shell that never says it (fish 3, zsh)
    /// keeps the click's old behaviour byte for byte.
    pub(crate) click_events: bool,
    /// Where each character of [`Self::dock`] was drawn on the grid, read in
    /// the same walk as the text ([`crate::grid_input::read`]): one entry per
    /// character of the line, then one for the place just after it. Only a
    /// grid-sourced line has them; empty otherwise.
    ///
    /// **Next to** the mirror, not in it, with [`Self::dock_selection`]'s reason
    /// (the scanner refreshes the mirror wholesale). It is replaced when the
    /// cells move even if the text does not — a resize reflows a line without
    /// changing a character.
    pub(crate) dock_cells: Vec<GridPos>,
    /// The **expected** result of the last editing command: until the
    /// mirror answers that command, the editing gate looks at this line
    /// ([`DockPrediction`]). Its lifetime is only one generation — any intervening
    /// input invalidates it; `e` and `A` clear it too.
    pub(crate) dock_pending: Option<DockPrediction>,
    /// Whether our remote shell has taken the dock in this remote session: it
    /// sent a dock event under [`Self::remote_dock_gate`]. While it holds (and the
    /// pane shows a server's terminal, [`DockContext::server`]) the dock is the
    /// remote shell's — its prompt phase, its block trail, its input row
    /// ([`Self::remote_dock_on`]) — and the local shell, which is behind ssh, owns
    /// none of it. Without it the remote session keeps the context row alone.
    ///
    /// The dock's state stays one ([`Self::dock`] and the fields around it are the
    /// local shell's before ssh and after it, the remote shell's between): the
    /// first event resets what the local prompt left, and the session's two edges
    /// — a different remote shell, our local `D`/`A` — reset it again
    /// ([`Self::leave_remote_dock`]).
    pub(crate) remote_dock: bool,
    /// The identified dock events that came **before** the gate opened, held for
    /// the moment it does ([`HeldDock`], [`Self::set_server`]).
    held_dock: HeldDock,
    /// Command generation: incremented on every **transition** of the phase to
    /// `Running`.
    ///
    /// The stale-answer gate for the remote session probe: the probe is on the main
    /// thread, `D` on the reader thread, and the answer of a command that finishes in
    /// between must not leak into the next one. The caller takes the generation
    /// before the probe ([`crate::Session::running_command`]) and hands it back with
    /// the answer ([`crate::Session::set_remote`]); if it does not match the answer is
    /// dropped.
    ///
    /// **A second `C` is not a transition** and does not move the generation — the
    /// same place as the clock's "first `C` wins" rule ([`Self::running_since`]):
    /// iTerm2's mid-command `C` must not invalidate the answer for a running ssh.
    pub(crate) command: u64,
    /// Whether a line editor switched bracketed paste on **since the remote
    /// state was set** (`CSI ? 2004 h`, in stream order) — the
    /// remote shell's prompt. Not since `C`: what the same command line ran
    /// before ssh (`ssh $(fzf)`) switches it on too. The `C` transition and a
    /// new remote target clear it; a remote prompt that came before the
    /// probe is the terminal modes' to see.
    pub(crate) paste_since_remote: bool,
    /// The command generation whose remote session is known to be logged in
    /// ([`crate::Session::remote_login`]) — a cache: the answer does
    /// not change within a generation and a later question needs no syscall.
    /// Bound to the generation, so `C` invalidates it by itself.
    pub(crate) login: Option<u64>,
    /// The command generation whose program was seen reading the keyboard
    /// itself ([`crate::Session::note_raw`]): the PTY raw while a job outside
    /// the shell's own group held the terminal. [`Self::login`]'s twin —
    /// bound to the generation, so `C` invalidates it by itself and nothing
    /// clears it; [`Self::raw_active`] is the one reading. **Sticky for the
    /// command**: a REPL returns to canonical mode while it runs the code it
    /// was given, and a rule that looked at the moment would open and close
    /// the dock on every Enter.
    pub(crate) raw: Option<u64>,
    /// The remote bootstrap's last `8133;i;up;{nonce}` and the
    /// command generation it arrived in ([`crate::Session::remote_up`]). Bound
    /// to the generation like [`Self::login`], so `C` invalidates it by itself
    /// — and neither `set_remote` nor `D` clears it: `up` is the bootstrap's
    /// first byte and routinely beats the probe, and the pane's main-queue
    /// check may run after `D`. Written only while a command runs.
    pub(crate) remote_up: Option<(u64, String)>,
    /// The command generation whose remote session the user typed into after
    /// its login was seen ([`Self::login`];
    /// [`crate::Session::remote_typed`]): the session was the user's, so a
    /// wrapped `ssh` that ends without the bootstrap's `up` (a `ForceCommand`
    /// CLI) did not fall back. Bound to the generation like [`Self::login`];
    /// set at the first input after the login, once.
    pub(crate) typed: Option<u64>,
    /// Whether the shell printed a mark carrying **our** identity (an `A` or `D` with
    /// `bt_block=`) — sticky; the precondition of [`Self::apply`]'s foreign-mark gate.
    ///
    /// The gate cannot be built without this flag: in a shell with integration off
    /// but printing its own OSC 133 (iTerm2, kitty) **all** marks are identity-less
    /// and the remote state would never be cleared.
    ours: bool,
    /// The command opened by the last `Running` transition has not yet been closed
    /// by **our** `D`/`A` ([`Self::running_command`]'s second arm).
    ///
    /// The phase alone is not enough: the `A` of the integration on the far end of
    /// ssh can arrive in the same read **before** the probe and pull the phase to
    /// `Prompt` — while the command is still running the generation looks like
    /// `None`, the probe is dropped and the indicator would never appear.
    command_open: bool,
    /// The directory the shell reported when the newest command started (`C`): where the command
    /// was run, for the palette's command history. The title's directory moves at the **next**
    /// prompt, so a fast `cd` has changed it by the time anything reads it from `context`.
    command_cwd: String,
    /// The **raw** answer of the handover, as last observed.
    ///
    /// The stamp is kept in [`Self::apply_scan`] — the single entry point and under the
    /// leaf lock, so without touching `Term` at all. If it were kept in the frame path,
    /// in a window where no mark arrives between two frames the stamp would never
    /// move, and a mark that arrives between two frames would pass **without a
    /// trace**.
    caret_raw: CaretHome,
    /// When [`Self::caret_raw`] last **changed**.
    ///
    /// An unchanged observation does not move the stamp: every keystroke produces a
    /// mirror event and if the stamp were refreshed with them the hold would never
    /// expire.
    caret_since: Instant,
    /// `line-finish` (`8133;e`) is **held**: when it arrived.
    ///
    /// zsh runs `line-finish` on every `PS2` acceptance, with no `precmd` in between
    /// and the phase stays `Input` (measured, zpty); right after it comes
    /// `line-init`'s mirror (`u`, `PREBUFFER` filled). If `e` reset the mirror
    /// instantly, in the multi-line dock every ⏎ would shrink the band for a frame and
    /// grow it again, and the accepted line would appear on the grid for a moment.
    /// While held, the mirror's display, band and suppression stay **as they are**;
    /// if `u` arrives the new mirror passes, and if an OSC 133 mark (`C`: the command
    /// ran, `A`: a new prompt) arrives or [`HANDOVER_HOLD`] expires
    /// ([`Self::expire_end`]) today's reset happens. The duration is the caret hold's
    /// clock, no second number.
    ///
    /// **Next to the mirror, not in it:** every consumer asks `status == Live` and has
    /// to see `Live` throughout the hold; a new state variant would change all nine of
    /// nine consumers.
    end_since: Option<Instant>,
    /// How many commands ended, by their code ([`Ends`]) — the local shell's
    /// identified `D`s and our remote shell's. A tally, not a phase: the tab bar's
    /// "finished while you were away" mark compares two looks
    /// ([`crate::Session::activity`]), and a `C`…`D` pair that falls between them
    /// still moves it.
    pub(crate) ends: Ends,
    /// What programs say they are doing (`OSC 7501`): one record per id, the
    /// tab's indicator reads them ([`ProgramStatus::activity`]). Next to the
    /// marks, not in them: a program reports whether or not the shell has
    /// integration, and the shell's next prompt ends what it reported.
    pub(crate) program: ProgramStatus,
    /// The ends ([`Self::ended`]) counted by the last event of the past of a terminal shown again
    /// ([`crate::Silence`], [`Self::apply_past_scan`]): they ended before this bateri was there,
    /// and a tab would mark them finished as if they had ended while it was not looked at.
    /// [`Self::results`] counts from here.
    seen_in_past: Ends,
    /// The notifications programs asked for, until the host takes them
    /// ([`crate::Session::take_notifications`]).
    pub(crate) notes: Pending,
    /// The shell's last environment report ([`ShellEnvironment`]), the
    /// directory it was made in and how many times the pair changed — the
    /// resolver's input ([`Self::environment_request`]) and the gate its
    /// answer passes ([`Self::set_environment`]). Outside the context: the
    /// frame path draws the answer, never the report.
    environment: EnvironmentRequest,
    /// What the shell offers for the word at its caret, while it waits for the
    /// answer ([`crate::Session::answer_completion`]). The answer that ends the
    /// wait takes it, and so does whatever else says the shell waits no more: its
    /// own word, a mark, the line's end.
    pub(crate) completion: Option<CompletionRequest>,
}

/// How many commands ended, by code: `ok` with `0`, `failed` with any other;
/// a `D` whose code could not be read counts in neither — unknown is not
/// drawn, the stripe's rule. Counts only grow; whoever reads them keeps
/// the last value it saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ends {
    pub(crate) ok: u64,
    pub(crate) failed: u64,
}

impl Ends {
    /// A command ended with `exit`.
    fn note(&mut self, exit: Option<i32>) {
        match exit {
            Some(0) => self.ok = self.ok.wrapping_add(1),
            Some(_) => self.failed = self.failed.wrapping_add(1),
            None => {}
        }
    }
}

/// The caret's owner: the grid or the dock.
///
/// **One predicate, two consumers.** [`crate::dock::render`] asks it to draw the
/// caret, [`crate::Session::frame`] to hide the grid's cursor; if they were written
/// separately, the same frame would have two carets (or none) —
/// the observed defect was exactly that.
///
/// **This is a separate question from the suppression of the input line.**
/// Suppression asks which **cells** will be skipped and its answer depends on the
/// anchor; what is asked here is the caret's **place** and it has nothing to do
/// with the anchor — since a zero-width prompt writes no cell, the caret is the
/// dock's even when there is no anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaretHome {
    /// The grid draws.
    Grid,
    /// The dock draws.
    Dock,
}

/// The **hold duration** of the Dock→Grid handover (hysteresis).
///
/// **Chosen, not measured.** Both ends have reasons: the lower bound is measured
/// (while `ls` runs the phase lasts 44 ms, so any hold
/// below 44 ms never catches `ls`) and the value here is more than three times
/// that — so that `git status`-class commands are covered too. The upper bound's
/// precedent is the duration counter: the counter of a command that does not exceed one second is
/// **not shown**, so the threshold at which the user counts it as "running" is one
/// second already; the hold must stay well below it so that a genuinely running
/// command shows its caret on the grid.
///
/// **Its relation to the third number must be written:** the cursor animation
/// settles in ~230 ms (`bt_gpu::motion`, `OMEGA`'s doc) and this value is
/// **below** it. The consequence: every hold that expires releases the caret
/// while the animator is still on its way, so in commands that exceed the hold a
/// single clean targeting splits into two. A known cost; whoever changes the
/// value must take this relation into account. The precedent is `bt_gpu::motion`'s
/// `const _: () = assert!(EASE_DURATION < TIME_CEILING)` — there, since the two
/// numbers are in the same crate, the condition can be written to the compiler;
/// here, since it crosses the crate boundary, there is only this sentence.
///
/// **Not** a measured number: this is a feel threshold, not a
/// measurement (the precedent is `FADE_DURATION`).
pub(crate) const HANDOVER_HOLD: Duration = Duration::from_millis(150);

/// The **nearer** of two deadlines; empty if both are empty.
///
/// Free and pure, **for testability**: `min` quietly turning into a write
/// (overwrite) would be an invisible defect in both directions — either the
/// running command's counter freezes or the handover never happens. The precedent
/// is `bt_gpu::link`'s `due_clock`, which was pulled out into a pure helper for
/// exactly this reason.
pub(crate) fn sooner(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The handover's answer at an instant: the caret's owner and the remainder of the
/// hold.
///
/// **One record, because one `now`.** If the two were asked separately they would
/// belong to two different instants; the same reason as [`SuppressedInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CaretDecision {
    /// Who draws the caret in this frame.
    pub(crate) home: CaretHome,
    /// The time left while the hold is **flipping the answer**; only this enters the
    /// clock. `None` → no hold, so no frame to request.
    pub(crate) hold_left: Option<Duration>,
}

/// The handover's **raw** answer: from the phase and the mirror's state, without
/// the hold applied.
///
/// A separate function, because this is what the stamp tracks
/// ([`ShellLog::observe_caret`]): the hold derives from the stamp and cannot be
/// fed back into it — if it were, the hold would extend itself indefinitely.
fn caret_home_raw(shell: Option<ShellState>, status: DockStatus) -> CaretHome {
    match (shell.map(|state| state.phase), status) {
        (Some(ShellPhase::Running), _)
        | (_, DockStatus::Unavailable(_) | DockStatus::Control)
        | (Some(ShellPhase::Input), DockStatus::Idle) => CaretHome::Grid,
        _ => CaretHome::Dock,
    }
}

/// Resolves the caret's owner with the phase, the mirror's state and the **hold**.
///
/// A free function and does not see the ledger; in production its only caller is
/// [`ShellLog::caret`], and it was left free so that tests can ask the predicate
/// without building a load.
///
/// `held` = whether the Dock→Grid handover is **being held** right now
/// (hysteresis). The hold's duration and stamp are in the ledger
/// ([`HANDOVER_HOLD`], [`ShellLog::caret`]); only the decision comes here, because
/// this function sees no clock.
///
/// **Only the Dock→Grid direction is held.** If the reverse direction were
/// delayed, the caret would hang on the grid when the command finishes, and when
/// the user starts typing they would see a line in the dock with no caret — the
/// wrong direction is not safe.
///
/// **`Unavailable` and `Control` are outside the hold.** The reason for those two
/// arms is written below and is unconditional: a line we cannot show stays on the
/// grid, its caret must stay there too, *otherwise the user cannot see where they
/// are typing*. If the hold covered them too, after a paste carrying `^A` the
/// caret would stand beside the dock's prompt mark for 150 ms, that is, the fixed
/// symptom would come back in shortened form. Moreover the failure **does not
/// produce** a jump — the mirror does not return to `Live` until the user deletes
/// back — so the hold's gain there is zero, and its cost would be the caret
/// standing in an empty dock for 150 ms. The carve-out is **inside** the
/// predicate, because if it were outside `caret_home(_, Unavailable, true)` would
/// return `Dock` and the predicate would lie.
///
/// **The rule is one sentence: the caret follows where the line is drawn.** If the
/// input line is on the grid the caret is on the grid, if it is in the dock it is
/// in the dock. Four states are the grid's:
///
/// - `Running` — a command is running. It owns the line: the input `cat` waits
///   for, `ssh`'s password prompt and vim's own cursor live on the grid.
/// - `Unavailable` — there is a line we cannot show and it stays on the
///   grid; its caret must stay there too, otherwise the user cannot see where
///   they are typing.
/// - `Control` — the display carries a control character the dock does not draw
///   ([`DockStatus::Control`]). The second application of the same sentence: since
///   the line stays on the grid, the caret is there too. (The line break has not
///   been in this list since the dock learned multi-line input: the dock draws
///   multiple lines itself.)
/// - `Input` + `Idle` — the shell says "the user is typing" but ZLE has
///   **released** the line. Suppression lifts exactly here too: `CORRECT`'s
///   `[nyae]` question, a `zle -M` message, between `line-finish` and Enter. Since
///   the line returns to the grid, the caret has to return too.
///
/// **Every remaining state is the dock's, and `state == None` is included.** At
/// startup (zsh's rc time), while the prompt is being drawn (`Prompt`) and between
/// the end of each command and the new prompt (`Finished`; it contains `precmd`'s
/// `git rev-parse` fork) there is **no** input line in the middle — the dock shows
/// an empty caret and that is where the user will start typing. Tying the gate to
/// "has the shell spoken at least once" would leave the caret on the grid in
/// those windows and would **make it jump** when the prompt arrived — that was the
/// fixed defect.
///
/// **Known window:** `B` is printed inside the prompt while the mirror is born in
/// ZLE's `line-init`; in between the phase is `Input` but the state is `Idle`, so
/// the caret is on the grid for a moment. The window is as long as zsh's own
/// startup — no fork, no I/O — and the way to close it is to keep a new state
/// that separates "the mirror never arrived" from "ZLE released". We do not add
/// that state without a measured symptom; the window that was removed (`Finished`,
/// one `git` fork) is many times above this.
/// *(Since the hold: the window now **melts inside the hold** — zsh's `line-init` is
/// far below [`HANDOVER_HOLD`], so it is not reported at that moment at all. The
/// record above is dated and stays: the window itself did not close, it became
/// invisible.)*
///
/// **Second known limit:** if the integration is installed but the script dies
/// silently, the caret stays in the dock and does not move as you type.
/// Misleading but visible (the dock is empty, no block stripe), so it does not
/// fall into the "silently wrong" class this repo forbids.
pub(crate) fn caret_home(shell: Option<ShellState>, status: DockStatus, held: bool) -> CaretHome {
    match caret_home_raw(shell, status) {
        CaretHome::Grid
            if held && !matches!(status, DockStatus::Unavailable(_) | DockStatus::Control) =>
        {
            CaretHome::Dock
        }
        home => home,
    }
}

/// The two ends of the input line to suppress; `Copy`.
///
/// The **top** of the range is given by the identity (its anchor is on that
/// row), the **bottom** by the text left behind the cursor. The two are in one
/// record, because both come out of the same leaf-lock turn; if read separately
/// they could belong to different instants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SuppressedInput {
    /// The identity of the block being written; [`crate::Session::frame`] finds its
    /// **row** from the anchor — the shell does not know which row it is on.
    pub(crate) block: u32,
    /// The remote shell the block belongs to, if it is our remote shell's
    /// ([`ShellLog::remote_dock_on`]); `None` for the local shell's.
    pub(crate) remote: Option<RemoteShell>,
    /// The line is read from the grid ([`ShellLog::dock_grid`]) and the frame
    /// finds the rows to hide from the cells themselves. The fields below that
    /// describe a mirror (`blank`, `from_anchor`, `last_ink`, `insert_keymap`)
    /// are not asked and carry their safe values: nothing in the grid arm is
    /// stale, and nothing can be typed through it.
    pub(crate) grid: bool,
    /// The mirror has **no characters at all**: neither in the display
    /// (`PREDISPLAY ++ BUFFER ++ POSTDISPLAY`) nor in `PREBUFFER` — the freshness
    /// gate's empty-mirror question (`Session::frame`'s `blank_mirror`).
    ///
    /// **Character, not column**: before multi-line input the criterion was "zero columns on
    /// both sides of the caret" and it was not line-aware — a lone `\n` pushes the
    /// cursor down a row, so the premise "the cursor must be on the anchor's row" is
    /// now true only for a genuinely empty mirror. If `PREBUFFER` is filled (a `for>`
    /// line) the cursor is legitimately below the anchor and the anchor question is
    /// never asked.
    pub(crate) blank: bool,
    /// Whether suppression's upper floor is **the anchor's row**:
    /// `PREBUFFER` is filled (ZLE accepted the earlier lines, all of them together
    /// with their `PS2`s are part of the input) or `line-finish` is being held
    /// ([`ShellLog::expire_end`]; the accepted line is about to move to `PREBUFFER`).
    /// In both the layout walk's top end does not know the grid — `PS2`'s width is
    /// not in the mirror — and the anchor is certain data.
    pub(crate) from_anchor: bool,
    /// The display's last ink ([`DockState::last_ink`]) — the mirror-side half of the
    /// freshness gate.
    pub(crate) last_ink: Option<char>,
    /// Whether ZLE is in the insert keymap ([`DockState::insert_keymap`]); the third
    /// condition of the paste's narrow exception.
    ///
    /// In the same record, because it comes out of the same leaf-lock turn: if read
    /// separately the keymap and the phase could belong to different instants and the
    /// exception could stay open on a line the user has long since moved to `vicmd`.
    pub(crate) insert_keymap: bool,
    /// The input generation the mirror answers ([`DockState::answers`]) — the
    /// freshness gate's temporal half. **In the same record** as `last_ink`, because
    /// the two must belong to the same mirror: if read separately, a new stamp could
    /// declare an old content "fresh".
    pub(crate) answers: u64,
}

impl SuppressedInput {
    /// The block's key, the namespace its prompt's anchor is read in.
    pub(crate) fn key(&self) -> BlockKey {
        match self.remote {
            Some(shell) => BlockKey::Remote {
                shell,
                id: self.block,
            },
            None => BlockKey::Local(self.block),
        }
    }
}

impl ShellLog {
    pub(crate) fn new(scrollback: usize) -> Self {
        Self {
            local: BlockTrack::new(scrollback),
            remote: BlockTrack::new(scrollback),
            remote_shell: None,
            remote_heard: None,
            dock: DockState::default(),
            context: DockContext::default(),
            host_rules: Vec::new(),
            dock_selection: None,
            dock_scroll: None,
            dock_editable: false,
            dock_grid: false,
            click_events: false,
            dock_cells: Vec::new(),
            dock_pending: None,
            remote_dock: false,
            held_dock: HeldDock::default(),
            command: 0,
            paste_since_remote: false,
            login: None,
            raw: None,
            remote_up: None,
            typed: None,
            ours: false,
            command_open: false,
            command_cwd: String::new(),
            home: None,
            shell_name: None,
            server_shell: None,
            title_before_remote: None,
            // At startup the caret is the dock's (`caret_home_raw(None, Idle)`), so the first
            // handover is always in the Dock→Grid direction and the hold can apply to it.
            caret_raw: CaretHome::Dock,
            caret_since: Instant::now(),
            end_since: None,
            ends: Ends::default(),
            program: ProgramStatus::default(),
            seen_in_past: Ends::default(),
            notes: Pending::default(),
            environment: EnvironmentRequest::default(),
            completion: None,
        }
    }

    /// What the environment's resolver works from: the last report, its
    /// directory and their generation (`0`: no report yet).
    pub(crate) fn environment_request(&self) -> EnvironmentRequest {
        self.environment.clone()
    }

    /// Writes the resolver's answer for `generation` ([`DockContext::environment`]);
    /// `true` if what the row shows changed. An answer for an older report
    /// is dropped — the shell moved on (another `cd`, a `deactivate`) while
    /// the files were read, and the next answer is already on its way. A
    /// string with a control character drops the answer whole,
    /// [`Self::set_program`]'s rule: the names come from the shell's
    /// variables and a line break or ESC would be drawn as a box.
    pub(crate) fn set_environment(&mut self, generation: u64, shown: &DockEnvironment) -> bool {
        if generation != self.environment.generation
            || shown
                .fields()
                .iter()
                .any(|text| text.chars().any(char::is_control))
        {
            return false;
        }
        if self.context.environment == *shown {
            return false;
        }
        self.context.environment.clone_from(shown);
        true
    }

    /// The `b` report: a new generation when it or the directory it was made
    /// in differs from the last — a prompt repeating both costs nothing.
    fn note_environment(&mut self, reported: &ShellEnvironment) {
        let request = &mut self.environment;
        if request.reported == *reported && request.cwd == self.context.cwd {
            return;
        }
        request.reported.clone_from(reported);
        request.cwd.clear();
        request.cwd.push_str(&self.context.cwd);
        request.generation += 1;
    }

    /// Moves the ledger's ceiling when `scrollback` changes at save time; does not
    /// touch the session state (`state`).
    pub(crate) fn set_scrollback(&mut self, scrollback: usize) {
        self.local.blocks.set_capacity(scrollback);
        self.remote.blocks.set_capacity(scrollback);
    }

    /// Applies the mark to both the state and the ledger; the first mark **creates**
    /// the state.
    ///
    /// Since the state slot is an `Option`, "we never saw a mark" and "we are at the
    /// prompt" do not get confused: while nothing feeds it the slot stays empty and
    /// tells the outside "no integration".
    ///
    /// The return value is the notifications the caller will give ([`ScanOutcome`]):
    /// the transition to `Running` and the deletion of the remote state.
    pub(crate) fn apply(&mut self, mark: Mark) -> ScanOutcome {
        // **The remote session is ended only by OUR mark**: if the shell
        // has printed our identity once and the remote session is active, an
        // identity-less mark (an identity-less `A`/`D`, every `B` and `C`) touches
        // nothing. The source is the far end of ssh: fish 4 or the kitty/iTerm2
        // integration prints 133 into the same PTY and the remote `A` would erase the
        // indicator, the remote `C` would open a new command generation. The local shell
        // is with blocks behind ssh, so an identity-less mark arriving then cannot be
        // ours. The gate is **limited to the remote session**, not to `Running`: on a
        // switch to a shell that will never print our identity again, like `exec fish`,
        // `Running` would never end, the clock would not stop and the counter would
        // request frames while idle. The race before the probe is in
        // [`Self::command_open`].
        //
        // **A program reading the keyboard itself is the gate's second arm**
        // ([`Self::raw_active`]): a nested fish 4 started from the prompt prints its
        // identity-less 133 into the same PTY, and its `A` would end the command, its
        // `C` open a new generation — the dock would come and go with every inner
        // command. `exec fish` stays outside this arm too: the exec'd shell keeps the
        // shell's own process group, and the probe never marks a program in that group
        // ([`crate::Session::note_raw`]'s caller), so its marks still drive the phase.
        let identified = match mark {
            Mark::PromptStart { id, .. } | Mark::CommandEnd { id, .. } => id.is_some(),
            Mark::PromptEnd | Mark::CommandStart => false,
        };
        if identified {
            self.ours = true;
        } else if self.ours && (self.context.remote.is_some() || self.raw_active()) {
            return ScanOutcome::default();
        }
        // What closes the command: our identified `A`/`D`; any `A`/`D` in a shell that
        // has never shown our identity.
        if matches!(mark, Mark::PromptStart { .. } | Mark::CommandEnd { .. })
            && (identified || !self.ours)
        {
            self.command_open = false;
        }
        // **A held `line-finish` ends on every mark**: `C` says the command
        // ran, `A` says a new prompt — in both the accepted line is now the grid's
        // permanent content.
        if self.end_since.take().is_some() {
            self.end_line();
        }
        let mut outcome = ScanOutcome::default();
        match mark {
            Mark::PromptStart { id, click_events } => {
                // The remote state goes **by itself**: no round trip to `bt-shell`
                // to end it. `A` is `D`'s defensive arm — like the clock's, so that a lost `D`
                // does not carry the remote indicator into the next prompt. The remote shell's
                // identity-less `A` never reaches here (the gate above).
                outcome.title = self.context.clear_remote();
                self.leave_remote_dock();
                self.dock_editable = false;
                self.dock_grid = false;
                self.dock_cells.clear();
                self.click_events = click_events;
                self.dock_pending = None;
                // The phase, the clock's reset and the block ([`BlockTrack::prompt`]).
                self.local.prompt(id);
                outcome.prompt = id.is_some();
            }
            Mark::PromptEnd => self.local.state().phase = ShellPhase::Input,
            Mark::CommandStart => {
                // A **transition** only when the phase is not `Running`: a second `C` (iTerm2
                // integration) moves neither the generation nor the remote state
                // ([`Self::command`]). The probe is locked until `D`, so if that `C` deleted the
                // host the indicator would not come back.
                if self.local.state().phase != ShellPhase::Running {
                    self.command += 1;
                    self.command_open = true;
                    self.paste_since_remote = false;
                    self.command_cwd.clone_from(&self.context.cwd);
                    outcome.started = true;
                    outcome.title = self.context.clear_remote();
                    // The offer's lifetime is until the next command.
                    self.context.reconnect = None;
                }
                // The phase and the clock: the first `C` wins ([`BlockTrack::command`]).
                self.local.command();
            }
            Mark::CommandEnd { exit, id } => {
                // **The offer comes before the remote state is deleted**: the
                // target and mark go with `clear_remote`. The identity is required — in a shell
                // that has never shown our identity an identity-less `D` reaches here, and a
                // `D;255` from the far end of ssh must not produce an offer. 255 is ssh's own
                // error (a drop or failure to connect); mosh does not exit on a drop, so its 255
                // does not carry this meaning.
                if id.is_some()
                    && exit == Some(255)
                    && let Some(target) = &self.context.remote
                    && target.kind == RemoteKind::Ssh
                {
                    let offer = self
                        .context
                        .reconnect
                        .get_or_insert_with(Reconnect::default);
                    offer.host.clone_from(&target.host);
                    offer.port = target.port;
                    offer.line.clone_from(&target.line);
                    offer.mark = self.context.remote_mark;
                }
                outcome.title = self.context.clear_remote();
                self.leave_remote_dock();
                outcome.ended = true;
                // Counted by **our** `D` alone, the clock's rule: iTerm2's
                // identity-less `D` before ours would count the command twice.
                if id.is_some() {
                    self.ends.note(exit);
                }
                // The code, and the clock consumed **only by OUR `D`** — the one carrying the
                // identity ([`BlockTrack::end`]).
                self.local.end(exit, id);
            }
        }
        outcome
    }

    /// Whether the end of a remote command is one for the view's conversation to hear: when the pane
    /// has a remote session. A mark in the stream is no observation by itself (specification §10.3
    /// and §14), and a remote shell has none to check it against, so it closes no view: it is only
    /// said ([`ScanOutcome::remote_ended`]), and the view ends when the person's ⌃C is its other
    /// half, within a moment of it ([`crate::pencere::QUIT_WINDOW`]). The mark is not tied to the
    /// shell the trail has seen or to the block it runs: such a tie buys nothing when the mark ends
    /// nothing alone, and a program that writes a mark of another shell first (an `A` with a number
    /// it guessed) moves the trail and would hide the shell's real end from it. The blocks, the
    /// dock and the remote session's record take every mark as they did.
    fn remote_end_heard(&self) -> bool {
        self.context.remote.is_some()
    }

    /// Applies our remote shell's mark to the remote trail — and
    /// **only** there: no local field and none of the local notifications
    /// ([`RemoteMark`]'s doc). Its one notification is its own: `true` at a
    /// remote command's two edges — `C` moving the trail to `Running` (a
    /// second `C` is not a transition, the local rule) and `D` — the
    /// [`crate::Wake::remote_command_edge`] the tab bar's indicator hears; a
    /// `D` is counted in [`Self::ends`].
    ///
    /// A new remote shell starts a new trail: the old session's ledger cannot
    /// be read under the new one's numbers (two sessions' `rblock/1`s).
    fn apply_remote(&mut self, remote: RemoteMark) -> bool {
        // **A held `line-finish` ends on every remote mark**, as on every local
        // one ([`Self::apply`]) — the remote dock's, not a local one: a remote mark
        // touches nothing local.
        if self.remote_dock && self.end_since.take().is_some() {
            self.end_line();
        }
        self.remote_heard = Some(self.command);
        if self.remote_shell != Some(remote.shell) {
            self.remote.clear();
            self.remote_shell = Some(remote.shell);
            // Another shell on the server is another prompt: the previous one's line,
            // capabilities **and the dock itself** are not its own. It takes the dock
            // with its first event, under the same gate — a shell that gives none (a
            // dock-less tier, an integration older than the dock) leaves the context row
            // alone and its line in the grid, with the caret.
            self.leave_remote_dock();
        }
        match remote.mark {
            Mark::PromptStart { click_events, .. } => {
                self.remote.prompt(Some(remote.id));
                // The prompt's capabilities are the prompt's, as for the local
                // `A` ([`Self::apply`]) — only while the pane shows a server's
                // terminal, the one place a remote dock event is taken. The
                // announcement is set even before the first event: fish says it
                // before the prompt string's `g`, which is that event.
                self.held_dock.clear();
                if self.context.server {
                    self.click_events = click_events;
                    if self.remote_dock {
                        self.dock_editable = false;
                        self.dock_grid = false;
                        self.dock_cells.clear();
                        self.dock_pending = None;
                    }
                } else {
                    // The gate is not open yet: the announcement waits with the
                    // prompt's events ([`HeldDock`]).
                    self.held_dock.click_events = click_events;
                }
                false
            }
            Mark::PromptEnd => {
                self.remote.state().phase = ShellPhase::Input;
                false
            }
            Mark::CommandStart => {
                self.held_dock.clear();
                let edge = self.remote.state().phase != ShellPhase::Running;
                self.remote.command();
                edge
            }
            Mark::CommandEnd { exit, .. } => {
                self.held_dock.clear();
                self.ends.note(exit);
                self.remote.end(exit, Some(remote.id));
                true
            }
        }
    }

    /// Every end counted: the commands' (the shell's identified `D`s and our remote shell's) and
    /// the programs' results (a record entering `done` or `error`).
    fn ended(&self) -> Ends {
        Ends {
            ok: self.ends.ok.wrapping_add(self.program.done()),
            failed: self.ends.failed.wrapping_add(self.program.failed()),
        }
    }

    /// The ends a tab may show as news ([`crate::Session::activity`]): those counted since the
    /// past of a terminal shown again — all of them for a terminal with no past. Counts only
    /// grow.
    pub(crate) fn results(&self) -> Ends {
        let (all, seen) = (self.ended(), self.seen_in_past);
        Ends {
            ok: all.ok.wrapping_sub(seen.ok),
            failed: all.failed.wrapping_sub(seen.failed),
        }
    }

    /// [`Self::apply_scan_answering`] for an event of the past of a terminal shown again
    /// ([`crate::Silence`]): it builds the state as any event does — the blocks, the phase, the
    /// records — and what it ends ended before this bateri was there and is no news, so it is
    /// taken as seen **in the same turn**. A count that moved and came back between two turns
    /// of this lock would mark the tab finished: a reader of [`Self::results`] runs on another
    /// thread while the past is scanned (a program's report in it is told).
    pub(crate) fn apply_past_scan(&mut self, event: ScanEvent<'_>, answers: u64) -> ScanOutcome {
        // The shell gave up on a request of the past long ago: no list is shown for it.
        if matches!(event, ScanEvent::Complete { .. }) {
            return ScanOutcome::default();
        }
        let outcome = self.apply_scan_answering(event, answers);
        self.seen_in_past = self.ended();
        outcome
    }

    /// Applies the event the scanner extracted to the right arm.
    ///
    /// A single entry point, because the reader thread takes the lock **per event**
    /// and two separate calls would mean two separate lock turns.
    #[cfg(test)]
    pub(crate) fn apply_scan(&mut self, event: ScanEvent<'_>) {
        self.apply_scan_answering(event, 0);
    }

    /// [`Self::apply_scan`] as it is in production: the mirror event writes `answers`
    /// into [`DockState::answers`] **in the same turn as the content**.
    ///
    /// The stamp is an argument, because the ledger does not see `Session` and must
    /// not; the reading side (`session`'s `TappedPty`) brings the generation with one
    /// atomic read per event.
    ///
    /// The return value is two notifications for the caller ([`ScanOutcome`]); it
    /// gives both after releasing the lock. The title's notification only on a
    /// **different** local OSC 7 directory or on the deletion of the remote state: if
    /// every `precmd` printing the same directory produced a notification, every
    /// prompt would post a needless job to the main queue.
    pub(crate) fn apply_scan_answering(
        &mut self,
        event: ScanEvent<'_>,
        answers: u64,
    ) -> ScanOutcome {
        let mut outcome = ScanOutcome::default();
        // A shell that waits for an answer runs nothing: a mark, or the line's end, says it
        // waits no more, whatever kept it from saying so itself. The prompt's end alone says
        // nothing: zsh draws the prompt again when the terminal's size changes, waiting or not,
        // and a new prompt starts with its own mark. Nor does an `A` without our identity from a
        // shell that prints ours: fish 4 prints one of its own whenever it draws the prompt again.
        let over = match &event {
            ScanEvent::Mark(Mark::PromptStart { id: None, .. }) => !self.ours,
            ScanEvent::Mark(mark) => !matches!(mark, Mark::PromptEnd),
            ScanEvent::RemoteMark(remote) => !matches!(remote.mark, Mark::PromptEnd),
            ScanEvent::Dock(event) | ScanEvent::RemoteDock { event, .. } => {
                matches!(event, DockEvent::End)
            }
            _ => false,
        };
        let waited = over && self.completion.take().is_some();
        match event {
            ScanEvent::Mark(mark) => {
                // A new prompt ends what a program reported — ours, or the one of
                // a shell that never printed our identity (the same rule that
                // closes the command, [`Self::apply`]).
                let ended = matches!(mark, Mark::PromptStart { id, .. } if id.is_some() || !self.ours)
                    && self.program.prompt();
                outcome = self.apply(mark);
                outcome.status |= ended;
            }
            // **Our remote shell's mark is separated before anything local**:
            // `apply`'s identity, the held `line-finish`, the
            // command's closing and the three notifications never see it — the
            // remote `A` must not hand ⌘T's first input to the remote shell
            // (`outcome.prompt`) nor end the remote session.
            ScanEvent::RemoteMark(remote) => {
                // Our remote shell's prompt ends what a program on that side
                // reported, as the local one does.
                outcome.status =
                    matches!(remote.mark, Mark::PromptStart { .. }) && self.program.prompt();
                // Asked before the mark is applied: the check is against what the trail knew.
                outcome.remote_ended =
                    matches!(remote.mark, Mark::CommandEnd { .. }) && self.remote_end_heard();
                outcome.remote_edge = self.apply_remote(remote);
            }
            // The question was answered by the reader before this lock; the
            // reports are **not** gated by the remote session: a program over ssh
            // reporting its state is the case the protocol is for.
            ScanEvent::StatusQuery | ScanEvent::CellSizeQuery => {}
            ScanEvent::Status(report) => {
                outcome.status = self.program.apply(report, Instant::now());
            }
            ScanEvent::Progress(report) => {
                outcome.status = self.program.apply_progress(report, Instant::now());
            }
            // Not gated by the remote session either: a program over ssh asking to be
            // noticed is the common case.
            ScanEvent::Notify(note) => {
                self.notes.push(note);
                outcome.notified = true;
            }
            ScanEvent::Complete { shell, event } => {
                outcome.completion = self.apply_completion(shell, event);
            }
            // **While a remote session is active an identity-less OSC 8133 is
            // ignored**: the local shell is behind ssh and the only 8133 that can
            // arrive is a remote one — a remote mirror would draw a foreign line in
            // the local dock, and a remote `8133;w` would make the local dock send
            // `CSI 8133 ~` editing commands to the remote shell. The defense is here,
            // not in a script's care. Our `D` clears the remote state, so the next
            // local 8133 applies. The one remote 8133 that is taken is our remote
            // shell's own, with its identity, in the arm below.
            ScanEvent::Dock(_) if self.context.remote.is_some() => {}
            ScanEvent::Dock(event) => {
                let generation = self.environment.generation;
                outcome.mirrored = self.apply_dock(event, answers);
                outcome.environment = self.environment.generation != generation;
            }
            // **The one 8133 a remote session lets through**: our remote
            // shell's, carrying its identity ([`Scanner`]'s `bt_remote=`
            // prefix) and arriving under [`Self::remote_dock_gate`]; anything else
            // is the foreign mirror the arm above drops. Before the remote
            // session exists (the probe has not run) the gate is shut too: an
            // identified event never reaches the local dock, which an identity-less
            // one still can.
            ScanEvent::RemoteDock { shell, event } => {
                if self.remote_dock_gate(shell) {
                    outcome.mirrored = self.apply_remote_dock(event, answers);
                } else if self.remote_dock_early(shell) {
                    self.held_dock.push(event, answers);
                }
            }
            // The directory arrives **resolved**: the scanner did the scheme, the path and
            // the percent-decoding, and only a drawable path and whether the authority is
            // local reach here. A rejected OSC 7 produces no event at all, so the old path
            // stays in place — a stale path rather than showing a wrong one.
            //
            // **Which slot**: while a remote session is active **every** OSC 7
            // goes to the remote side's — the local shell is behind ssh with blocks, so a
            // remote shell printing `file:///…` must not overwrite the local directory. While
            // inactive a foreign authority goes to the remote slot: OSC 7 can arrive before
            // the probe and must not change the result. The remote slot does not enter the
            // title, so there is no notification.
            ScanEvent::PasteOn => self.note_paste_on(),
            // **Not gated by the remote session**: it is the remote side's
            // own report about itself, it touches no dock state, and it can arrive
            // before the probe has set the remote state — the same lifecycle as
            // the remote slot below (cleared on `C`/`D`/`A`).
            ScanEvent::RemoteSetup(fault) => self.context.remote_setup = Some(fault),
            // **The remote 8133 defense's second narrow exception** (`f`'s
            // precedent): the bootstrap's proof that the wrapped command
            // ran. Not gated by the remote state — it is the bootstrap's first
            // byte and beats the probe — but by a running command: at a local
            // prompt there is no wrapped ssh to vouch for. Its content is a
            // nonce and the pane matches it against the wrapped argv's; a
            // foreign `up` (a `cat`ed file, a server that prints one) carries
            // no nonce of ours and teaches nothing.
            ScanEvent::RemoteUp(nonce) => {
                if self.running_command().is_some() {
                    self.remote_up = Some((self.command, nonce));
                    outcome.up = true;
                }
            }
            ScanEvent::Cwd { path, local } => {
                if self.context.remote.is_some() || !local {
                    self.context.remote_cwd.clear();
                    self.context.remote_cwd.push_str(path);
                } else if self.context.cwd != path {
                    self.context.cwd.clear();
                    self.context.cwd.push_str(path);
                    self.context.short_cwd.clear();
                    let short = tilde(Path::new(path), self.home.as_deref());
                    if short != path {
                        self.context.short_cwd.push_str(&short);
                    }
                    outcome.title = true;
                }
            }
        }
        outcome.completion |= waited;
        self.observe_caret();
        outcome
    }

    /// Takes what a shell says about completing its word; `true` if the request that
    /// waits changed.
    ///
    /// **The gate is the dock's**: the local form only outside a remote session
    /// and at a prompt, our remote shell's under [`Self::remote_dock_gate`]. The
    /// answer is written to whoever reads the terminal, so a request nobody but a
    /// shell at its prompt can have made is the only one there is an answer to — a
    /// file that is `cat`ed and holds one gets none.
    fn apply_completion(&mut self, shell: Option<RemoteShell>, event: CompletionEvent) -> bool {
        let taken = match shell {
            Some(shell) => self.remote_dock_gate(shell),
            None => self.context.remote.is_none() && self.at_prompt(),
        };
        if !taken {
            return false;
        }
        match event {
            CompletionEvent::Asked(all) => {
                self.completion = Some(CompletionRequest {
                    asked: Arc::new(all),
                    found: None,
                });
                true
            }
            CompletionEvent::Found(all) => match &mut self.completion {
                Some(request) if request.asked.id == all.id => {
                    request.found = Some(Arc::new(all));
                    true
                }
                _ => false,
            },
            CompletionEvent::Over(id) => self
                .completion
                .take_if(|request| request.asked.id == id)
                .is_some(),
        }
    }

    /// The running command's generation ([`Self::command`]); `None` if no command is
    /// running. The **single** definition of the two halves of the stale-answer gate
    /// ([`crate::Session::running_command`], [`crate::Session::set_remote`]): if they
    /// diverged the probe could take a generation that `set_remote` would reject.
    ///
    /// The second arm is [`Self::command_open`]: in a shell that prints our identity
    /// the command runs until our `D`, even if a foreign `A` has moved the phase.
    pub(crate) fn running_command(&self) -> Option<u64> {
        let running = self
            .local
            .state
            .is_some_and(|state| state.phase == ShellPhase::Running);
        (running || (self.ours && self.command_open)).then_some(self.command)
    }

    /// A program holds the terminal, and nothing read of the stream says a command started: the
    /// program was started in the shell's place, where no shell prints a mark, or the marks went
    /// with the start of a past the server no longer keeps (its relay was replaced and built its
    /// picture from what is left). Without a command the pane reads as a shell at its prompt,
    /// dock and all, over the program. The command it opens is closed as any other, by the
    /// shell's next marks, or runs until the terminal ends; `directory` is the shell's (the
    /// program's where there is no shell), and a directory it said itself stays. `true` if it was
    /// news.
    pub(crate) fn program_in_front(&mut self, directory: Option<&str>) -> bool {
        if self.running_command().is_some() || self.context.remote.is_some() {
            return false;
        }
        if self.context.cwd.is_empty()
            && let Some(directory) = directory
        {
            directory.clone_into(&mut self.context.cwd);
        }
        self.apply(Mark::CommandStart).started
    }

    /// Whether the running command's program reads the keyboard itself
    /// ([`Self::raw`]) — the dock steps aside for it. The single reading of
    /// the bit: the running generation is the marked one and no remote session
    /// is on (ssh is raw too, but its status bar comes from the remote state).
    pub(crate) fn raw_active(&self) -> bool {
        self.context.remote.is_none() && self.raw.is_some() && self.running_command() == self.raw
    }

    /// Whether the keyboard reaches a shell's own line editor — its prompt —
    /// rather than a program it started: the shell's marks have been seen and
    /// no command is running. In a remote session ssh is the local command,
    /// so the remote shell's own trail answers ([`Self::remote_state_now`]), and
    /// only once our remote shell has spoken under the `ssh` that runs now; a
    /// remote shell without our integration is never at a prompt here.
    ///
    /// Read by the function keys' encoding ([`crate::input::function_key`]):
    /// at a prompt a key goes in the form the shell binds, unless the shell
    /// asked for the kitty keyboard protocol (fish 4 does). **No marks is
    /// "not at a prompt"** — a shell without our integration gets the keys as
    /// every terminal sends them, which is what its own configuration expects.
    pub(crate) fn at_prompt(&self) -> bool {
        let idle = |state: Option<ShellState>| {
            state.is_some_and(|state| state.phase != ShellPhase::Running)
        };
        if self.context.remote.is_some() {
            return idle(self.remote_state_now());
        }
        self.local.state.is_some() && self.running_command().is_none()
    }

    /// Whether our remote shell's trail is the shell of the local command that runs now: a local
    /// command runs and the shell spoke in its generation ([`Self::remote_heard`]). **The one
    /// rule** for everything that reads the trail as the present — the prompt
    /// ([`Self::remote_state_now`]), the running block and its counter ([`Self::running_blocks`])
    /// and the root of the server's ports ([`Self::remote_shell_pid`]).
    ///
    /// The trail outlives its session. A server's shell that goes with no `D` of its own (its
    /// terminal ended at the prompt, the connection dropped) leaves its last phase there: once
    /// the local command ends, or another one starts — a plain `ssh` that prints no marks — it
    /// is a record and not where the server is. Read as the present, its old prompt refused every
    /// program's `hello` under the next `ssh`, and its running block ticked an idle window.
    ///
    /// **By the generation, not by the shell's parent block** (`P` of `bt_remote=`): a server's
    /// terminal outlives the pane process that made it, and a pane that shows it again
    /// (`ssh-hold --first`, block 0) runs under another block than the `P` its shell was born
    /// with. Read by the parent, that pane had no running block, no counter and no ports, and
    /// its shell's prompt would be no prompt, a `hello` echoed at it answered. The generation
    /// moves only with a local command that starts, which a server's shell in front never has.
    fn remote_is_current(&self) -> bool {
        self.remote_shell.is_some()
            && self.remote_heard.is_some()
            && self.remote_heard == self.running_command()
    }

    /// Where our remote shell is, as its trail says, while it is the present
    /// ([`Self::remote_is_current`]); `None` otherwise.
    fn remote_state_now(&self) -> Option<ShellState> {
        self.remote_is_current()
            .then_some(self.remote.state)
            .flatten()
    }

    /// Whether a prompt is being edited: the shell has printed the end of its
    /// prompt and has not yet started a command (OSC 133 `B` to `C`). In a remote
    /// session the local shell is behind ssh and the remote shell's own trail
    /// answers, as in [`Self::at_prompt`]. The protocol that lets a program show
    /// a view in its pane is ignored while this is so: what arrives then is not a
    /// program's writing but something the shell is echoing (the pencere
    /// specification's hardening, §6.2).
    ///
    /// **The prompt is our shell's**, as for [`Self::at_prompt`]: while a command of
    /// ours is open ([`Self::running_command`]) the phase a foreign shell's marks
    /// moved is not one. A shell a program starts — an editor handing the pane to
    /// `$SHELL` for a while — prints its own identity-less `D`/`A`/`B` when its rc
    /// file loads the iTerm2 integration, or because it is fish 4, and the marks that
    /// would move the phase back are dropped once the program is marked as reading
    /// the keyboard ([`Self::raw_active`]); a shell left with ⌃D prints none at all.
    /// Read from the phase alone, the program the shell came back to was taken for
    /// a prompt and its `hello` was ignored for as long as it ran.
    pub(crate) fn prompt_editing(&self) -> bool {
        let editing =
            |state: Option<ShellState>| state.is_some_and(|state| state.phase == ShellPhase::Input);
        if self.context.remote.is_some() {
            return editing(self.remote_state_now());
        }
        editing(self.local.state) && self.running_command().is_none()
    }

    /// Whether the pane is in a remote session now: the program that writes to
    /// it runs on another machine, and the local tty is `ssh`'s, not its.
    pub(crate) fn in_remote_session(&self) -> bool {
        self.context.remote.is_some()
    }

    /// The user sent input ([`crate::Session::send_input`], the single funnel):
    /// `true` once per command generation, at the first input after the
    /// remote session's login was seen ([`Self::typed`]) — the edge
    /// of [`crate::Wake::remote_typed`]. A login seen later than the keys
    /// leaves them uncounted (the login probe's lag): the wrong direction is
    /// a plain rerun, today's behaviour.
    pub(crate) fn note_typed(&mut self) -> bool {
        let Some(command) = self.login else {
            return false;
        };
        if self.running_command() != Some(command) || self.typed == Some(command) {
            return false;
        }
        self.typed = Some(command);
        true
    }

    /// The scanner saw `CSI ? 2004 h` ([`ScanEvent::PasteOn`], in stream
    /// order): recorded only while the remote state is set — the local
    /// prompt's and anything before ssh are not the remote shell's.
    pub(crate) fn note_paste_on(&mut self) {
        if self.context.remote.is_some() && self.running_command().is_some() {
            self.paste_since_remote = true;
        }
    }

    /// The remote session's login signals that arrive with the output: a
    /// remote OSC 7, bracketed paste switched on since the remote
    /// state was set, or a title of the `user@host: dir` shape written since
    /// then (`titled`, the caller's — the title is another leaf lock). `false`
    /// without a remote session.
    pub(crate) fn login_signalled(&self, titled: bool) -> bool {
        self.context.remote.is_some()
            && (!self.context.remote_cwd.is_empty() || self.paste_since_remote || titled)
    }

    /// Writes the remote session's host; `true` **if the title's input
    /// changed**.
    ///
    /// The gate is in the caller ([`crate::Session::set_remote`]: generation and
    /// phase); only the write is here. An empty host means "not remote" — there is no
    /// name to show.
    ///
    /// **A host carrying a control character is also ignored**: the name comes from
    /// the process table, that is, from the argv the user typed, and a line break or
    /// ESC would go (as a box) into the window title and the context line. The wrong
    /// direction is safe: the indicator does not appear, a wrong name is not drawn.
    ///
    /// The target is written as a whole and the mark is resolved here,
    /// from the pattern list ([`Self::host_rules`]); the return is still only the
    /// change of the **host or its port** — that is the title's input
    /// (`localhost:2222` and `localhost:2223` are two machines to the reader).
    pub(crate) fn set_remote(&mut self, target: Option<&RemoteTarget>) -> bool {
        let target = target
            .filter(|target| !target.host.is_empty() && !target.host.chars().any(char::is_control));
        fn named(target: &RemoteTarget) -> (&str, Option<u16>) {
            (target.host.as_str(), target.port)
        }
        let changed = self.context.remote.as_ref().map(named) != target.map(named);
        let had_host = self.context.remote.is_some();
        // Another host's load is not this one's; the same host
        // re-reported keeps its indicator.
        if changed {
            self.context.stats = None;
            self.context.link = None;
            self.context.link_by.clear();
            self.context.server = false;
            // Another host's prompt is not this one's login.
            self.paste_since_remote = false;
            // Nor is its line the dock's — unless there was no host: the probe
            // that finds the target after an update is no edge of the session.
            if had_host {
                self.leave_remote_dock();
            }
        }
        match target {
            Some(target) => {
                match &mut self.context.remote {
                    Some(slot) => slot.clone_from(target),
                    slot => *slot = Some(target.clone()),
                }
                self.context.remote_label.clear();
                self.context.remote_label.push_str(&target.label());
                self.context.remote_mark =
                    crate::settings::host_mark(&self.host_rules, &target.host);
                // A new remote session invalidates the old one's offer.
                self.context.reconnect = None;
            }
            // The remote slot stays: if the probe said "local" it is not read anyway and
            // `C`/`D`/`A` deletes it.
            None => {
                self.context.remote = None;
                self.context.remote_label.clear();
                self.context.remote_mark = HostMark::None;
            }
        }
        changed
    }

    /// Writes the running program's guide bar; `true` **if it changed**.
    ///
    /// The gate is in the caller ([`crate::Session::set_program`]: generation
    /// and the raw bit); only the write is here. **A bar carrying a control
    /// character is ignored as a whole**, [`Self::set_remote`]'s rule: its
    /// strings come from the process table — an argv, an environment
    /// variable, a path the user named — and a line break or ESC would be
    /// drawn as a box. The wrong direction is safe: no bar, the band stays
    /// as it is without one.
    ///
    /// The bar's host is marked here, from the pattern list
    /// ([`Self::program_mark`]); the mark changes only with the bar, so the
    /// return covers it.
    pub(crate) fn set_program(&mut self, bar: Option<&ProgramBar>) -> bool {
        let bar = bar.filter(|bar| {
            ![&bar.title, &bar.detail, &bar.path, &bar.hint, &bar.host]
                .iter()
                .any(|text| text.chars().any(char::is_control))
        });
        if self.context.program.as_ref() == bar {
            return false;
        }
        match (bar, &mut self.context.program) {
            (Some(bar), Some(slot)) => slot.clone_from(bar),
            (bar, slot) => *slot = bar.cloned(),
        }
        self.context.program_mark = self.program_mark();
        true
    }

    /// The guide bar's host resolved against the pattern list;
    /// [`HostMark::None`] without a bar or a host — an empty host is
    /// nothing to mark, not a name `*` would match.
    fn program_mark(&self) -> HostMark {
        self.context
            .program
            .as_ref()
            .filter(|bar| !bar.host.is_empty())
            .map_or(HostMark::None, |bar| {
                crate::settings::subject_mark(&self.host_rules, &bar.host, bar.subject)
            })
    }

    /// Writes the host marks' pattern list and re-resolves the active remote
    /// host's mark and the guide bar's ([`DockContext::program_mark`]); `true`
    /// **if a mark changed**. The same list is a no-op.
    pub(crate) fn set_host_rules(&mut self, rules: &[HostRule]) -> bool {
        if self.host_rules == rules {
            return false;
        }
        self.host_rules = rules.to_vec();
        let program_mark = self.program_mark();
        let mut changed = program_mark != self.context.program_mark;
        self.context.program_mark = program_mark;
        // The offer's color is the mark's too: the placeholder's host is painted with it.
        if let Some(offer) = &mut self.context.reconnect {
            let mark = crate::settings::host_mark(&self.host_rules, &offer.host);
            changed |= mark != offer.mark;
            offer.mark = mark;
        }
        let Some(host) = self.context.remote_host() else {
            return changed;
        };
        let mark = crate::settings::host_mark(&self.host_rules, host);
        changed |= mark != self.context.remote_mark;
        self.context.remote_mark = mark;
        changed
    }

    /// Stamps the handover's raw answer; **if unchanged the stamp does not move**.
    fn observe_caret(&mut self) {
        let raw = caret_home(self.input_state(), self.caret_status(), false);
        if raw != self.caret_raw {
            self.caret_raw = raw;
            // **The clock is read only on change.** `apply_scan` is the reader thread's
            // per-event entry point: every keystroke produces a mirror event, every prompt an
            // OSC 7 and a branch event, and the overwhelming majority of them do not change
            // the raw answer. If the read were outside, all of them would pay an
            // `Instant::now()` assumed to be free.
            self.caret_since = Instant::now();
        }
    }

    /// Applies the mirror event to [`Self::dock`].
    ///
    /// In the two states that cannot be drawn (`End`, `Unavailable`) the text is
    /// **emptied**: leaving a stale line would mean that, while the grid is
    /// suppressed, the dock shows the previous command — the user's typing and what
    /// they see silently diverging, the symptom class this repo forbids.
    ///
    /// **A mirror whose `BUFFER` changed deletes the dock selection**: the
    /// indices would now point at the characters of another text. Only `BUFFER` —
    /// the prompt being redrawn (`PREDISPLAY`) or a change of suggestion does not move
    /// the selected text. `End` and `Unavailable` empty the text, the selection too.
    ///
    /// `true` if the mirror or the dock's context changed — every event but
    /// the editing widget's word, which is not part of the carried state.
    fn apply_dock(&mut self, event: DockEvent<'_>, answers: u64) -> bool {
        match event {
            DockEvent::Update(staged) => {
                self.end_since = None;
                if self.dock.buffer != staged.buffer || self.dock.prebuffer != staged.prebuffer {
                    self.dock_selection = None;
                    self.dock_scroll = None;
                }
                if self.dock.cursor != staged.cursor {
                    self.dock_scroll = None;
                }
                self.dock.clone_from(staged);
                self.dock.answers = answers;
            }
            DockEvent::End => {
                self.dock_selection = None;
                self.dock_scroll = None;
                self.dock_editable = false;
                self.dock_grid = false;
                self.dock_cells.clear();
                self.dock_pending = None;
                // An empty line is an answer too: see [`DockState::answers`]. A held line too —
                // `e` is ⏎'s answer and the freshness gate asks it throughout the hold (the
                // cursor may have descended to `PS2`'s line).
                self.dock.answers = answers;
                // **Held if the phase is `Input` and the mirror is live**
                // ([`Self::end_since`]). The clock is read only here, that is, once per ⏎ —
                // [`Self::observe_caret`]'s rule.
                let typing = self
                    .input_state()
                    .is_some_and(|state| state.phase == ShellPhase::Input);
                if typing && self.dock.status == DockStatus::Live {
                    self.end_since = Some(Instant::now());
                } else {
                    self.end_since = None;
                    self.end_line();
                }
            }
            DockEvent::Unavailable(fault) => {
                self.end_since = None;
                self.dock_selection = None;
                self.dock_scroll = None;
                self.dock.reset();
                self.dock.status = DockStatus::Unavailable(fault);
            }
            // The branch comes from the mirror's **channel** but is not the mirror's state:
            // it does not touch `status` or the text. An empty body means "not a repository"
            // and **deletes** the branch — if the previous repository's branch hung on in the
            // new directory the user would think they were on the wrong branch.
            DockEvent::Branch {
                branch,
                environment,
            } => {
                self.context.branch.clear();
                self.context.branch.push_str(branch);
                self.note_environment(environment);
            }
            DockEvent::Editable => {
                self.dock_editable = true;
                return false;
            }
            // Like the editing widget's word, a capability of this prompt: it
            // changes who writes the mirror, not what the mirror says.
            DockEvent::Grid => {
                self.dock_grid = true;
                return false;
            }
        }
        true
    }

    /// `line-finish`'s reset: the text empties, the state is `Idle`; the stamp
    /// (`answers`) stays where `e` wrote it — [`DockState::answers`]'s "the `Idle`
    /// mirror is stamped too" rule.
    fn end_line(&mut self) {
        let answers = self.dock.answers;
        self.dock.reset();
        self.dock.status = DockStatus::Idle;
        self.dock.answers = answers;
    }

    /// Turns a held `line-finish` ([`Self::end_since`]) into a reset if its time is
    /// up; if the hold continues returns the remainder.
    ///
    /// Its only caller is [`crate::Session::frame`], at the **start** of the lock turn
    /// in which the mirror is read and with `caret`'s `now`: in the frame where the
    /// hold ends, suppression, band, caret and dock see the same reset mirror. The
    /// remaining time enters the clock (`Cursor::next_tick`) — one-shot, with a named
    /// stop condition (the hold expired or a `u`/mark ended it), so zero frames while
    /// idle is preserved. `Session::dock` does not call it: so that it does not
    /// diverge from `frame()`'s decision in the same frame.
    pub(crate) fn expire_end(&mut self, now: Instant) -> Option<Duration> {
        let since = self.end_since?;
        let left = HANDOVER_HOLD
            .checked_sub(now.saturating_duration_since(since))
            .filter(|left| !left.is_zero());
        if left.is_none() {
            self.end_since = None;
            self.end_line();
        }
        left
    }

    /// Whether a `line-finish` is being held ([`Self::end_since`]). The hold is
    /// resolved only in the frame path ([`Self::expire_end`]); in a window that draws
    /// no frames (a covered tab) an expired hold can remain, and the other paths that
    /// decide (the paste's wrapping decision) must count it as closed.
    pub(crate) fn holding_end(&self) -> bool {
        self.end_since.is_some()
    }

    /// The mirror's state the handover asks about: a held `line-finish` is counted as
    /// **already arrived** (`Idle`).
    ///
    /// The raw answer returns to `Grid` at the instant of `e` as before the hold, and
    /// the caret hold ([`HANDOVER_HOLD`]) counts from the same instant — the two holds
    /// end at the same clock, `line-finish` timing is the same as before the hold. The
    /// mirror itself stays `Live` throughout the hold: drawing, band and suppression
    /// read it.
    ///
    /// **A grid-sourced prompt is the dock's from its first frame**: until the
    /// frame has read the line and published it the mirror is `Idle`, which on
    /// its own would hand the caret to the grid for that one frame and take it
    /// back — the jump a prompt arriving without a mirror used to cause.
    fn caret_status(&self) -> DockStatus {
        if self.end_since.is_some() {
            DockStatus::Idle
        } else if self.dock_grid && self.dock.status == DockStatus::Idle {
            DockStatus::Live
        } else {
            self.dock.status
        }
    }

    /// The running block of each trail — the frame's single reading for
    /// [`Self::stripe`] and [`Self::duration`].
    ///
    /// **The remote one only while the trail is the open local command's**
    /// ([`Self::remote_is_current`]; the command runs by [`Self::running_command`], so a
    /// foreign `A` from the server before the probe does not cut it). A connection that drops
    /// leaves no remote `D` and the remote trail would say "running" forever —
    /// the stripe accent and the counter ticking an idle window. Our local `D`
    /// ends it with no second path; the block stays `Pending`, i.e.
    /// not drawn (the local `exit` command's fate).
    pub(crate) fn running_blocks(&self) -> RunningBlocks {
        let remote = self
            .remote_shell
            .filter(|_| self.remote_is_current())
            .and_then(|shell| self.remote.running().map(|id| (shell, id)));
        RunningBlocks {
            local: self.local.running(),
            remote,
        }
    }

    /// Our remote shell's pid while it is the open `ssh`'s — the server-side root of the
    /// pane's listening ports. `None` locally, before our remote shell's first mark, and once
    /// its trail is no longer the present (the dropped connection's rule,
    /// [`Self::remote_is_current`]).
    pub(crate) fn remote_shell_pid(&self) -> Option<u32> {
        self.remote_shell
            .filter(|_| self.context.remote.is_some() && self.remote_is_current())
            .map(|shell| shell.pid)
    }

    /// How long the command a tab calls "running" has run; `None` when none
    /// runs — the tab bar's ring and its clock ([`crate::Session::activity`]).
    ///
    /// **In a remote session** (the probe set a target) it is our remote
    /// shell's command, and only while its trail is the open `ssh`'s
    /// ([`Self::running_blocks`] → [`Self::remote_is_current`], the one copy of the dropped
    /// connection's rule): the local command there is `ssh` itself, running
    /// throughout, and a plain ssh with no remote shell of ours is a session,
    /// not a running job. **Locally** it is the phase — any `C` the shell
    /// printed, ours or a nested shell's, as the dock's caret reads it.
    pub(crate) fn running_for(&self) -> Option<Duration> {
        let (running, clock) = if self.context.remote.is_some() {
            (
                self.running_blocks().remote.is_some(),
                self.remote.running_since,
            )
        } else {
            (
                self.local
                    .state
                    .is_some_and(|state| state.phase == ShellPhase::Running),
                self.local.running_since,
            )
        };
        running.then(|| clock.map_or(Duration::ZERO, |clock| clock.elapsed()))
    }

    /// What the ledgers hold that the command memory has not read since `cursors`
    /// ([`crate::Session::remember_commands`]): the blocks that ran, local and — with our remote
    /// shell on — remote. Under the leaf lock alone, no `Term`.
    pub(crate) fn fresh_commands(&self, cursors: Cursors) -> Fresh {
        let remote = self.remote_shell.map(|shell| {
            let from = cursors
                .remote
                .filter(|(seen, _)| *seen == shell)
                .map(|(_, next)| next);
            (shell, self.remote.blocks.ran_since(from))
        });
        Fresh {
            local: self.local.blocks.ran_since(cursors.local),
            remote,
            cwd: self.command_cwd.clone(),
        }
    }

    /// The newest block the tab's summary card tells of
    /// ([`crate::Session::last_block_info`]): our remote shell's last one
    /// while the remote session runs under its `ssh` block, else the local
    /// shell's last one; `None` before any block.
    pub(crate) fn last_block(&self) -> Option<BlockKey> {
        if self.context.remote.is_some()
            && let Some(shell) = self.remote_shell
            && self.local.blocks.last().map(|(id, _)| id) == Some(shell.parent)
            && let Some((id, _)) = self.remote.blocks.last()
        {
            return Some(BlockKey::Remote { shell, id });
        }
        self.local.blocks.last().map(|(id, _)| BlockKey::Local(id))
    }

    /// The identity of the newest block of the local shell: while a command runs, the
    /// command's own (the shell numbers a block at its prompt, before the command).
    pub(crate) fn last_local_block(&self) -> Option<u32> {
        self.local.blocks.last().map(|(id, _)| id)
    }

    /// The trail and the identity a key points to; `None` for a remote key
    /// of a shell the remote trail no longer holds.
    fn track(&self, key: BlockKey) -> Option<(&BlockTrack, u32)> {
        match key {
            BlockKey::Local(id) => Some((&self.local, id)),
            BlockKey::Remote { shell, id } => {
                (self.remote_shell == Some(shell)).then_some((&self.remote, id))
            }
            BlockKey::Saved { .. } => None,
        }
    }

    /// An owned copy of what [`Self::stripe`] reads, for the quit-time
    /// snapshot ([`crate::Session::final_history`]): the snapshot walks the
    /// grid under `Term` and the leaf lock does not go there. A copy of the
    /// two ledgers (16 bytes a block), once per pane at quit.
    pub(crate) fn saved_stripes(&self) -> SavedStripes {
        SavedStripes {
            local: self.local.blocks.clone(),
            remote: self
                .remote_shell
                .map(|shell| (shell, self.remote.blocks.clone())),
            running: self.running_blocks(),
        }
    }

    /// The identity of the block being written while the phase is `Input` —
    /// **without looking** at the mirror's state (the unconditional-mirror form of
    /// [`Self::suppressed_input`]).
    ///
    /// Its consumer is the first protected row when clearing the screen
    /// ([`crate::Session::clear_to_start`]): if the cursor's row is anchorless (an
    /// empty row of a multi-line input) the block is found from the anchor, and there
    /// the question is not "where is the line drawn" but "which rows are the input's"
    /// — whether the mirror is live does not change the answer. The second condition
    /// has the same reason as [`BlockTrack::running`]'s.
    pub(crate) fn input_block(&self) -> Option<u32> {
        if self.local.state?.phase != ShellPhase::Input {
            return None;
        }
        match self.local.blocks.last()? {
            (id, Outcome::Pending { .. }) => Some(id),
            (_, Outcome::Finished { .. }) => None,
        }
    }

    /// Where the quit-time snapshot of the scrollback stops
    /// ([`crate::Session::final_history`]).
    ///
    /// The anchor arm is [`Self::input_block`]'s answer, i.e. the `blocks`
    /// tier too (its prompt is the user's but carries our anchor); the
    /// "no state" arm is a shell that never marked — integration off or a
    /// shell we have no wrapper for — whose cursor row is the prompt.
    pub(crate) fn history_cut(&self) -> HistoryCut {
        if self.local.state.is_none() {
            return HistoryCut::BeforeCursor;
        }
        self.input_block()
            .map_or(HistoryCut::ThroughCursor, HistoryCut::Anchor)
    }

    /// The identity of the block the user is **typing right now** — `Some` if the
    /// input line will be suppressed from the grid, `None` otherwise.
    ///
    /// [`crate::Session::frame`] reads this **before** the `Term` lock (the same
    /// pattern as [`crate::Theme`]) and finds the anchor row with the returned
    /// identity: the range to suppress is from that row to the cursor's row.
    ///
    /// **Three conditions together and all three are mandatory:**
    ///
    /// - The phase is `Input` — the user is typing. At `Prompt` ZLE has not yet taken
    ///   the line, at `Running`/`Finished` what they typed has long since become the
    ///   grid's permanent content.
    /// - The mirror is `Live` — we can show the line **somewhere else**. `Idle` and
    ///   `Unavailable` are separately correct answers: in the first ZLE is not editing
    ///   a line (`line-finish` arrived), in the second there is a line we cannot show
    ///   and it **has** to stay on the grid, otherwise the user sees what they typed
    ///   nowhere. This tier of the gate is the reason [`DockStatus`] exists.
    /// - The ledger's last record is still open — the same as [`BlockTrack::running`]'s
    ///   second condition and for the same reason: a `B` arriving after an
    ///   identity-less `A` puts the phase in `Input`, while the ledger's last record
    ///   is the previous (finished) block and suppression would start from the
    ///   **wrong** row.
    pub(crate) fn suppressed_input(&self) -> Option<SuppressedInput> {
        // **The trail that holds the dock** ([`Self::input_track`]): the local
        // shell's, or — while our remote shell has taken the dock — the remote
        // one's, whose block the prompt's anchor names (`bateri://rblock/…`).
        let (track, remote) = self.input_track();
        if track.state?.phase != ShellPhase::Input {
            return None;
        }
        if self.dock_grid {
            // The grid is the source, so there is no mirror to be fresh or
            // stale and no text to measure: the frame finds the rows itself.
            return match track.blocks.last()? {
                (block, Outcome::Pending { .. }) => Some(SuppressedInput {
                    block,
                    remote,
                    grid: true,
                    blank: false,
                    from_anchor: false,
                    last_ink: None,
                    insert_keymap: false,
                    answers: self.dock.answers,
                }),
                (_, Outcome::Finished { .. }) => None,
            };
        }
        if self.dock.status != DockStatus::Live {
            return None;
        }
        match track.blocks.last()? {
            (block, Outcome::Pending { .. }) => Some(SuppressedInput {
                block,
                remote,
                grid: false,
                blank: self.dock.display_chars == 0 && self.dock.prebuffer.is_empty(),
                from_anchor: !self.dock.prebuffer.is_empty() || self.end_since.is_some(),
                last_ink: self.dock.last_ink,
                insert_keymap: self.dock.insert_keymap,
                answers: self.dock.answers,
            }),
            (_, Outcome::Finished { .. }) => None,
        }
    }

    /// Whether our remote shell has the dock now: it took it
    /// ([`Self::remote_dock`]), the pane shows a server's terminal
    /// ([`DockContext::server`]) and the remote session is on. Every dock
    /// reader that asked "is there a remote session" to say "no input row, no
    /// suppression" asks this too, and the answer is the same for all of them
    /// — the input row, the suppression, the caret's owner and the editing
    /// gate stand or fall together.
    pub(crate) fn remote_dock_on(&self) -> bool {
        self.remote_dock && self.context.server && self.context.remote.is_some()
    }

    /// The trail whose prompt the dock shows and the remote shell it belongs to
    /// (`None` for the local one): the remote trail while
    /// [`Self::remote_dock_on`], otherwise the local shell's, byte for byte.
    fn input_track(&self) -> (&BlockTrack, Option<RemoteShell>) {
        match self.remote_shell.filter(|_| self.remote_dock_on()) {
            Some(shell) => (&self.remote, Some(shell)),
            None => (&self.local, None),
        }
    }

    /// The phase of the shell that has the dock ([`Self::input_track`]).
    pub(crate) fn input_state(&self) -> Option<ShellState> {
        self.input_track().0.state
    }

    /// The key of the block being written on the shell that has the dock, or
    /// `None` if its last block is finished.
    fn pending_key(&self) -> Option<BlockKey> {
        let (track, remote) = self.input_track();
        match track.blocks.last()? {
            (id, Outcome::Pending { .. }) => Some(match remote {
                Some(shell) => BlockKey::Remote { shell, id },
                None => BlockKey::Local(id),
            }),
            (_, Outcome::Finished { .. }) => None,
        }
    }

    /// **The remote dock's gate** (the shell's identity, the pane, the
    /// phase), asked for every identified dock event: the event is taken only if
    ///
    /// - it names the shell the trail has seen ([`Self::remote_shell`], set by
    ///   its first mark) — a foreign mirror, an old bateri's integration in a
    ///   nested ssh and a second shell in tmux carry another identity or none;
    /// - the pane shows a server's terminal ([`DockContext::server`]), which is
    ///   what puts a remote shell of ours behind it: a plain `ssh` and `mosh`
    ///   have none, and the context row is all they get;
    /// - that shell is at its prompt: after its `A` and before its `C`. A nested
    ///   ssh or a program is `Running` on the trail, so the dock's input closes by
    ///   itself and opens again at the `A` that follows the nested session's `D`.
    ///   (`Prompt` and `Input` both: fish prints its `g` before the `B`.)
    pub(crate) fn remote_dock_gate(&self, shell: RemoteShell) -> bool {
        self.context.server && self.context.remote.is_some() && self.at_remote_prompt(shell)
    }

    /// Whether our remote shell is at its prompt, whichever shell it is.
    pub(crate) fn server_at_prompt(&self) -> bool {
        self.remote_shell
            .is_some_and(|shell| self.at_remote_prompt(shell))
    }

    /// Whether a dock event the gate turned away is our remote shell's, at its
    /// prompt, and only early: the pane has not yet been told it shows a server's
    /// terminal ([`DockContext::server`], [`DockContext::remote`]) — those two come
    /// from the main thread's probe and the application's registry, a turn behind the
    /// output that makes the probe retry. Everything else the gate asks stays asked:
    /// a foreign identity, a shell that has not spoken and a running command are not
    /// held, and a plain `ssh` — which has no shell of ours behind it, so no identity
    /// either — never gets here. Held events are bounded ([`HeldDock`]) and
    /// forgotten at the prompt's end.
    fn remote_dock_early(&self, shell: RemoteShell) -> bool {
        !(self.context.server && self.context.remote.is_some()) && self.at_remote_prompt(shell)
    }

    /// The identity and phase halves of [`Self::remote_dock_gate`], which the early
    /// hold ([`Self::remote_dock_early`]) asks as well: the event names the shell the
    /// trail has seen and that shell is at its prompt.
    fn at_remote_prompt(&self, shell: RemoteShell) -> bool {
        self.remote_shell == Some(shell)
            && self
                .remote
                .state
                .is_some_and(|state| matches!(state.phase, ShellPhase::Prompt | ShellPhase::Input))
    }

    /// Writes whether the pane shows a server's terminal; `true` if it changed.
    /// The gate's other half is the remote session ([`Self::set_remote`]); the
    /// caller ([`crate::Session::set_server`]) has checked it is there.
    ///
    /// Turning it on **opens the gate**: what the remote shell's prompt said while it
    /// was shut is taken now, in the order it was said and under the answers it
    /// carried ([`Self::release_held_dock`]). Turning it off ends the remote dock, as
    /// the pane no longer shows the terminal the line belongs to.
    pub(crate) fn set_server(&mut self, server: bool) -> bool {
        if self.context.server == server {
            return false;
        }
        self.context.server = server;
        if server {
            self.release_held_dock();
        } else {
            self.leave_remote_dock();
        }
        true
    }

    /// Takes the held events through the gate they were turned away from, and the
    /// prompt's `click_events` announcement with them. The gate is asked again for
    /// the whole batch: if the shell has gone on (a command runs, a different shell
    /// speaks) the marks have already forgotten them. `true` if the dock changed.
    fn release_held_dock(&mut self) -> bool {
        let held = std::mem::take(&mut self.held_dock);
        if held.events.is_empty() && !held.click_events {
            return false;
        }
        if !self
            .remote_shell
            .is_some_and(|shell| self.remote_dock_gate(shell))
        {
            return false;
        }
        self.click_events = held.click_events;
        let mut changed = false;
        for (answers, event) in &held.events {
            changed |= self.apply_remote_dock(event.as_event(), *answers);
        }
        changed
    }

    /// Applies a dock event that passed [`Self::remote_dock_gate`]; `true` if
    /// the dock changed, as [`Self::apply_dock`]'s answer.
    ///
    /// The **first** event of a remote session takes the dock: what the local
    /// prompt left in it (its editing word, its grid flag, a held line) is not the
    /// remote shell's and goes before the event is applied, and the dock's row
    /// appears — a change of its own, whatever the event says. **The branch is not
    /// taken**: the remote context row is `host` and its path, it carries no
    /// branch, and the local one must not be overwritten by a server's.
    fn apply_remote_dock(&mut self, event: DockEvent<'_>, answers: u64) -> bool {
        if matches!(event, DockEvent::Branch { .. }) {
            return false;
        }
        let took = !self.remote_dock;
        if took {
            self.reset_dock_surface();
            self.remote_dock = true;
        }
        self.apply_dock(event, answers) || took
    }

    /// Empties the dock's state — the line, the selection and scroll, the
    /// capabilities of the prompt, a held `line-finish` — for the one that takes
    /// the dock next. [`Self::click_events`] is not here: it comes with the `A`.
    fn reset_dock_surface(&mut self) {
        self.end_since = None;
        self.dock_selection = None;
        self.dock_scroll = None;
        self.dock_editable = false;
        self.dock_grid = false;
        self.dock_cells.clear();
        self.dock_pending = None;
        self.end_line();
    }

    /// The remote session's dock ends: the local shell's `A`/`D` (the one that
    /// ends the session, [`Self::apply`]) or a host that is no longer this one
    /// ([`Self::set_remote`]). A connection that drops leaves no remote `e`, so
    /// the remote line would hang in the dock until the local prompt's mirror
    /// replaced it.
    pub(crate) fn leave_remote_dock(&mut self) {
        self.held_dock.clear();
        if std::mem::take(&mut self.remote_dock) {
            self.reset_dock_surface();
        }
    }

    /// Writes the mirror's display (`PREDISPLAY ++ BUFFER ++ POSTDISPLAY`) into
    /// `into`, keeping its capacity; returns the caret's character index
    /// ([`DockState::cursor`], the same space).
    ///
    /// Its consumer is suppression's row arithmetic ([`crate::dock::grid_span`]) and
    /// it is called in the **same lock turn** as [`Self::suppressed_input`].
    /// `PREBUFFER` does not enter: on the grid those rows have long been printed with
    /// zsh's `PS2`, and they are not the subject of the layout-walking calculation.
    pub(crate) fn display_into(&self, into: &mut String) -> usize {
        into.clear();
        into.push_str(&self.dock.predisplay);
        into.push_str(&self.dock.buffer);
        into.push_str(&self.dock.postdisplay);
        self.dock.cursor
    }

    /// Publishes a line the frame read from the grid ([`Self::dock_grid`]) as
    /// the mirror, through the mirror's own entry ([`Self::apply_dock`]) so the
    /// selection's and the scroll's deletion rules, the `answers` stamp and
    /// every reader of [`Self::dock`] stay one path. `true` if it was written.
    ///
    /// **The gate is asked again here, under the lock.** The frame decided to
    /// read before the `Term` lock and the reader thread can have written `e`
    /// or `A` since; a stale publication would bring a finished line back to
    /// life (`apply_dock`'s `Update` also ends a held `line-finish`). The
    /// remote and raw-program arms are the same as the caret's: there the dock
    /// has no input row to fill.
    ///
    /// **Only a changed line is written**, so the stamp advances together with
    /// the text — a frame for an unrelated reason (a command's output, the
    /// clock) must not look like an answer to the user's last key. `answers`
    /// is read by the caller after the cells, never before: a stamp ahead of
    /// the text only loosens the typing animation's glyph bound.
    pub(crate) fn publish_grid(
        &mut self,
        staged: &DockState,
        cells: &[GridPos],
        block: impl Into<BlockKey>,
        answers: u64,
    ) -> bool {
        // The line was read for `block`; the reader thread can have run the
        // whole of `e C D A g B` since, and the new prompt is not that line.
        // The key carries the shell too: a remote trail's `1` is not the local
        // `1` the dock may have gone back to.
        let current = self.pending_key() == Some(block.into());
        if !current || !self.grid_open() {
            return false;
        }
        // The cells follow the grid in the same lock turn as the text, so a
        // click is always resolved against the line it was drawn with — and
        // they are replaced on their own: a resize moves a line without
        // changing a character, and `apply_dock` below would not run.
        self.dock_cells.clear();
        self.dock_cells.extend_from_slice(cells);
        if self.dock.status == DockStatus::Live && self.dock.same_line(staged) {
            return false;
        }
        self.apply_dock(DockEvent::Update(staged), answers);
        self.observe_caret();
        true
    }

    /// The frame found the grid-sourced line taller than the screen
    /// ([`crate::grid_input::Unlocated::Taller`]): the grid shows it, so the
    /// dock lets it go. Kept, the last line that fitted would stay in the dock
    /// — frozen, with the caret, under the line the user goes on typing in
    /// the grid. The mirror's answer to a line too big for the dock is the
    /// same ([`DockStatus::Unavailable`]: the line and its caret stay on the
    /// grid); the next line that fits is published `Live` again
    /// ([`Self::publish_grid`]). `true` if the dock changed.
    ///
    /// The gate is [`Self::publish_grid`]'s, asked again under the lock for
    /// its reasons — and one more: an `Unavailable` would end a held
    /// `line-finish`.
    pub(crate) fn release_grid(&mut self, block: impl Into<BlockKey>) -> bool {
        self.dock_cells.clear();
        let current = self.pending_key() == Some(block.into());
        if !current
            || !self.grid_open()
            || self.dock.status == DockStatus::Unavailable(DockFault::Tall)
        {
            return false;
        }
        self.apply_dock(DockEvent::Unavailable(DockFault::Tall), 0);
        self.observe_caret();
        true
    }

    /// Whether a grid-sourced line may be published and clicked at this
    /// moment: the shell said `g` at this prompt, the line is still being
    /// written, and the dock has an input row at all — a remote session whose
    /// shell has not taken the dock ([`Self::remote_dock_on`]) or a program
    /// reading the keyboard itself has none. The phase is the one of the shell
    /// that has the dock ([`Self::input_state`]).
    pub(crate) fn grid_open(&self) -> bool {
        self.dock_grid
            && self.end_since.is_none()
            && (self.context.remote.is_none() || self.remote_dock_on())
            && !self.raw_active()
            && self
                .input_state()
                .is_some_and(|state| state.phase == ShellPhase::Input)
    }

    /// Where on the grid the shell should be clicked to move its caret to the
    /// place the dock was just clicked at: the cell of the character the click
    /// landed before ([`DockSelection::click`]), from the cells the line was
    /// read from.
    ///
    /// `None` is every reason to send nothing: the shell did not announce
    /// clicks at this prompt ([`Self::click_events`]), the click was a drag,
    /// the caret is already there (a click that sends nothing must not advance
    /// the input generation either), the place is above the screen (a line
    /// that has scrolled into the history cannot be addressed), or the cells
    /// do not match the line on show — the safe side of each is a click that
    /// does nothing.
    ///
    /// **There is no freshness gate** like the mirror's `answers` one: the
    /// shell never answers a key, so there is no answer to wait for, and a key
    /// that changes nothing would close a stamp-based gate for good. The
    /// window is the time the shell takes to redraw after a key — the cells
    /// and the caret here are those of the last frame that read the grid.
    pub(crate) fn grid_click(&self) -> Option<GridPos> {
        if !(self.click_events && self.grid_open() && self.dock.status == DockStatus::Live) {
            return None;
        }
        // The mirror's `PREBUFFER` is empty for a grid-sourced line, so the
        // selection's index space is the line's own.
        let index = self.dock_selection?.click()?;
        if index == self.dock.cursor || self.dock_cells.len() != self.dock.display_chars + 1 {
            return None;
        }
        self.dock_cells
            .get(index)
            .copied()
            .filter(|place| place.line >= 0)
    }

    /// Who owns the caret at this moment and the remainder of the hold — the ledger-
    /// side face of [`caret_home`].
    ///
    /// [`crate::Session::frame`] reads this in the **same lock turn** as
    /// [`Self::suppressed_input`]: if taken in separate turns the two would belong to
    /// separate instants. The same reason gathers `home` and `hold_left` into one
    /// record — both come out of a single `now`.
    ///
    /// **The remainder is filled only while the hold is flipping the answer.** If the
    /// raw answer is already `Dock` there is nothing to wait for, and requesting a
    /// frame for an idle window would break the zero-frames-while-idle contract. All
    /// three of the clock's conditions are met here: the content genuinely changes
    /// (the caret moves **and** the fill count moves), one-shot, and the stop
    /// condition is named — the hold expired or the predicate returned to `Dock`.
    ///
    /// **The remote session comes before the hold**: on the remote
    /// there is no dock input line (`Cursor::input_rows == 0`), so there is no surface
    /// to take over either — the caret is on the grid, no hold. If the hold were
    /// applied afterward, a `set_remote` arriving right after `C` would seat the caret
    /// on the context line for 150 ms; the hold's reason (a caret coming back
    /// halfway) is moot here, because the remote state is lifted only by
    /// `D`/`A`/a new `C`. The remainder is `None` too: no frame is requested for an
    /// answer that is not flipped. The raw answer's stamp ([`Self::observe_caret`])
    /// does not look at this — the remote state does not change the phase.
    ///
    /// **A program reading the keyboard itself, the same** ([`Self::raw_active`]):
    /// the dock has no input row then either, and the bit can arrive inside the
    /// hold that follows `C` — a held answer would give the caret to a dock that
    /// draws no row and the grid's cursor would be hidden with it.
    pub(crate) fn caret(&self, now: Instant) -> CaretDecision {
        if (self.context.remote.is_some() && !self.remote_dock_on()) || self.raw_active() {
            return CaretDecision {
                home: CaretHome::Grid,
                hold_left: None,
            };
        }
        let held = HANDOVER_HOLD
            .checked_sub(now.saturating_duration_since(self.caret_since))
            .filter(|left| !left.is_zero());
        let status = self.caret_status();
        let home = caret_home(self.input_state(), status, held.is_some());
        // The two answers being compared pass through the **same gate** and differ only
        // in `held`: deriving the raw answer through a second path (calling
        // `caret_home_raw` directly) would make it possible for the two to diverge. If
        // they diverged, `home != raw` would hold in an arm where the hold was never
        // applied too, and the window would request a frame every 150 ms that changed
        // nothing — the silent-leak class for which the `quiet=` token is the last line
        // of defense.
        let unheld = caret_home(self.input_state(), status, false);
        CaretDecision {
            home,
            // The remainder derives from **the answer having been flipped**, not from a
            // separate condition: if the two were written separately they could diverge and a
            // frame would be requested for nothing in an arm where the hold did not apply
            // (`Unavailable`). One sentence: if the hold flipped the answer, it has a
            // remainder.
            hold_left: held.filter(|_| home != unheld),
        }
    }

    /// A block's stripe; `None` → **not drawn**.
    ///
    /// The one place where the ledger and the phase meet, and the two are already
    /// under the same leaf lock — if they were separate, a frame could read an
    /// inconsistent pair between the two halves of a mark.
    ///
    /// The running block's color comes **from the phase, not the ledger** (that is why
    /// the [`Self::running_blocks`] parameter is in the signature, the one rule-bound
    /// exception): since `D` has not arrived its record in the ledger is `Pending`
    /// and `Pending` itself does not mean "running".
    ///
    /// The four states not drawn are in a single `match`, because all four are part of
    /// the same thesis — not drawing the unknown wrongly:
    ///
    /// - the identity is not in the ledger (the ring wrapped around or it was never
    ///   seen),
    /// - `Pending` but not running (an Enter pressed on an empty prompt, a pending
    ///   prompt),
    /// - `Finished(None)`: the command finished but the code could not be read —
    ///   there is no neutral role for "finished" and imitating a nonexistent role
    ///   with `accent` would be showing a non-running block as running.
    ///
    /// A restored block ([`BlockKey::Saved`]) carries its colour in the key.
    pub(crate) fn stripe(&self, key: BlockKey, running: RunningBlocks) -> Option<Stripe> {
        if let BlockKey::Saved { stripe, .. } = key {
            return Some(stripe);
        }
        let (track, id) = self.track(key)?;
        track.stripe(id, running.is(key))
    }

    /// The block's **drawable** duration; `None` in every state that produces no
    /// counter.
    ///
    /// Two sources, one question: the clock's age for a running block, the ledger's
    /// record for a finished one. If asked separately the caller would have to ask the
    /// "is this block running" question a second time and could diverge from
    /// [`Self::stripe`] — both take `running` **from outside**, so in the same frame
    /// they look at the same answer.
    ///
    /// The threshold is **not applied** here: "did it exceed one second" is a drawing
    /// decision and the drawing side ([`crate::Session::frame`]) supplies it. If it
    /// were applied here the path computing the clock's next tick would have to know
    /// the threshold a second time.
    pub(crate) fn duration(&self, key: BlockKey, running: RunningBlocks) -> Option<Duration> {
        let (track, id) = self.track(key)?;
        track.duration(id, running.is(key))
    }

    /// Which picture of the ledgers [`Self::stripe`] would read now: when
    /// two answers are equal, every block's stripe is what it was — the
    /// scroll bar's block marks are not resolved again from the same picture
    /// (`TrackMarks`).
    pub(crate) fn revision(&self) -> LedgerRevision {
        LedgerRevision {
            local: self.local.blocks.revision,
            remote: self
                .remote_shell
                .map(|shell| (shell, self.remote.blocks.revision)),
            running: self.running_blocks(),
        }
    }

    /// A block's record as its ledger keeps it, and whether it is the
    /// running one — the scroll bar tip's exit, duration and start
    /// (`Session::block_info`). `None` for a restored block, whose ledger
    /// died with the old shell, and for an identity the ring lost.
    pub(crate) fn outcome(&self, key: BlockKey) -> Option<(Outcome, bool)> {
        let (track, id) = self.track(key)?;
        Some((track.blocks.get(id)?, self.running_blocks().is(key)))
    }
}

/// [`ShellLog::revision`]'s answer: the ledgers' revisions and the running
/// blocks — everything a stripe is read from but the key itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LedgerRevision {
    local: u64,
    remote: Option<(RemoteShell, u64)>,
    running: RunningBlocks,
}

/// Reduces a [`Duration`] to milliseconds, saturating.
///
/// Narrowing with `as` would wrap: a command that runs longer than 49 days (a
/// nohup'd build, a forgotten `tail -f`) would restart the counter from zero.
/// Saturation is wrong but **monotonic**; wrapping is wrong and surprising.
fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

/// The counter's threshold — a command shorter than this never produces a
/// counter.
///
/// **A design constant, not a measurement**: `0.01s` next to every `ls` would be noise, while a command
/// that exceeds one second raises two questions — while running "is it hung", when
/// finished "how long did it take" — and the answer to both is the same number.
/// Other terminals make the same threshold a setting
/// (`command_duration_threshold`); ours is constant today.
pub(crate) const COUNTER_FLOOR: Duration = Duration::from_secs(1);

/// The counter's resolution — separate for a **running** and a **finished**
/// command, and the reason for the distinction is both reading and battery.
///
/// A running counter requests a frame at every change (the clock). If it
/// showed tenths it would be **ten frames per second**, yet the question asked
/// while running is "is it hung" and the decimal is just noise. A finished value
/// is **frozen**: it costs no frames, so there the decimal's cost is zero and its
/// information is real — for someone comparing two runs `2.1s` and `2.9s` differ.
///
/// The visible result: the counter advances as `1s, 2s, 3s` and when the command
/// ends it **settles** as `3.4s`. Not a jump, a firming up.
///
/// **The decimal's boundary is the seconds tier, not ten seconds** (user
/// decision): a finished `45s` also settles as `45.3s`, because the "real number"
/// question holds after ten seconds too and costs nothing. From the minutes tier
/// the decimal drops — `1m 05.3s` is both long and unreadable; what is sought
/// there is already the rough magnitude.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Precision {
    /// A running command: whole seconds.
    Whole,
    /// A finished command: tenths below a minute.
    Tenths,
}

/// The time remaining until the running counter's next **visible** change.
///
/// The clock's only input and a direct consequence of the format:
/// since a running counter shows whole seconds the boundary is the next whole
/// second. If the format changes this place has to change too and the two sit side
/// by side — `bt-gpu` never asks the "when" question, it only waits for the given
/// duration.
///
/// Below the threshold the next change is the counter's **appearance**: if the
/// first frame of `sleep 5` is drawn before the threshold the clock is set to 1
/// second, not 16 ms.
///
/// **Two consumers, one copy:** the counter's frame clock (`Cursor::next_tick`)
/// and the tab bar's open summary card, whose running time is meant to change
/// on the same tick as the counter it stands for — so it asks here rather than
/// keeping a second idea of "the next second".
pub fn next_tick(elapsed: Duration) -> Duration {
    if elapsed < COUNTER_FLOOR {
        return COUNTER_FLOOR - elapsed;
    }
    let period = counter_period(elapsed);
    // The time remaining to the next whole boundary. If the remainder is zero the
    // full period returns: a zero-duration clock would put the callback in a loop.
    let since =
        Duration::from_nanos(u64::try_from(elapsed.as_nanos() % period.as_nanos()).unwrap_or(0));
    period - since
}

/// Where [`counter_period`] changes: the seconds tier ends and the minutes tier begins.
const COUNTER_HOUR: Duration = Duration::from_secs(3600);

/// How long one visible step of a running counter lasts at `elapsed`: a
/// second, and a minute from the hour tier on — [`next_tick`]'s period.
///
/// **A separate resolution per tier.** In the hour tier the text (`1h 07m`)
/// changes once a minute; waking every second would have an hour draw 3540
/// **identical** frames (found in review) and we would be the first to
/// violate the "content must genuinely change" condition we just wrote into the
/// module header.
pub fn counter_period(elapsed: Duration) -> Duration {
    if elapsed < COUNTER_HOUR {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(60)
    }
}

/// A running command's counter text for `elapsed` — whole seconds, then the
/// minutes and hours tiers ([`Counter`], [`Precision::Whole`]) — or `None`
/// below [`COUNTER_FLOOR`], where the counter does not show. The tab bar's
/// summary card says a running command's time with it, the same text the
/// block's row shows; an allocation per call, so not for the frame path.
pub fn running_counter(elapsed: Duration) -> Option<String> {
    (elapsed >= COUNTER_FLOOR).then(|| Counter::new(elapsed, Precision::Whole).as_str().to_owned())
}

/// A finished command's duration text for `elapsed` — tenths under a minute
/// ([`Precision::Tenths`]), the form the block's row and the summary card give — or `None` below
/// [`COUNTER_FLOOR`], where a duration is noise next to every `ls`. The command history says
/// how long a command took with it; an allocation per call, so not for the frame path.
pub fn finished_counter(elapsed: Duration) -> Option<String> {
    (elapsed >= COUNTER_FLOOR).then(|| Counter::new(elapsed, Precision::Tenths).as_str().to_owned())
}

/// The counter's text — **on the stack**, no per-frame allocation.
///
/// With `String` it would be one allocation per frame for every running block: the
/// text changes once a second but is regenerated every frame.
///
/// The ceiling comes from the longest representable text and is not a fixed
/// guess: the duration is `u32` milliseconds, that is at most ~1193 hours, so the
/// longest text is `"1193h 03m"` — nine bytes. The buffer is tied by a test
/// ([`the_longest_counter_fits_the_buffer`]).
pub(crate) struct Counter {
    text: [u8; Counter::CAPACITY],
    len: usize,
}

impl Counter {
    const CAPACITY: usize = 12;

    /// Converts the duration to text.
    ///
    /// Four tiers and all from the reading question: tenths, seconds, minutes, hours.
    /// Truncation is deliberate **in place of rounding**: while writing `1.9s` there
    /// must not be a command that has passed 2.0 seconds; the counter is honest
    /// backwards, not forwards.
    pub(crate) fn new(duration: Duration, precision: Precision) -> Self {
        let mut counter = Self {
            text: [0; Self::CAPACITY],
            len: 0,
        };
        let secs = duration.as_secs();
        // `write!` returns a `fmt::Result` and the only error arm is the buffer filling
        // — which cannot be represented given the ceiling above, its guard is
        // `the_longest_counter_fits_the_buffer`. Instead of swallowing the result it is
        // tied with `debug_assert`: no panic on the PTY path.
        let written = if precision == Precision::Tenths && secs < 60 {
            let tenths = duration.as_millis() / 100;
            write!(counter, "{}.{}s", tenths / 10, tenths % 10)
        } else if secs < 60 {
            write!(counter, "{secs}s")
        } else if secs < 3600 {
            write!(counter, "{}m {:02}s", secs / 60, secs % 60)
        } else {
            write!(counter, "{}h {:02}m", secs / 3600, (secs / 60) % 60)
        };
        debug_assert!(written.is_ok(), "counter buffer is full: {duration:?}");
        counter
    }

    pub(crate) fn as_str(&self) -> &str {
        // The only writing path is `write_str` and it takes `&str`, so the buffer is
        // always valid UTF-8. The corrupt arm falls to an empty string: panicking for a
        // counter would violate the no-panic-on-the-PTY-path ban.
        std::str::from_utf8(&self.text[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for Counter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        let slot = self.text.get_mut(self.len..end).ok_or(fmt::Error)?;
        slot.copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// The mark arm's OSC number — FinalTerm's "semantic prompt".
///
/// Not our choice but a contract we comply with: iTerm2, kitty, WezTerm, VS Code
/// and Ghostty read the same number, so our script produces blocks under them too.
const MARK_OSC: u32 = 133;

/// The mirror arm's OSC number — **our** sequence.
///
/// The number itself is a decision and has two criteria:
///
/// **It must not collide.** The exclusion list was not recalled by hand, it was
/// grepped: the numbers our parser (`vte-0.15.0/src/ansi.rs`, `osc_dispatch`)
/// interprets are 0, 2, 4, 8, 10–12, 22, 50, 52, 104 and 110–112; everything else
/// falls to the `unhandled` arm. On top of that the owned numbers of common
/// integrations: 7 (cwd), 9 (ConEmu/Windows Terminal), 133, 633 (VS Code), 777
/// (urxvt), 1337 (iTerm2/WezTerm), 9278 (Warp), 30001–30002 (kitty). 8133 is in
/// none of them.
///
/// **It must be short.** The number enters the stream **per** keystroke; a
/// six-digit number means two extra bytes on every stroke. Four digits, with a
/// prefix saying it is `133`'s second arm: `8133`.
///
/// **What happens in another terminal:** practically nothing, because the wrapper
/// is loaded only under bateri's `ZDOTDIR` — a foreign terminal never sees this
/// sequence. The only exception is `tmux`/`screen` running **inside** bateri, and
/// both drop an OSC they do not recognize.
const DOCK_OSC: u32 = 8133;

/// The upper bound of the `ESC ] 133 ;` payload, in bytes.
///
/// **A design constant, not a measurement.** Standard payloads consist of a single
/// letter and a few key-values (`A;aid=12345`, `D;0;aid=12345`); 256 bytes is an
/// order of magnitude above them. The bound's job is not to hit a performance
/// threshold but to keep a corrupt or malicious stream from growing memory
/// without sending a terminator — a sequence exceeding the bound is dropped and
/// the scanner returns to idle.
const PAYLOAD_LIMIT: usize = 256;

/// The upper bound of the `ESC ] 8133 ;` payload, in bytes.
///
/// [`PAYLOAD_LIMIT`] (256) is **wrong** for this arm: a command line alone exceeds
/// it. The number was derived, not chosen:
///
/// - A 4096-character input — twenty lines in a 200-column window, orders of
///   magnitude above a hand-typed command line.
/// - At worst 4 bytes of UTF-8 per character → 16 KiB.
/// - base64's 4/3 inflation → ~21 KiB.
/// - `region_highlight` is of the same order: syntax highlighting leaves one
///   record per token and ~30 bytes per record.
/// - Rounded ceiling: **64 KiB**.
///
/// **What it governs:** not correctness but the dock's *usability*. A line that
/// exceeds it becomes visible via [`DockFault::Overflow`] and the input stays on
/// the grid — the user still sees what they type, just not in the dock.
const DOCK_PAYLOAD_LIMIT: usize = 64 * 1024;

/// The number a shell's completion request comes on ([`complete`]); why it is not
/// a letter of [`DOCK_OSC`] is that module's to say.
const COMPLETE_OSC: u32 = 8134;

/// The upper bound of the `ESC ] 8134 ;` payload, in bytes: [`complete::MAX_ITEMS`]
/// matches of 128 bytes each, word and description together. The shell counts to
/// the same bound and says it has more matches than it sent, so a payload past it
/// is no request of ours and is dropped without a word: the shell lists the
/// matches itself when no answer comes.
const COMPLETE_PAYLOAD_LIMIT: usize = 256 * 1024;

/// The directory arm's OSC number — not our choice but a contract we comply with.
///
/// `7` is the de facto standard for "working directory": iTerm2, kitty, WezTerm,
/// GNOME Terminal and VS Code read the same number, and oh-my-zsh's
/// `termsupport.zsh` prints the same number. Had we chosen our own number we would
/// see only what our own script prints.
///
/// **`vte` does not recognize it** and this is the same situation as
/// [`DOCK_OSC`]: the payload falls into `osc_dispatch`'s `unhandled` arm and is
/// discarded (`vte-0.15.0/src/ansi.rs`; the interpreted numbers are 0, 2, 4, 8,
/// 10–12, 22, 50, 52, 104 and 110–112). So it is not "alacritty's `Title` event
/// is silently dropped" — **no event is born at all**; the directory can be seen
/// only through this arm.
const CWD_OSC: u32 = 7;

/// The upper bound of the `ESC ] 7 ;` payload, in bytes.
///
/// The number was derived, not chosen (the precedent is [`DOCK_PAYLOAD_LIMIT`]):
///
/// - On macOS a path's ceiling is `PATH_MAX`, that is 1024 bytes.
/// - At worst every byte is percent-encoded → 3072.
/// - On top of that the `file://` scheme and the authority section.
/// - Rounded ceiling: **4 KiB**.
///
/// **The consequence of exceeding it is silent** and this is deliberately
/// separate from the mirror's visible overflow (`DockFault`): an input line we
/// cannot show makes the user lose what they typed, while a directory we cannot
/// show only leaves the previous value on screen and the next prompt refreshes it.
const CWD_PAYLOAD_LIMIT: usize = 4 * 1024;

/// The reasonable upper bound of the number prefix; a sequence exceeding it is not
/// ours.
///
/// It exists so that the counter does not overflow in a stream that prints digits
/// after `ESC ]` without a terminator; there is no OSC number six digits away from
/// `133`.
const MAX_OSC_NUMBER: u32 = 999_999;

/// The reasonable upper bound of a CSI parameter; a sequence exceeding it is not
/// ours.
///
/// The precedent is [`MAX_OSC_NUMBER`] and it does the same job: so that the
/// counter does not overflow in a stream with no terminator. The penalty for
/// exceeding it goes the same way — the sequence is **not dropped**, it just goes
/// unrecognized; there is no ED parameter six digits away from `2`.
const MAX_CSI_PARAM: u32 = 999_999;

/// ED's "clear the whole screen" parameter: `CSI 2 J`.
///
/// There is **no arm** for `3J` (`ClearMode::Saved`) and RIS and the reason is the
/// same for both: both call `clear_history()` (`term/mod.rs:1806`, for RIS
/// `grid/mod.rs:341`), so `history_size()` drops to zero and the "fill the gap with
/// scrollback" rule closes **by itself**. Adding a third arm would be closing a
/// path a second time that is already closed by a flag.
const ERASE_ALL: u32 = 2;

/// DEC private mode 2004, bracketed paste: `CSI ? 2004 h` switches it on. A
/// line editor turns it on at its prompt (zsh's ZLE, bash's readline, fish) —
/// after the running command's `C`, i.e. inside an ssh, the remote shell's
/// prompt: the user is logged in. The local zsh turns it off
/// before `C` (`zle_bracketed_paste`), so its own never counts.
const BRACKETED_PASTE: u32 = 2004;

/// `CSI 16 t`: the program asks for a cell's size in pixels. `vte` has no arm
/// for it (the `t` arms are the window ops 14, 18, 22, 23), so the scanner is
/// where it is seen; the answer is the session's, from the size it told the PTY.
const CELL_SIZE_REPORT: u32 = 16;

/// Where the scanner is. What has to survive a chunk boundary is **not** the
/// payload itself but this whole state: "I saw ESC" and "I'm in the middle of the
/// digits" are also carried between two `read()`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanState {
    /// Outside a sequence; searching for the next `ESC`.
    Ground,
    /// `ESC` seen, `]` (OSC) or `[` (CSI) expected.
    Escape,
    /// `ESC ]` seen, the OSC number is being collected.
    Number,
    /// One of our numbers and `;` seen; the payload is being collected into that arm's buffer.
    Payload(Arm),
    /// Not our sequence (or it exceeded the bound): skipping until the terminator.
    Skip,
    /// `ESC [` seen; tracked until the CSI terminator.
    Csi(CsiScan),
}

/// As much of a CSI sequence as concerns us.
///
/// **There is no buffer and there will not be:** the three sequences we recognize
/// have a single number as their parameter, so there is no payload to collect
/// either. `vte`'s four CSI states (`advance_csi_entry`, `_param`,
/// `_intermediate`, `_ignore`) descend to a **single** state for us, because the
/// question we ask is narrow: "is this sequence `CSI 2 J`, `CSI ? 2004 h` or `CSI 16 t`".
/// The answer for any sequence with an intermediate byte, a marker other than a
/// leading `?` or a second parameter is the same — no — and [`Self::simple`]
/// carries that answer.
///
/// `Default` is **not derived**: if it were derived it would be `simple: false`,
/// that is "no sequence is recognized" — a silently wrong start. The one correct
/// start is named [`CsiScan::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CsiScan {
    /// The single collected parameter.
    param: u32,
    /// Whether any digit was seen. A parameterless `CSI J` means **ED 0** (from the
    /// cursor down), that is, not our sequence; without a separate flag `param`'s zero
    /// would be confused with "never written".
    has_digit: bool,
    /// Whether the sequence is still "single-parameter, no intermediate bytes, at
    /// most a leading `?`".
    simple: bool,
    /// Whether the sequence opened with the private marker `?` (DEC private mode,
    /// `CSI ? 2004 h`). Only a **leading** `?` counts; any other
    /// marker or a `?` after a digit clears [`Self::simple`].
    private: bool,
}

impl CsiScan {
    /// The state right after `ESC [`.
    fn new() -> Self {
        Self {
            param: 0,
            has_digit: false,
            simple: true,
            private: false,
        }
    }

    /// Takes a parameter byte (a digit) or an intermediate byte, a separator or a
    /// private marker (0x20–0x3f).
    fn take(&mut self, byte: u8) {
        if byte.is_ascii_digit() {
            self.param = self
                .param
                .saturating_mul(10)
                .saturating_add(u32::from(byte - b'0'));
            self.has_digit = true;
            if self.param > MAX_CSI_PARAM {
                self.simple = false;
            }
        // Intermediate bytes (0x20–0x2F), parameter separators (`;`, `:`) and private
        // markers (`<=>?`) — the answer for all three is the same: the sequence is not
        // ours, but **the framing continues**. `ESC [ ? 1049 h` neither sets a flag nor
        // gets us stuck.
        } else if byte == b'?' && self.simple && !self.has_digit && !self.private {
            self.private = true;
        } else {
            self.simple = false;
        }
    }

    /// Whether the sequence is `CSI 2 J` — terminator included.
    fn is_erase_all(&self, final_byte: u8) -> bool {
        self.simple
            && !self.private
            && self.has_digit
            && self.param == ERASE_ALL
            && final_byte == b'J'
    }

    /// Whether the sequence is `CSI 16 t` — the cell size in pixels asked for.
    fn is_cell_size_query(&self, final_byte: u8) -> bool {
        self.simple
            && !self.private
            && self.has_digit
            && self.param == CELL_SIZE_REPORT
            && final_byte == b't'
    }

    /// Whether the sequence is `CSI ? 2004 h` — bracketed paste switched on, the
    /// remote shell's prompt (a login signal).
    fn is_paste_on(&self, final_byte: u8) -> bool {
        self.simple
            && self.private
            && self.has_digit
            && self.param == BRACKETED_PASTE
            && final_byte == b'h'
    }
}

/// The scanner's two arms; which buffer and which parser the payload goes to.
///
/// Carried inside the state, not in a separate field: that the arm is **always**
/// known while the payload is being collected is guaranteed by the shape of the
/// type — a separate field would look meaningful in `Ground` too and the "which
/// arm are we in" question could be answered from two places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// [`MARK_OSC`] — the mark arm.
    Mark,
    /// [`DOCK_OSC`] — the mirror arm.
    Dock,
    /// [`CWD_OSC`] — dizin kolu.
    Cwd,
    /// [`STATUS_OSC`] — the program status arm.
    Status,
    /// [`PROGRESS_OSC`] — ConEmu's progress, on iTerm2's notification number; a payload
    /// that is no progress report may be the notification ([`notify::osc9`]).
    Progress,
    /// [`NOTIFY_OSC`] — urxvt's notification.
    Notify,
    /// [`COMPLETE_OSC`] — what the shell offers for the word at the caret.
    Complete,
}

/// The answer of [`ShellLog::apply_scan_answering`]: the notifications the reader
/// thread will give after releasing the lock.
///
/// One return path, two notifications: opening a second path (a flag in the
/// ledger, a separate query) would tie the notification to a second turn of the
/// lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScanOutcome {
    /// The title's input changed — a different local directory or the deletion of the
    /// remote state → [`crate::Wake::title_changed`].
    pub(crate) title: bool,
    /// The phase **moved** to `Running` → [`crate::Wake::command_started`].
    pub(crate) started: bool,
    /// Our identified `A` arrived: the shell reached the prompt. Its
    /// consumer is the session's first input (`SessionOptions::initial_input`); an
    /// identity-less `A` does not count — the `A` of the far end of ssh or of another
    /// tool does not say our shell reached the prompt.
    pub(crate) prompt: bool,
    /// The remote bootstrap's `up` was recorded ([`ShellLog::remote_up`])
    /// → [`crate::Wake::remote_up`].
    pub(crate) up: bool,
    /// A `D` reached the local ledger (past the remote session's gate): with
    /// [`Self::prompt`] → [`crate::Wake::phase_edge`].
    pub(crate) ended: bool,
    /// The dock's mirror or context changed → [`crate::Wake::mirror_changed`].
    pub(crate) mirrored: bool,
    /// Our remote shell's command started or ended ([`ShellLog::apply_remote`])
    /// → [`crate::Wake::remote_command_edge`]. Not [`Self::ended`]: that edge is
    /// the local command's, and every remote command would add its traffic for a
    /// trail the next local edge carries anyway.
    pub(crate) remote_edge: bool,
    /// Our remote shell's command **ended**: a `D` with `bt_remote=`, in a pane that has a remote
    /// session. The part of [`Self::remote_edge`] that says a program on the server is over, which
    /// the view protocol needs apart from the starts; it is only said, and ends no view without
    /// the person's ⌃C (the stream cannot be believed, §10.3).
    pub(crate) remote_ended: bool,
    /// A program status record changed or went (`OSC 7501`, or the prompt that
    /// ended what it reported) → [`crate::Wake::program_status_changed`].
    pub(crate) status: bool,
    /// A program asked for a notification → [`crate::Wake::notification`].
    pub(crate) notified: bool,
    /// The completion request that waits for an answer came, changed or went
    /// ([`ShellLog::completion`]) → [`crate::Wake::completion_changed`].
    pub(crate) completion: bool,
    /// The shell's environment report or the directory it was made in
    /// changed → [`crate::Wake::environment_changed`].
    pub(crate) environment: bool,
}

/// The event the scanner hands out.
///
/// Two arms in a single `enum`, because one call: the reader thread takes the lock
/// per event and two separate callbacks would produce two separate lock turns.
///
/// `Update` **lends**, it does not take ownership: the mirror's decoded state sits
/// in the scanner's own buffer and the consumer takes it under the lock with
/// `clone_from`. If it took ownership it would produce three `String`s and a `Vec`
/// per keystroke ([`DockState`]'s doc).
pub(crate) enum ScanEvent<'a> {
    Mark(Mark),
    /// A mark carrying `bt_remote=` ([`RemoteMark`]): its own arm, so the local
    /// [`ShellLog::apply`] cannot receive it.
    RemoteMark(RemoteMark),
    Dock(DockEvent<'a>),
    /// A dock event carrying our remote shell's identity (`8133;bt_remote=<P>.<S>.<n>;…`,
    /// [`split_remote`]): its own arm, as [`Self::RemoteMark`] is, so that the arm
    /// that drops a remote session's foreign 8133 cannot receive it and the gate that
    /// takes it ([`ShellLog::remote_dock_gate`]) cannot receive a foreign one.
    RemoteDock {
        shell: RemoteShell,
        event: DockEvent<'a>,
    },
    /// The working directory, the **resolved** full path, and whether the authority is
    /// this machine ([`LOCAL_AUTHORITIES`]). A rejected URI produces no event at all:
    /// there is no "directory could not be read" state, because the right answer is to
    /// leave the old one. A foreign authority is not rejected, it goes
    /// to the remote slot ([`ShellLog::apply_scan_answering`]).
    Cwd {
        path: &'a str,
        local: bool,
    },
    /// `CSI ? 2004 h`: a line editor switched bracketed paste on.
    /// An **event**, not a counter like `CSI 2 J`'s: its meaning depends on
    /// where it falls between the marks of the same read (a local prompt's
    /// before `C`, the remote shell's after the remote state is set), so it
    /// is applied in stream order ([`ShellLog::note_paste_on`]).
    PasteOn,
    /// `8133;f;{code}`: the remote bootstrap fell back to a plain login shell
    /// ([`DockContext::remote_setup`]). On the mirror's number but **not**
    /// a [`DockEvent`]: the remote session's gate on the dock must not
    /// swallow it, and it never touches the mirror's state.
    RemoteSetup(RemoteSetupFault),
    /// `8133;i;up;{nonce}`: the remote bootstrap started
    /// ([`ShellLog::remote_up`]). `f`'s twin: on the mirror's number, not a
    /// [`DockEvent`]. Owned: it arrives once per connection.
    RemoteUp(String),
    /// `OSC 7501 ; ?`: a program asks whether the terminal reads program status.
    /// Answered by the reader ([`crate::program_status::SUPPORT_REPLY`]); it touches
    /// no state, so it never takes the ledger's lock.
    StatusQuery,
    /// `CSI 16 t`: a program asks for the cell's size in pixels. Answered by
    /// the reader like [`ScanEvent::StatusQuery`] (the size is the session's,
    /// not the ledger's), so it never takes the ledger's lock.
    CellSizeQuery,
    /// A program status report ([`crate::program_status::parse`]): owned, because
    /// it is rare — a program reports when its state changes, not per keystroke.
    Status(Report),
    /// `OSC 9 ; 4 ; …` mapped onto the root record ([`program_status::progress`]);
    /// applied only until a program has reported with `OSC 7501`.
    Progress(Report),
    /// A notification a program asked for (`OSC 9 ; text`, `OSC 777 ; notify ; …`):
    /// owned, rare.
    Notify(Notification),
    /// What a shell says about completing the word at its caret ([`complete`]);
    /// `shell` is our remote shell's identity, `None` the local form, as for the
    /// dock's events. Owned: one per Tab.
    Complete {
        shell: Option<RemoteShell>,
        event: CompletionEvent,
    },
}

/// The mirror arm's events.
pub(crate) enum DockEvent<'a> {
    /// The line was refreshed; its decoded state is on loan.
    Update(&'a DockState),
    /// `line-finish`: ZLE released the line.
    End,
    /// A mirror arrived but could not be read. **The signal is here**: a silent
    /// `Skip` arm would tell the caller nothing.
    Unavailable(DockFault),
    /// The git branch; an empty body means "not a repository". It comes from the
    /// mirror's channel (`precmd` prints it) but does not touch the mirror's
    /// **state**. The shell's environment report rides with it
    /// ([`ShellEnvironment`]; all empty from a script that predates it).
    Branch {
        branch: &'a str,
        environment: &'a ShellEnvironment,
    },
    /// The editing widget is bound at this prompt (`line-init`); does not touch
    /// the mirror's state ([`ShellLog::dock_editable`]).
    Editable,
    /// The input line of this prompt is read from the grid, not mirrored
    /// ([`ShellLog::dock_grid`]); does not touch the mirror's state.
    Grid,
}

/// Our remote shell's dock events that reached the gate early ([`ShellLog::remote_dock_early`]),
/// owned, until the gate opens ([`ShellLog::set_server`]). One prompt's worth: the
/// remote shell's own marks forget them (`A` starts the set again, `C` and `D` end
/// it), the session's edges too ([`ShellLog::leave_remote_dock`]).
///
/// Bounded twice: adjacent mirror updates collapse into the last one (the line is
/// the line, however many redraws it took) and the queue keeps [`HeldDock::LIMIT`] events
/// — a prompt says `g`, `w`, a mirror and, at ⏎, `e`.
#[derive(Debug, Default)]
struct HeldDock {
    /// fish's `A;click_events=1` of the prompt the events belong to: an announcement
    /// of the mark, not an event, which the shut gate does not record either.
    click_events: bool,
    /// The events with the `answers` stamp each arrived under — a mirror held
    /// across a key is the answer to the keys before it, not to the later ones.
    events: Vec<(u64, HeldEvent)>,
}

#[derive(Debug)]
enum HeldEvent {
    Update(DockState),
    End,
    Unavailable(DockFault),
    Editable,
    Grid,
}

impl HeldEvent {
    /// The event as the live path would have lent it.
    fn as_event(&self) -> DockEvent<'_> {
        match self {
            Self::Update(line) => DockEvent::Update(line),
            Self::End => DockEvent::End,
            Self::Unavailable(fault) => DockEvent::Unavailable(*fault),
            Self::Editable => DockEvent::Editable,
            Self::Grid => DockEvent::Grid,
        }
    }
}

impl HeldDock {
    const LIMIT: usize = 8;

    fn clear(&mut self) {
        self.click_events = false;
        self.events.clear();
    }

    fn push(&mut self, event: DockEvent<'_>, answers: u64) {
        let held = match event {
            DockEvent::Update(line) => {
                if let Some((stamp, HeldEvent::Update(last))) = self.events.last_mut() {
                    last.clone_from(line);
                    *stamp = answers;
                    return;
                }
                HeldEvent::Update(line.clone())
            }
            DockEvent::End => HeldEvent::End,
            DockEvent::Unavailable(fault) => HeldEvent::Unavailable(fault),
            DockEvent::Editable => HeldEvent::Editable,
            DockEvent::Grid => HeldEvent::Grid,
            // The remote context row carries no branch ([`ShellLog::apply_remote_dock`]).
            DockEvent::Branch { .. } => return,
        };
        if self.events.len() == Self::LIMIT {
            self.events.remove(0);
        }
        self.events.push((answers, held));
    }
}

/// The state machine that pulls two OSC numbers out of the stream.
///
/// **The number decision is made early:** every sequence that is not ours falls to
/// `Skip` without touching the buffer. Otherwise every legitimate OSC 52 copy
/// (kilobytes, megabytes) would enter the "sequence exceeding the bound" path and
/// what the bound distinguishes would be lost.
///
/// **The buffers of the two arms are separate.** If a single buffer were shared,
/// either 133's narrow bound would truncate the mirror or the mirror's wide bound
/// would give up what 133 protects (a stream with no terminator growing memory) —
/// one buffer cannot fit two bounds at once.
pub(crate) struct Scanner {
    state: ScanState,
    /// The payload after `133;`; filled only for our sequence and reused with
    /// `clear()` on every sequence — no per-sequence allocation.
    payload: Vec<u8>,
    /// The payload after `8133;`. A separate buffer, a separate bound (above).
    dock: Vec<u8>,
    /// The payload after `7;`. A third buffer, a third bound — the same reason: one
    /// buffer cannot fit three bounds at once.
    cwd: Vec<u8>,
    /// The payload after `7501;`. A fourth buffer, a fourth bound (the protocol's
    /// 4096): one buffer cannot fit four bounds at once.
    status: Vec<u8>,
    /// The payload after `9;`: a fifth buffer, a fifth bound.
    progress: Vec<u8>,
    /// The payload after `777;`: a sixth buffer, the notification's bound.
    notify: Vec<u8>,
    /// The payload after `8134;`: a seventh buffer, [`COMPLETE_PAYLOAD_LIMIT`];
    /// empty but while a request is read.
    complete: Vec<u8>,
    /// The intermediate buffer base64 output lands in; reused for every field.
    decoded: Vec<u8>,
    /// The mirror's decoded state — the buffer [`DockEvent::Update`] lends.
    line: DockState,
    /// The decoded directory — the buffer [`ScanEvent::Cwd`] lends.
    path: String,
    /// The decoded branch — the buffer [`DockEvent::Branch`] lends.
    branch: String,
    /// The decoded environment report — the buffer [`DockEvent::Branch`] lends.
    environment: ShellEnvironment,
    /// The collected OSC number and whether any digit was seen.
    number: u32,
    has_digit: bool,
    /// The number of `CSI 2 J` seen since the last drain.
    ///
    /// **A counter, not an event**, and the distinction is deliberate: [`ScanEvent`]
    /// exists for "a single lock turn per event" (its own doc), while the CSI arm's
    /// consumer asks for no lock at all — what it will increment is an atomic.
    /// Adding an arm to the enum would open a free but meaningless branch on every
    /// event path.
    screen_clears: u32,
    /// This machine's name, if the application supplied it
    /// (`SessionOptions::hostname`): an OSC 7 authority equal to it counts as
    /// local ([`is_local_authority`]).
    hostname: Option<String>,
}

impl Scanner {
    pub(crate) fn new() -> Self {
        Self {
            state: ScanState::Ground,
            payload: Vec::with_capacity(PAYLOAD_LIMIT),
            // The mirror buffer is allocated **up front**, like 133's: in steady state there
            // should be no per-keystroke allocation and a buffer that arrives by growing would
            // do exactly that in the first lines. 64 KiB per session, too small to measure
            // next to the grid.
            dock: Vec::with_capacity(DOCK_PAYLOAD_LIMIT),
            // The directory arm runs **per prompt**, not per keystroke; the buffer is still
            // allocated up front, because its size is 4 KiB and a buffer that arrives by
            // growing would allocate in the first prompts.
            cwd: Vec::with_capacity(CWD_PAYLOAD_LIMIT),
            // Allocated on the **first** report instead: most sessions never see one.
            status: Vec::new(),
            progress: Vec::new(),
            notify: Vec::new(),
            complete: Vec::new(),
            decoded: Vec::new(),
            line: DockState::default(),
            path: String::new(),
            branch: String::new(),
            environment: ShellEnvironment::default(),
            number: 0,
            has_digit: false,
            screen_clears: 0,
            hostname: None,
        }
    }

    /// The scanner that counts an OSC 7 authority equal to this machine's name as
    /// local ([`is_local_authority`]); once at startup, from
    /// `SessionOptions::hostname`.
    pub(crate) fn hostname(mut self, name: Option<String>) -> Self {
        self.hostname = name;
        self
    }

    /// The scanner that reads the mirror by cluster ([`DockState::cluster`]); once at
    /// startup, from `SessionOptions::cluster`.
    pub(crate) fn cluster(mut self, on: bool) -> Self {
        self.line.cluster = on;
        self
    }

    /// The number of `CSI 2 J` seen since the last call; **drains** the counter.
    ///
    /// A number, because its consumer adds it to a **generation counter**
    /// (`Session::screen_clears`): the question the frame path asks is not "was the
    /// screen cleared" but "have I accounted for this clear". If it were a flag, a
    /// frame falling between two clears would mistake the second for the first.
    pub(crate) fn take_screen_clears(&mut self) -> u32 {
        std::mem::take(&mut self.screen_clears)
    }

    /// Scans the slice and hands every event it finds to `on_event`.
    ///
    /// It **does not touch** the bytes: the slice is `&[u8]` and on return the caller
    /// passes it to the parser as it is.
    #[cfg(test)]
    pub(crate) fn feed(&mut self, bytes: &[u8], on_event: impl FnMut(ScanEvent<'_>)) {
        self.feed_with(bytes, &skim::Escapes::of(bytes), on_event);
    }

    /// [`Scanner::feed`] given the `ESC`s of `bytes`, found once for every walker of
    /// the read ([`skim::Escapes`]).
    pub(crate) fn feed_with(
        &mut self,
        bytes: &[u8],
        escapes: &skim::Escapes,
        mut on_event: impl FnMut(ScanEvent<'_>),
    ) {
        let (mut at, mut cursor) = (0, 0);
        while at < bytes.len() {
            // The idle fast path: while outside a sequence we do not walk the buffer byte by
            // byte, we jump to the next `ESC`. Almost all of the ordinary stream is this
            // branch.
            if self.state == ScanState::Ground {
                let Some(esc) = escapes.next(&mut cursor, at) else {
                    return;
                };
                if esc.csi == 0 {
                    self.state = ScanState::Escape;
                    at = esc.at + 1;
                } else {
                    // A CSI that is all in the read is taken whole: the sequences the
                    // scanner reads are three, ending in `J`, `t` or `h`, and only those
                    // have their parameters collected; any other final byte ends the
                    // sequence with nothing to say, whatever came before it.
                    let end = esc.at + esc.csi;
                    let body = bytes.get(esc.at + 2..end - 1).unwrap_or_default();
                    if let Some(&final_byte @ (b'J' | b't' | b'h')) = bytes.get(end - 1) {
                        let mut csi = CsiScan::new();
                        for &byte in body {
                            csi.take(byte);
                        }
                        self.csi_final(csi, final_byte, &mut on_event);
                    }
                    at = end;
                    cursor += 1;
                }
                continue;
            }
            // An OSC that is not ours is skipped the same way, to the byte
            // that ends it: an OSC 52's copy, a long title.
            if self.state == ScanState::Skip {
                at += skim::until(bytes.get(at..).unwrap_or_default(), is_terminator);
            }
            let Some(&byte) = bytes.get(at) else {
                return;
            };
            at += 1;
            self.step(byte, &mut on_event);
        }
    }

    fn step(&mut self, byte: u8, on_event: &mut impl FnMut(ScanEvent<'_>)) {
        match self.state {
            // Same as `advance_ground`: only if the fast path falls through does it get here.
            ScanState::Ground => {
                if byte == 0x1b {
                    self.state = ScanState::Escape;
                }
            }
            // `vte::advance_esc`: `]` opens an OSC sequence, `[` a CSI; everything else
            // (DCS, single-letter escapes) does not concern us.
            ScanState::Escape => match byte {
                b']' => {
                    self.state = ScanState::Number;
                    self.number = 0;
                    self.has_digit = false;
                }
                // **The fourth arm.** Until now it fell to `Ground` through the `_ =>` below; it
                // is now tracked, because `CSI 2 J` is being looked for and a `]` inside an
                // unframed CSI could open a false OSC for us.
                b'[' => self.state = ScanState::Csi(CsiScan::new()),
                // The bytes that `advance_esc` **leaves** in `Escape`: `ESC` itself, C0s other
                // than 0x18/0x1A (they are `execute`d, the state does not change) and everything
                // above 0x7F (the last `_ => ()` arm). If we fell to Ground, a `]` arriving after
                // these would not open a new sequence for us and the `ESC \r ] 133;A BEL` mark
                // the grid counts as valid would be lost on our side.
                0x00..=0x17 | 0x19 | 0x1b | 0x1c..=0x1f | 0x7f.. => {}
                _ => self.state = ScanState::Ground,
            },
            ScanState::Number => match byte {
                b'0'..=b'9' => {
                    self.number = self
                        .number
                        .saturating_mul(10)
                        .saturating_add(u32::from(byte - b'0'));
                    self.has_digit = true;
                    if self.number > MAX_OSC_NUMBER {
                        self.state = ScanState::Skip;
                    }
                }
                b';' => {
                    self.state = match (self.has_digit, self.number) {
                        (true, MARK_OSC) => {
                            self.payload.clear();
                            ScanState::Payload(Arm::Mark)
                        }
                        (true, DOCK_OSC) => {
                            self.dock.clear();
                            ScanState::Payload(Arm::Dock)
                        }
                        (true, CWD_OSC) => {
                            self.cwd.clear();
                            ScanState::Payload(Arm::Cwd)
                        }
                        (true, STATUS_OSC) => {
                            self.status.clear();
                            ScanState::Payload(Arm::Status)
                        }
                        (true, PROGRESS_OSC) => {
                            self.progress.clear();
                            ScanState::Payload(Arm::Progress)
                        }
                        (true, NOTIFY_OSC) => {
                            self.notify.clear();
                            ScanState::Payload(Arm::Notify)
                        }
                        (true, COMPLETE_OSC) => {
                            self.complete.clear();
                            ScanState::Payload(Arm::Complete)
                        }
                        _ => ScanState::Skip,
                    };
                }
                _ if is_terminator(byte) => self.close(byte),
                // `vte` drops these bytes without taking them into the payload; so do we, for parity.
                _ if is_ignored(byte) => {}
                _ => self.state = ScanState::Skip,
            },
            ScanState::Payload(Arm::Mark) => {
                if is_terminator(byte) {
                    let mark = parse_mark(&self.payload);
                    self.close(byte);
                    if let Some(event) = mark {
                        on_event(event);
                    }
                } else if is_ignored(byte) {
                } else if self.payload.len() == PAYLOAD_LIMIT {
                    // A sequence exceeding the bound is dropped; it is skipped up to the terminator so
                    // that a sound sequence following it is still seen.
                    self.state = ScanState::Skip;
                } else {
                    self.payload.push(byte);
                }
            }
            ScanState::Payload(Arm::Dock) => {
                if is_terminator(byte) {
                    // Decoding happens **before** `close`: `close` empties the buffer.
                    let (remote, body) = split_remote(&self.dock);
                    let outcome = parse_dock(
                        body,
                        &mut self.decoded,
                        &mut self.line,
                        &mut self.branch,
                        &mut self.environment,
                    );
                    self.close(byte);
                    let event = match outcome {
                        DockOutcome::Update => dock_event(remote, DockEvent::Update(&self.line)),
                        DockOutcome::End => dock_event(remote, DockEvent::End),
                        DockOutcome::Unavailable(fault) => {
                            dock_event(remote, DockEvent::Unavailable(fault))
                        }
                        DockOutcome::Branch => dock_event(
                            remote,
                            DockEvent::Branch {
                                branch: &self.branch,
                                environment: &self.environment,
                            },
                        ),
                        DockOutcome::Editable => dock_event(remote, DockEvent::Editable),
                        DockOutcome::Grid => dock_event(remote, DockEvent::Grid),
                        DockOutcome::Setup(Some(fault)) => ScanEvent::RemoteSetup(fault),
                        DockOutcome::Info(Some(nonce)) => ScanEvent::RemoteUp(nonce),
                        // An unknown code is a newer bootstrap's: nothing to say.
                        DockOutcome::Setup(None) | DockOutcome::Info(None) => return,
                    };
                    on_event(event);
                } else if is_ignored(byte) {
                } else if self.dock.len() >= DOCK_PAYLOAD_LIMIT
                    && self.dock.len() == dock_limit(&self.dock)
                {
                    // Unlike 133's silent drop, the overflow is reported **immediately**: so that the
                    // consumer can say "I cannot show it". The rest of the sequence is still
                    // skipped so that we see what follows it. The identity comes first in a
                    // remote payload for this: the overflow knows whose it is.
                    self.state = ScanState::Skip;
                    let (remote, _) = split_remote(&self.dock);
                    on_event(dock_event(
                        remote,
                        DockEvent::Unavailable(DockFault::Overflow),
                    ));
                } else {
                    self.dock.push(byte);
                }
            }
            ScanState::Payload(Arm::Cwd) => {
                if is_terminator(byte) {
                    // Decoding happens **before** `close`: `close` empties the buffer.
                    let read = parse_cwd(
                        &self.cwd,
                        self.hostname.as_deref(),
                        &mut self.decoded,
                        &mut self.path,
                    );
                    self.close(byte);
                    if let Some(local) = read {
                        on_event(ScanEvent::Cwd {
                            path: &self.path,
                            local,
                        });
                    }
                } else if is_ignored(byte) {
                } else if self.cwd.len() == CWD_PAYLOAD_LIMIT {
                    // The overflow is **silent**, unlike the mirror's: a directory we cannot show
                    // leaves the old value on screen and the next prompt refreshes it
                    // (`CWD_PAYLOAD_LIMIT`'s doc).
                    self.state = ScanState::Skip;
                } else {
                    self.cwd.push(byte);
                }
            }
            ScanState::Payload(Arm::Status) => {
                if is_terminator(byte) {
                    // Parsing happens **before** `close`: `close` empties the buffer.
                    let report = program_status::parse(&self.status, &mut self.decoded);
                    self.close(byte);
                    match report {
                        Some(Report::Query) => on_event(ScanEvent::StatusQuery),
                        Some(report) => on_event(ScanEvent::Status(report)),
                        None => {}
                    }
                } else if is_ignored(byte) {
                } else if self.status.len() == STATUS_PAYLOAD_LIMIT {
                    // Dropped, silently, and skipped to the terminator so the
                    // sequence after it is still seen: the protocol discards a
                    // report that breaks a limit.
                    self.state = ScanState::Skip;
                } else {
                    self.status.push(byte);
                }
            }
            ScanState::Payload(Arm::Progress) => {
                if is_terminator(byte) {
                    let report = program_status::progress(&self.progress);
                    let note = match report {
                        Some(_) => None,
                        None => notify::osc9(&self.progress),
                    };
                    self.close(byte);
                    if let Some(report) = report {
                        on_event(ScanEvent::Progress(report));
                    } else if let Some(note) = note {
                        on_event(ScanEvent::Notify(note));
                    }
                } else if is_ignored(byte) {
                } else if self.progress.len() == PROGRESS_PAYLOAD_LIMIT {
                    // Past the bound it is neither a progress report nor a notification
                    // anyone reads: dropped, skipped to the terminator.
                    self.state = ScanState::Skip;
                } else {
                    self.progress.push(byte);
                }
            }
            ScanState::Payload(Arm::Notify) => {
                if is_terminator(byte) {
                    let note = notify::osc777(&self.notify);
                    self.close(byte);
                    if let Some(note) = note {
                        on_event(ScanEvent::Notify(note));
                    }
                } else if is_ignored(byte) {
                } else if self.notify.len() == NOTIFY_PAYLOAD_LIMIT {
                    self.state = ScanState::Skip;
                } else {
                    self.notify.push(byte);
                }
            }
            ScanState::Payload(Arm::Complete) => {
                if is_terminator(byte) {
                    let (shell, body) = split_remote(&self.complete);
                    let event = complete::parse(body);
                    // The buffer goes with the request: one Tab in a while fills it,
                    // and most sessions never do.
                    self.complete = Vec::new();
                    self.close(byte);
                    if let Some(event) = event {
                        on_event(ScanEvent::Complete { shell, event });
                    }
                } else if is_ignored(byte) {
                } else if self.complete.len() == COMPLETE_PAYLOAD_LIMIT {
                    self.complete = Vec::new();
                    self.state = ScanState::Skip;
                } else {
                    self.complete.push(byte);
                }
            }
            ScanState::Skip => {
                if is_terminator(byte) {
                    self.close(byte);
                }
            }
            // **OSC's framing rules do not apply here and this alone was a source of
            // defects:** `is_terminator` counts `BEL` (0x07) as the end of the sequence,
            // while `vte`'s CSI states `execute` it in place and **do not change** the state —
            // so `ESC [ 2 BEL J` is still an ED 2. Sharing the two sets would split the
            // sequence boundary the grid sees from ours; the two sides would read two
            // different stories from the same stream (module header).
            ScanState::Csi(mut csi) => match byte {
                // **The cancel rules are verbatim from `vte::anywhere`**. If they were not
                // carried over, a corrupt CSI would get us stuck and the `ESC ] 133;…` that
                // follows would be swallowed — blocks, suppression and the dock would die
                // **silently**.
                0x18 | 0x1a => self.state = ScanState::Ground,
                0x1b => self.state = ScanState::Escape,
                // C0s inside the sequence are `execute`d in place; the state stays, the
                // parameter is not affected.
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => {}
                0x20..=0x3f => {
                    csi.take(byte);
                    self.state = ScanState::Csi(csi);
                }
                0x40..=0x7e => {
                    self.csi_final(csi, byte, on_event);
                    self.state = ScanState::Ground;
                }
                // `0x7F` and everything above 0x7F is `anywhere`'s `_ => ()` arm: ignored, the
                // state stays.
                _ => {}
            },
        }
    }

    /// A CSI ends at `final_byte`: what it was, said.
    fn csi_final(
        &mut self,
        csi: CsiScan,
        final_byte: u8,
        on_event: &mut impl FnMut(ScanEvent<'_>),
    ) {
        if csi.is_paste_on(final_byte) {
            on_event(ScanEvent::PasteOn);
        }
        if csi.is_cell_size_query(final_byte) {
            on_event(ScanEvent::CellSizeQuery);
        }
        if csi.is_erase_all(final_byte) {
            // **Saturating collection, not wrapping.** The consumer drains the counter on
            // every read round, so the ceiling is reached only with four billion clears in a
            // single `read()`; if it wrapped that read would return `0` and say "no clear
            // happened" — the wrong direction of loss.
            self.screen_clears = self.screen_clears.saturating_add(1);
        }
    }

    /// Closes the sequence and moves to the next state according to the terminator
    /// itself: a bare `ESC` ends the sequence **and** opens a new escape
    /// (`vte::advance_osc_string`, the `0x1B` arm).
    fn close(&mut self, terminator: u8) {
        self.payload.clear();
        self.dock.clear();
        self.cwd.clear();
        self.status.clear();
        self.progress.clear();
        self.notify.clear();
        self.complete.clear();
        self.state = if terminator == 0x1b {
            ScanState::Escape
        } else {
            ScanState::Ground
        };
    }
}

/// Diziyi bitiren baytlar (`vte::advance_osc_string`).
fn is_terminator(byte: u8) -> bool {
    matches!(byte, 0x07 | 0x18 | 0x1a | 0x1b)
}

/// C0 bytes ignored inside the sequence (`vte::advance_osc_string`).
fn is_ignored(byte: u8) -> bool {
    matches!(byte, 0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1c..=0x1f)
}

/// Converts the payload after `133;` into a mark; **ignores** what it does not
/// recognize.
///
/// The first field is the mark itself and must match **exactly**: `A;aid=12` is a
/// `PromptStart`, `AB` is nothing. Shells can attach key-values next to the mark
/// and not knowing them must not mean losing the mark.
fn parse_mark(payload: &[u8]) -> Option<ScanEvent<'static>> {
    let mut fields = payload.split(|&b| b == b';');
    let letter = fields.next()?;
    if !matches!(letter, b"A" | b"B" | b"C" | b"D") {
        return None;
    }
    let mut exit = None;
    let mut id = None;
    let mut remote = None;
    let mut click_events = false;
    // The code depends on **position** (the first field), the identities on **name** —
    // `BLOCK_ID_FIELD` (`bt_block=`) and `REMOTE_ID_FIELD` (`bt_remote=`); **not** `aid=`
    // (the reason is below, in `block_id`'s doc: a foreign `aid` must not be confused with
    // our counter). The position question is therefore asked after the arms that look at
    // the name: `D;bt_block=7` is a valid payload with an identity but no code, and if we
    // blindly counted the first field as the code it would swallow the identity.
    for (index, field) in fields.enumerate() {
        if let Some(value) = block_id(field) {
            id = Some(value);
        } else if let Some(value) = remote_id(field) {
            remote = Some(value);
        } else if letter == b"A" && field == CLICK_EVENTS_FIELD {
            click_events = true;
        } else if index == 0 && letter == b"D" {
            exit = number(field);
        }
    }
    // **The remote field wins** over a `bt_block=` beside it: such a payload is not
    // our local shell's (it never prints `bt_remote=`), and the remote trail is the
    // side where a wrong mark touches nothing local.
    if remote.is_some() {
        id = None;
    }
    let mark = match letter {
        b"A" => Mark::PromptStart { id, click_events },
        b"B" => Mark::PromptEnd,
        b"C" => Mark::CommandStart,
        _ => Mark::CommandEnd { exit, id },
    };
    Some(match remote {
        Some((shell, id)) => ScanEvent::RemoteMark(RemoteMark { shell, id, mark }),
        None => ScanEvent::Mark(mark),
    })
}

/// The authority values that point to this machine — the answer to the "is it
/// local" question, **not an accept list**: an OSC 7 with a foreign
/// authority also produces an event and goes to the remote slot
/// ([`ShellLog::apply_scan_answering`]), it just does not write to the local
/// directory.
///
/// **Every named host is counted as foreign** and this was chosen deliberately
/// instead of "compare with our own name": comparison means `gethostname`, which
/// means a new dependency edge for `bt-core` (a new dependency is an
/// architectural decision). Our own script therefore prints with
/// an **empty authority** (`file:///…`), so the gate is never tied to a name
/// match — it does not silently close when the machine is renamed.
///
/// **The machine's name is the second arm**: `bt-shell` (which has `libc`)
/// reads the name and passes it via `SessionOptions::hostname` — the precedent is
/// `decide_locale` — so third-party hooks that print `file://$HOST$PWD` (like
/// oh-my-zsh's `termsupport.zsh`) and GNU `ls --hyperlink`'s `file://$HOSTNAME/…`
/// links count as local. Without a name (`None`) every named host is foreign as
/// before. The single answer is [`is_local_authority`]; OSC 7 and the link hit
/// test (`Session::link_at`) both ask it.
const LOCAL_AUTHORITIES: [&str; 2] = ["", "localhost"];

/// Whether a `file://` authority points to this machine: empty, `localhost`
/// ([`LOCAL_AUTHORITIES`]) or — if the application supplied it — the machine's
/// name, case-insensitively. An empty name counts as no name.
pub(crate) fn is_local_authority(authority: &str, hostname: Option<&str>) -> bool {
    LOCAL_AUTHORITIES
        .iter()
        .any(|local| authority.eq_ignore_ascii_case(local))
        || hostname.is_some_and(|name| !name.is_empty() && authority.eq_ignore_ascii_case(name))
}

/// Converts the URI after `7;` into a drawable path and returns whether the
/// authority is local; **ignores** what it does not recognize (`None`).
///
/// **The payload is not split into fields** (unlike [`parse_mark`] and
/// [`parse_dock`]): `;` is a valid character in a file name and if we split the
/// payload we would read the path `/tmp/a;b` as `/tmp/a`.
///
/// The result of every rejected state is the same and **ignoring, not panicking**
/// (no panics on the PTY path): the scheme is not `file:`, the authority
/// is not UTF-8, the path does not start with `/`, a percent escape is corrupt or
/// the result is not UTF-8. A foreign authority is not a rejection: the
/// answer is `Some(false)`.
fn parse_cwd(
    payload: &[u8],
    hostname: Option<&str>,
    decoded: &mut Vec<u8>,
    into: &mut String,
) -> Option<bool> {
    // The scheme is case-insensitive (RFC 3986 §3.1); `file:` is five bytes.
    let rest = payload
        .get(..5)
        .filter(|head| head.eq_ignore_ascii_case(b"file:"))?;
    let rest = &payload[rest.len()..];
    // The authority section is **mandatory**: the `file:/tmp` form is a valid URI but
    // accepting it would collapse "no authority" and "empty authority" into one arm,
    // and in practice no shell prints it.
    let rest = rest.strip_prefix(b"//".as_slice())?;
    let at = rest.iter().position(|&b| b == b'/')?;
    let (authority, path) = rest.split_at(at);
    let authority = std::str::from_utf8(authority).ok()?;
    let local = is_local_authority(authority, hostname);

    decoded.clear();
    decode_percent(path, decoded)?;
    let text = std::str::from_utf8(decoded).ok()?;
    into.clear();
    into.push_str(text);
    Some(local)
}

/// Decodes percent escapes; `%` **must come with two hex digits**.
///
/// Passing a corrupt escape through as it is was an option too and was rejected: a
/// path carrying `%zz` says either the encoder is broken or the payload is not
/// ours; in both the right answer is not to show the path at all. Its second
/// reader is `bt-shell`'s database clients' URIs (a guide bar's server).
pub fn decode_percent(input: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut rest = input;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte != b'%' {
            out.push(byte);
            rest = tail;
            continue;
        }
        let digits = tail.get(..2)?;
        let high = char::from(digits[0]).to_digit(16)?;
        let low = char::from(digits[1]).to_digit(16)?;
        // audit: two hex digits are at most 0xff; fits in `u8`.
        out.push((high * 16 + low) as u8);
        rest = &tail[2..];
    }
    Some(())
}

/// The field name that carries the block identity, **ours alone**.
///
/// **NOT `aid`** and this distinction is critical: `aid` is defined in the
/// semantic-prompts specification, means "application id" and generally carries a
/// **pid** — that is, *constant* for the whole session, not a counter that
/// increases per prompt like ours. If we read it as an identity, any
/// specification-compliant integration (the user's own rc, a nested REPL, the far
/// side of SSH) would print the same value at every prompt, the ledger would see it
/// as non-contiguous and **delete itself**; and a `D;code;aid=pid` falling into the
/// range would overwrite our block's color with someone else's code — exactly the
/// "wrong color" that was the reason A′ was rejected. A foreign `aid` is therefore
/// **ignored** as before.
const BLOCK_ID_FIELD: &[u8] = b"bt_block=";

/// The value of the `bt_block={number}` field; any other field is `None`.
fn block_id(field: &[u8]) -> Option<u32> {
    number(field.strip_prefix(BLOCK_ID_FIELD)?)
}

/// The block a pane's **first program** stands in as. A pane whose first program
/// is not the shell but a pipe to a terminal a server keeps (`bateri ssh-hold
/// --first`) has no shell to print the marks of the `ssh` the user would have
/// typed, and everything about a remote session hangs on that command: the probe
/// that names the server is armed by its `C`, the remote shell's blocks are
/// named by its block (`bt_remote=<P>.<S>.<n>`, `P` here), the dock and the
/// title read the session from it, and its `D` is what ends the session. The
/// program prints those marks itself ([`first_command_begun`],
/// [`first_command_ended`]) as the shell's wrapper would, so the stream is the
/// one a typed `ssh` makes and the ledger needs to know nothing of it.
///
/// `0`, the one number the shell's own counter never prints first: it counts
/// from 1 (its first prompt is block 1), so the shell that takes the pane over
/// when the program ends opens block 1 right after this one and the ledger stays
/// contiguous ([`BlockLog::start`]).
pub const FIRST_BLOCK: u32 = 0;

/// What a command leaves on that its shell turns off once it is over (the
/// wrapper scripts print the same after `D`): mouse reports, focus reports, size
/// reports and the kitty keyboard forms.
const LEFT_ON_MODES: &str = "1000;1002;1003;1004;1005;1006;1016;2048";

/// The bytes that turn [`LEFT_ON_MODES`] off and empty the kitty keyboard stack
/// (the depth is the one `reset` pops by).
fn left_on_by_a_command() -> Vec<u8> {
    format!(
        "\x1b[?{LEFT_ON_MODES}l\x1b[<{}u",
        crate::reset::KEYBOARD_STACK_DEPTH
    )
    .into_bytes()
}

/// The bytes that give back the screen a program that is over left on (the
/// wrapper scripts print the same before `D`, unless the program is only
/// stopped): its kitty keyboard stack emptied first, because each screen has
/// its own and the program's is the one showing, then the alternate screen left
/// (`?1049l` does nothing on the main one). Without them a program that died on
/// the alternate screen — killed, or its connection gone — leaves the prompt
/// drawn there, with the dock hidden.
fn screen_left_by_a_command() -> Vec<u8> {
    format!("\x1b[<{}u\x1b[?1049l", crate::reset::KEYBOARD_STACK_DEPTH).into_bytes()
}

/// The marks of a first program that begins: the prompt of [`FIRST_BLOCK`], the
/// command running (`C`) and the title pushed as a shell pushes it as a command
/// starts (`CSI 22 t`; [`first_command_ended`] pops it).
pub fn first_command_begun() -> Vec<u8> {
    let mut bytes = format!("\x1b]133;A;bt_block={FIRST_BLOCK}\x07").into_bytes();
    bytes.extend_from_slice(b"\x1b]133;C\x07\x1b[22t");
    bytes
}

/// The marks of a first program that is over with `code`: the title popped, the
/// screen it left on given back, the block closed (`D`) and the modes the
/// program may have left on turned off. What follows is the shell's own: its
/// first prompt is block 1.
pub fn first_command_ended(code: u8) -> Vec<u8> {
    let mut bytes = b"\x1b[23t".to_vec();
    bytes.extend_from_slice(&screen_left_by_a_command());
    bytes.extend_from_slice(format!("\x1b]133;D;{code};bt_block={FIRST_BLOCK}\x07").as_bytes());
    bytes.extend_from_slice(&left_on_by_a_command());
    bytes
}

/// fish's announcement on its own `A` that it reads a mouse click as an SGR
/// report and moves its caret to it (fish 4.1 and later).
const CLICK_EVENTS_FIELD: &[u8] = b"click_events=1";

/// Our remote shell's identity field: `bt_remote=<P>.<S>.<n>`
/// ([`RemoteShell`] and the remote counter). A separate name, not `bt_block=`:
/// the local gates read that one as the local shell's.
const REMOTE_ID_FIELD: &[u8] = b"bt_remote=";

/// The shell and block of a `bt_remote=<P>.<S>.<n>` field; any other field is
/// `None`. The same three numbers as the anchor's path ([`remote_key`]).
fn remote_id(field: &[u8]) -> Option<(RemoteShell, u32)> {
    let value = std::str::from_utf8(field.strip_prefix(REMOTE_ID_FIELD)?).ok()?;
    remote_key(value)
}

/// `<P>.<S>.<n>` → the remote shell and its block: the one reading of the mark's
/// field and of the anchor's path (`bateri://rblock/<P>.<S>.<n>`, the session's
/// `block_key`) — if the two diverged no anchor would find its mark.
pub(crate) fn remote_key(value: &str) -> Option<(RemoteShell, u32)> {
    let mut parts = value.split('.');
    let parent = parts.next()?.parse().ok()?;
    let pid = parts.next()?.parse().ok()?;
    let id = parts.next()?.parse().ok()?;
    parts
        .next()
        .is_none()
        .then_some((RemoteShell { parent, pid }, id))
}

/// A dock payload's leading identity: `bt_remote=<P>.<S>.<n>;{the payload}` is
/// our remote shell's dock event ([`ScanEvent::RemoteDock`]) and the rest is
/// the payload the local form carries, byte for byte ([`parse_dock`]). The
/// identity is **first** and by name, the marks' field: a payload that does
/// not start with it is the local form, and one that starts with it but does
/// not parse is nobody's (it falls through as the local form and reads as an
/// unknown operation). First, so that an overflow — which has seen only the
/// start of a payload — still knows whose it is. The numbers are the marks'
/// ([`remote_key`]); the dock event takes the shell from them, the block it
/// reads from the trail.
fn split_remote(payload: &[u8]) -> (Option<RemoteShell>, &[u8]) {
    if !payload.starts_with(REMOTE_ID_FIELD) {
        return (None, payload);
    }
    let (field, body) = match payload.iter().position(|&byte| byte == b';') {
        Some(at) => (&payload[..at], &payload[at + 1..]),
        None => (payload, &payload[payload.len()..]),
    };
    match remote_id(field) {
        Some((shell, _)) => (Some(shell), body),
        None => (None, payload),
    }
}

/// The scanner's event for a dock event of `remote`'s shell, or the local form
/// when it carried no identity.
fn dock_event(remote: Option<RemoteShell>, event: DockEvent<'_>) -> ScanEvent<'_> {
    match remote {
        Some(shell) => ScanEvent::RemoteDock { shell, event },
        None => ScanEvent::Dock(event),
    }
}

/// [`DOCK_PAYLOAD_LIMIT`] for the payload read so far, **counted on the shell's
/// line**: the identity prefix is not the shell's, so a remote payload gets its
/// length on top and the same body overflows on both forms or on neither (the
/// two sides of the budget, [`parse_dock`]'s `o`, must give the same answer).
fn dock_limit(payload: &[u8]) -> usize {
    let (remote, body) = split_remote(payload);
    DOCK_PAYLOAD_LIMIT
        + if remote.is_some() {
            payload.len() - body.len()
        } else {
            0
        }
}

fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// [`parse_dock`]'s three results; [`Scanner::step`] converts them to an event.
///
/// A separate type, because `parse_dock` **cannot produce** a `DockEvent`: the
/// `Update` variant lends `line` and the function holds it `&mut`.
enum DockOutcome {
    Update,
    End,
    Unavailable(DockFault),
    Branch,
    Editable,
    Grid,
    /// `f`: the remote bootstrap's fault code; `None` for an unknown code.
    Setup(Option<RemoteSetupFault>),
    /// `i`: the remote bootstrap's information; `Some(nonce)` for a
    /// well-formed `up`, `None` for anything else (a newer bootstrap's word, a
    /// malformed nonce) — nothing to say, and no fault of the mirror's.
    Info(Option<String>),
}

/// Decodes the mirror payload and writes into `line`.
///
/// **Wire format** (fields separated by `;`, bodies base64):
///
/// ```text
/// ESC ] 8133 ; u ; {CURSOR} ; {PREDISPLAY} ; {BUFFER} ; {POSTDISPLAY} ; {region_highlight} BEL
/// ESC ] 8133 ; e BEL
/// ESC ] 8133 ; o BEL
/// ESC ] 8133 ; b ; {branch} ; {VIRTUAL_ENV} ; {VIRTUAL_ENV_PROMPT} ; {CONDA_PREFIX} ; {CONDA_PROMPT_MODIFIER} ; {node} BEL
/// ESC ] 8133 ; w BEL
/// ESC ] 8133 ; f ; {code} BEL
/// ESC ] 8133 ; i ; up ; {nonce} BEL
/// ```
///
/// `u` refreshes the line, `e` (`line-finish`) closes it, `o` is the shell saying
/// "this display does not fit the mirror", and `b` carries the branch in the dock's
/// context line. `w` says "the editing widget is bound at this prompt": the
/// precondition of the only sequence the terminal sends to the shell
/// (`CSI 8133 ~`); it has no payload and does not touch the mirror's state, like
/// `b`. `f` is printed by the **remote** bootstrap, not the local wrapper:
/// the integration did not start on the server and `{code}` (plain ASCII, one of
/// [`RemoteSetupFault::from_code`]'s) says why. It touches neither the mirror nor
/// the dock — and an unknown code is no fault of the mirror's either. `i`
/// is the remote bootstrap too: `up` is its first output and `{nonce}`
/// the attempt's (lowercase hex, at most [`NONCE_LIMIT`] digits — the form is
/// checked, the content is the pane's to match); any other `i` is silent.
///
/// **`b` is on the mirror's channel but is not part of the mirror:** it arrives
/// **per prompt** (`precmd`), not per keystroke, and does not touch the line's
/// state. It does not deserve its own OSC number — unlike the directory
/// (`CWD_OSC`) there is no contract for the branch, so a new number would only be a
/// second channel printed by our script alone. **Extra fields are ignored** — the
/// same reason as [`parse_mark`] tolerating unknown key-values: a future special
/// mode signal should be addable without reopening this parser.
///
/// **The environment report rides on `b`** ([`ShellEnvironment`]): the five
/// fields after the branch, each base64, an empty one for an unset variable.
/// It arrives with the branch because it changes at the same edges (a
/// command finishing: `cd`, `activate`, `nvm use`), and on `b` because the
/// rule above makes it free both ways: a binary that predates it ignores the
/// fields, and a script that predates it sends none — the report is then
/// empty, which is "nothing active". A field that does not decode empties
/// that field alone, the branch's rule.
///
/// **Why base64:** the bodies are text the user typed, so they can contain `;`,
/// `ESC` and C0 bytes — all three break the sequence's framing. base64's alphabet
/// has none of the three, so the framing rules (the three points above) never
/// touch the body. The encoding side is pure zsh; no fork.
///
/// `region_highlight` records are separated by line breaks inside the body.
///
/// On a corrupt payload `line` is **emptied**: a half-written record is spread
/// nowhere (`Malformed` → [`ShellLog::apply_dock`] already resets), but leaving the
/// buffer dirty would turn the next read into reasoning debt.
fn parse_dock(
    payload: &[u8],
    decoded: &mut Vec<u8>,
    line: &mut DockState,
    branch: &mut String,
    environment: &mut ShellEnvironment,
) -> DockOutcome {
    let mut fields = payload.split(|&b| b == b';');
    let Some(op) = fields.next() else {
        return unavailable(line, DockFault::Malformed);
    };
    match op {
        b"e" => DockOutcome::End,
        // The branch's corruption does not drop the mirror: `Unavailable` means "I cannot
        // show the input line" and brings the grid into play, while an unreadable branch
        // is just half of the context line. A corrupt body **empties** the branch — a line
        // without a branch rather than showing a wrong branch.
        //
        // **The field's absence goes through the same gate** (the difference between `b`
        // and `b;` is an encoder detail and both mean "no branch"). This arm once returned
        // `Malformed` and that was exactly what the sentence above forbids: a truncated
        // `b` sequence dropped the input line from the dock and sent it back to the grid
        // (found in review).
        b"b" => {
            for slot in std::iter::once(branch).chain(environment.fields_mut()) {
                slot.clear();
                if let Some(field) = fields.next() {
                    decoded.clear();
                    if decode_base64(field, decoded).is_some()
                        && let Ok(text) = std::str::from_utf8(decoded)
                    {
                        slot.push_str(text);
                    }
                }
            }
            DockOutcome::Branch
        }
        // **The shell-side end of the overflow.** While [`DOCK_PAYLOAD_LIMIT`] cuts the
        // payload here, the shell has already **encoded** it; `o` says it measured before
        // encoding. The two are the two sides of the same budget and each is necessary
        // separately: this end protects the time the shell spends per keystroke, the other
        // end our memory. Their result **must** be the same, otherwise which side the
        // bound is held on would show up to the user as different behavior.
        b"o" => unavailable(line, DockFault::Overflow),
        b"w" => DockOutcome::Editable,
        // The grid source's word: no body, so there is nothing to corrupt and
        // nothing a newer script could add that an older reader must refuse.
        b"g" => DockOutcome::Grid,
        b"f" => DockOutcome::Setup(fields.next().and_then(RemoteSetupFault::from_code)),
        b"i" => DockOutcome::Info(match (fields.next(), fields.next(), fields.next()) {
            (Some(b"up"), Some(nonce), None) => remote_nonce(nonce),
            _ => None,
        }),
        b"u" => match decode_line(&mut fields, decoded, line) {
            Some(()) => DockOutcome::Update,
            // The state is written too: `decode_line` says `Live` on its very first line, and
            // if a half-finished decode leaves it as is, the scanner's buffer would carry
            // empty text under the name "live".
            None => unavailable(line, DockFault::Malformed),
        },
        _ => unavailable(line, DockFault::Malformed),
    }
}

/// The longest nonce `8133;i;up` carries: the bootstrap's is 16 hex
/// digits (`bt-shell-common::ssh_wrap::NONCE_LEN`); the bound only keeps a
/// foreign sequence from making a long string.
pub(crate) const NONCE_LIMIT: usize = 64;

/// `up`'s nonce field → the nonce: lowercase hex, `1..=`[`NONCE_LIMIT`]
/// digits; anything else is `None`.
fn remote_nonce(field: &[u8]) -> Option<String> {
    (!field.is_empty()
        && field.len() <= NONCE_LIMIT
        && field.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| String::from_utf8_lossy(field).into_owned())
}

/// Empties the buffer, writes the state and returns the result.
///
/// All three callers have to do the same thing: if the text of a line we cannot
/// show stays in the buffer, the next read has to answer the "is this text fresh"
/// question by reasoning.
fn unavailable(line: &mut DockState, fault: DockFault) -> DockOutcome {
    line.reset();
    line.status = DockStatus::Unavailable(fault);
    DockOutcome::Unavailable(fault)
}

/// The clustered form of [`DockState::last_ink`]: the first character of the last
/// inked **cluster** of the display's last line. Clusters can only be walked
/// forward ([`crate::cluster::Walk`]), so what comes after the last `\n` is
/// scanned from the start — the answer is reset at the line end.
fn last_cluster_ink(line: &DockState) -> Option<char> {
    let display = line
        .predisplay
        .chars()
        .chain(line.buffer.chars())
        .chain(line.postdisplay.chars());
    let mut ink = None;
    crate::cluster::Walk::new().run(display, |cluster| {
        if cluster.head == '\n' {
            ink = None;
        } else if cluster.head != ' ' && cluster.head != '\t' && cluster.width > 0 {
            ink = Some(cluster.head);
        }
    });
    ink
}

/// Decodes the fields of the `u` payload into `line`; `None` if one of the five
/// mandatory ones is missing or any text body is corrupt. The last two (`KEYMAP`,
/// `PREBUFFER`) are optional.
fn decode_line<'a>(
    fields: &mut impl Iterator<Item = &'a [u8]>,
    decoded: &mut Vec<u8>,
    line: &mut DockState,
) -> Option<()> {
    line.status = DockStatus::Live;
    // The cursor field comes first in wire order but its normalization waits until
    // `PREDISPLAY` is decoded.
    let cursor_in_buffer: usize = number(fields.next()?)?;
    decode_text(fields.next()?, decoded, &mut line.predisplay)?;
    decode_text(fields.next()?, decoded, &mut line.buffer)?;
    decode_text(fields.next()?, decoded, &mut line.postdisplay)?;

    // All three lengths are here: folding the offsets into a single space
    // ([`Highlight::start`]) and clamping an offset that overflows the display need
    // them.
    let predisplay_chars = line.predisplay.chars().count();
    let text_chars = predisplay_chars + line.buffer.chars().count();
    let display_chars = text_chars + line.postdisplay.chars().count();
    // `$CURSOR` is at most `$#BUFFER`; the clamp is so as not to trust the shell's word.
    line.cursor = predisplay_chars
        .checked_add(cursor_in_buffer)?
        .min(text_chars);
    line.display_chars = display_chars;
    // The last non-blank character of the display's **last line**, from the end; the
    // three bodies in display order.
    //
    // **The last line, not the last character**: the other half of the gate
    // scans **one** row of the grid — suppression's lower end, that is the display's
    // last line. In a paste of `echo a\necho b\n`, zsh keeps the final line break in
    // the buffer and that line is **empty**; if the mirror said `'b'` (or `'\n'` —
    // which used to pass the old filter because its width is `None`) it would never
    // match the grid's empty line and in every unanswered frame the line would be
    // counted stale. If what comes after the last `\n` is empty, `None`, the same
    // answer as the grid's empty line. Wrapping does not break this: the last
    // character of a wrapped line is on the last visual line.
    //
    // **Known limit, safe direction**: on a `PS2` line the grid carries
    // the user's `for> ` ink, the mirror does not (`PS2` is not touched and its width
    // is not in the mirror). When `BUFFER` is empty the two sides diverge and in an
    // unanswered frame the content gate says "stale"; the temporal gate (`line-init`'s
    // mirror is ⏎'s answer) rescues as it does today, and at the moment it cannot
    // rescue (a key without redisplay) the line is visible in two places.
    //
    // **With clustering on the criterion is the cluster's first character**:
    // the grid keeps `👍🏽` in a single cell and the cell's `c` is `👍`; if the mirror
    // said `🏽` the gate would bring back the zero-width symptom — the line leaps to the grid on
    // every keystroke. The three criteria below as they are: a combining mark joining
    // a cluster is already not counted separately, a headless combining mark (column
    // zero) is skipped.
    line.last_ink = if line.cluster {
        last_cluster_ink(line)
    } else {
        line.predisplay
            .chars()
            .chain(line.buffer.chars())
            .chain(line.postdisplay.chars())
            .rev()
            .take_while(|&ch| ch != '\n')
            // **The criterion is `' '` and `'\t'`; not `is_whitespace()`** and this is
            // deliberately narrow: the other half of the gate scans the grid
            // (`Session::last_ink_in_row`) and that is pinned to `frame()`'s skip gate —
            // there inklessness is only blank, spacer and hidden cell. If we said
            // `is_whitespace()`, in a buffer ending with NBSP (U+00A0, U+2007, U+3000) the
            // mirror would say the previous letter and the grid the NBSP, the two would never
            // match and the line would be counted permanently **stale**: drawn both on the
            // grid and in the dock.
            //
            // **Tab is the reverse and was measured** (user, 2026-09-18): the mirror carries
            // the **raw** buffer while the grid holds the **drawn** state. Since the terminal
            // expands the tab into blanks, that character never reaches the cell — in a real
            // zsh, Tab on an empty line makes `BUFFER='\t'`, so the mirror says `Some('\t')`,
            // the grid says `None` and the gate dropped. The symptom was visible: suppression
            // lifted and the caret leapt from the dock to the grid. Counting the tab as
            // inkless as well equalizes the two halves again — `"ls\t"` is `'s'` in both,
            // `"\t"` is `None` in both.
            //
            // **A raw control character never comes to this comparison**: ZLE draws
            // `\x01` as `^A` on the grid and the dock does not draw it at all, so that line
            // stays on the grid with [`DockStatus::Control`] and is not suppressed. It was once
            // written here as a "remaining limit" and was worse than written: only when `^A`
            // was the **last** character did the gate drop, when it was in the middle the line
            // went to the dock and vanished.
            //
            // **The third criterion is zero width** (the user reported it,
            // measured): combining code points (VS16, ZWJ, skin tone) **never enter** the grid
            // cell — alacritty keeps them in `CellExtra` and `cell.c` carries the base
            // character. So in a buffer with `❤️` (U+2764 + U+FE0F) the mirror says `U+FE0F`,
            // the grid `U+2764` and the two **never** match: the gate says "stale" permanently,
            // suppression lifts on every keystroke and the input line leaps from the dock to
            // the grid. The same sentence as the tab's reason above — the mirror carries the
            // **raw** buffer, the grid the **drawn** state — and the remedy is the same too:
            // the mirror does not count a character that does not reach the grid either.
            //
            // The criterion is `unicode-width`'s `Some(0)`, that is the very source
            // `dock::column_width` is fed from. Control characters return `None` and **do not
            // enter** this filter: the line carrying them is already `Control`.
            .find(|ch| *ch != ' ' && *ch != '\t' && UnicodeWidthChar::width(*ch) != Some(0))
    };

    decoded.clear();
    decode_base64(fields.next()?, decoded)?;
    let entries = std::str::from_utf8(decoded).ok()?;
    line.highlights.clear();
    line.highlights.extend(
        entries
            .lines()
            .filter_map(|entry| parse_highlight(entry, predisplay_chars, display_chars)),
    );

    // KEYMAP is an **optional field** and this is the reverse direction of the wire's
    // "extra fields are ignored" rule: the field was added later and an
    // open window may still be running with the old script. Its
    // absence does not corrupt the payload, it just leaves `false` — that is, the
    // paste returns to the wrapped path. The direction is safe: missing information
    // **closes** the exception, it does not open it.
    line.insert_keymap = fields.next().is_some_and(|field| {
        decoded.clear();
        decode_base64(field, decoded).is_some()
            && std::str::from_utf8(decoded).is_ok_and(|name| INSERT_KEYMAPS.contains(&name))
    });
    // PREBUFFER is the **seventh, optional body** and sits behind `KEYMAP`,
    // because the wire can only grow at the end: a window running with an old script
    // never sends it and its absence does not corrupt the payload, it leaves it empty.
    // A corrupt body is under the same rule as the other text bodies — the payload is
    // corrupt.
    //
    // It **does not enter** the display space: the three lengths above and the last
    // ink do not see it (zsh's `CURSOR` and `region_highlight` do not see it either).
    line.prebuffer.clear();
    if let Some(field) = fields.next() {
        decode_text(field, decoded, &mut line.prebuffer)?;
    }

    // **A control character the dock does not draw** ([`DockStatus::Control`]). Tab is
    // an exception and its reason is in the arm's doc: it carries no information. **A
    // line break is an exception too**: the dock breaks lines, so it can show it
    // — before multi-line input a display with line breaks stayed on the grid in its own arm
    // (`Multiline`). `PREBUFFER` is also asked, because the dock draws it too.
    if line
        .prebuffer
        .chars()
        .chain(line.predisplay.chars())
        .chain(line.buffer.chars())
        .chain(line.postdisplay.chars())
        .any(|ch| ch.is_control() && ch != '\t' && ch != '\n')
    {
        line.status = DockStatus::Control;
    }
    Some(())
}

/// The zsh keymaps in which a pressed key **turns into text**.
///
/// The list is an **allow list** and has to be: a keymap we do not recognize (one
/// the user created with `bindkey -N`, or one zsh adds in the future) is **not
/// counted** as an insert keymap and the paste goes the wrapped way. If it were a
/// deny list every new keymap name would silently enter the exception.
///
/// All three say the same thing but by three different routes: `main` is an alias
/// for zsh's active binding (the value reported both in emacs mode and in vi's
/// **insert** mode), `emacs` and `viins` are the directly named states. The ones
/// left out: `vicmd` (the keys are commands), `visual`, `viopp`, `isearch` and
/// `command` — in none of them does a pressed byte turn into text.
const INSERT_KEYMAPS: [&str; 3] = ["main", "emacs", "viins"];

/// Decodes a base64 field and writes into `into`, **keeping its capacity**.
fn decode_text(field: &[u8], decoded: &mut Vec<u8>, into: &mut String) -> Option<()> {
    decoded.clear();
    decode_base64(field, decoded)?;
    let text = std::str::from_utf8(decoded).ok()?;
    into.clear();
    into.push_str(text);
    Some(())
}

/// One record of `region_highlight`: `[P]{start} {end} {spec} [memo=…]`.
///
/// `memo=` and unrecognized tail fields are ignored (`zshzle(1)` leaves them free).
///
/// **The range is clamped to `display_chars` and what ends up empty is dropped.**
/// Carrying an offset that points outside the text to the drawing side would create
/// a `panic` (or silent clamping) debt there, and an overflowing offset is not
/// hypothetical: any plugin that builds `region_highlight` from a stale `BUFFER`
/// snapshot produces it. A reversed range drops through the same gate.
fn parse_highlight(
    entry: &str,
    predisplay_chars: usize,
    display_chars: usize,
) -> Option<Highlight> {
    let mut parts = entry.split_whitespace();
    let first = parts.next()?;
    // The `P` prefix ties the offset to the start of `PREDISPLAY`; the unprefixed one to `BUFFER`'s.
    let (start_text, shift) = match first.strip_prefix('P') {
        Some(rest) => (rest, 0),
        None => (first, predisplay_chars),
    };
    let start = start_text
        .parse::<usize>()
        .ok()?
        .checked_add(shift)?
        .min(display_chars);
    let end = parts
        .next()?
        .parse::<usize>()
        .ok()?
        .checked_add(shift)?
        .min(display_chars);
    let style = parse_style(parts.next()?);
    (start < end).then_some(Highlight { start, end, style })
}

/// zsh's named colors, in `HighlightColor::Indexed` order.
const HIGHLIGHT_COLOR_NAMES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

/// Converts a spec like `fg=red,bold` into a style; an unrecognized component drops.
fn parse_style(spec: &str) -> HighlightStyle {
    let mut style = HighlightStyle::default();
    for part in spec.split(',') {
        match part {
            "bold" => style.bold = true,
            "underline" => style.underline = true,
            "standout" => style.standout = true,
            _ => {
                if let Some(value) = part.strip_prefix("fg=") {
                    style.fg = parse_highlight_color(value);
                } else if let Some(value) = part.strip_prefix("bg=") {
                    style.bg = parse_highlight_color(value);
                }
            }
        }
    }
    style
}

/// `#rrggbb`, `0`–`255` or a named color; `default` and unrecognized → `None`.
fn parse_highlight_color(value: &str) -> Option<HighlightColor> {
    if let Some(hex) = value.strip_prefix('#') {
        return (hex.len() == 6)
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten()
            .map(HighlightColor::Rgb);
    }
    if let Ok(index) = value.parse::<u8>() {
        return Some(HighlightColor::Indexed(index));
    }
    let at = HIGHLIGHT_COLOR_NAMES
        .iter()
        .position(|&name| name == value)?;
    Some(HighlightColor::Indexed(at as u8))
}

/// The table's counterpart of a byte that is not in the base64 alphabet.
const B64_INVALID: u8 = 0xff;

/// The `byte → 6 bits` decode table; every byte outside the alphabet is [`B64_INVALID`].
const B64_DECODE: [u8; 256] = {
    let mut table = [B64_INVALID; 256];
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut at = 0;
    while at < alphabet.len() {
        table[alphabet[at] as usize] = at as u8;
        at += 1;
    }
    table
};

/// Decodes base64 into `out`; on corrupt input `None` and `out` may be left
/// half-written (the caller does not use it).
///
/// **Written by hand:** a base64 crate is an architectural decision and this
/// module does not open it; a table + `chunks_exact` is thirty
/// lines.
///
/// **Padding is optional.** The encoding side is pure zsh and an implementation that
/// prints no padding also produces valid base64; to require padding would tie the
/// channel to an implementation detail of the encoder. After padding the body
/// length must be divisible by 4 or leave a remainder of 2/3 — a remainder of 1 is
/// not base64.
pub(crate) fn decode_base64(input: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let body = match input {
        [rest @ .., b'=', b'='] => rest,
        [rest @ .., b'='] => rest,
        rest => rest,
    };
    out.reserve(body.len() / 4 * 3 + 2);
    let (chunks, remainder) = body.as_chunks::<4>();
    for chunk in chunks {
        // The four are looked up before any is judged and judged at once: a value of the
        // alphabet is under 64 and the table's invalid mark is not, so one test of the four
        // ORed together is the four tests — an image's megabytes of text come through here.
        let [a, b, c, d] = [chunk[0], chunk[1], chunk[2], chunk[3]]
            .map(|byte| u32::from(B64_DECODE[usize::from(byte)]));
        if (a | b | c | d) >= 64 {
            return None;
        }
        let [_, first, second, third] = ((a << 18) | (b << 12) | (c << 6) | d).to_be_bytes();
        out.extend_from_slice(&[first, second, third]);
    }
    match remainder {
        [] => Some(()),
        [a, b] => {
            let (a, b) = (b64_value(*a)?, b64_value(*b)?);
            out.push((a << 2) | (b >> 4));
            Some(())
        }
        [a, b, c] => {
            let (a, b, c) = (b64_value(*a)?, b64_value(*b)?, b64_value(*c)?);
            out.push((a << 2) | (b >> 4));
            out.push(((b & 0x0f) << 4) | (c >> 2));
            Some(())
        }
        // A single leftover is not base64: six bits do not make a byte.
        _ => None,
    }
}

fn b64_value(byte: u8) -> Option<u8> {
    match B64_DECODE[byte as usize] {
        B64_INVALID => None,
        value => Some(value),
    }
}

/// The wall clock now, in milliseconds since the Unix epoch (0 before it).
fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// [`wall_ms`] in whole seconds as a block's start keeps it
/// ([`Outcome::Finished`]'s `started`); `0` — unknown — past what a `u32`
/// holds, not a wrapped time.
fn wall_secs() -> u32 {
    u32::try_from(wall_ms() / 1000).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CellHalf;

    #[test]
    fn the_command_memorys_walk_takes_the_blocks_that_ran_and_leaves_the_prompt_being_typed_at() {
        let mut blocks = BlockLog::new(100);
        // 1 ran and ended, 2 is a prompt answered with nothing, 3 runs, 4 is the prompt typed at.
        blocks.start(1);
        blocks.stamp(1000);
        blocks.finish(1, Some(0), 20);
        blocks.start(2);
        blocks.finish(2, Some(0), 0);
        blocks.start(3);
        blocks.stamp(1001);
        blocks.start(4);
        let walk = blocks.ran_since(None);
        assert_eq!(walk.ids, [1, 3]);
        assert_eq!(
            (walk.end, walk.reset),
            (4, false),
            "the prompt may yet become a command"
        );
        // The next walk starts at the prompt: nothing new until it runs.
        assert!(blocks.ran_since(Some(walk.end)).ids.is_empty());
        blocks.stamp(1002);
        assert_eq!(blocks.ran_since(Some(walk.end)).ids, [4]);
        // Everything read: the walk ends past the last block.
        assert_eq!(blocks.ran_since(Some(5)).end, 5);
    }

    #[test]
    fn the_command_memorys_walk_notices_a_counter_that_started_over() {
        let mut blocks = BlockLog::new(100);
        for id in 1..=3 {
            blocks.start(id);
            blocks.stamp(1000);
            blocks.finish(id, Some(0), 5);
        }
        blocks.start(4);
        // A new shell numbers from one: the ledger restarts below where the walk had got to.
        let mut fresh = BlockLog::new(100);
        fresh.start(1);
        fresh.stamp(2000);
        let walk = fresh.ran_since(Some(5));
        assert!(walk.reset);
        assert_eq!(walk.ids, [1]);
    }

    /// Feeds the sequence in the given chunks; the scanner has to carry its state
    /// between chunks.
    fn marks_of_chunks(chunks: &[&[u8]]) -> Vec<Mark> {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        for chunk in chunks {
            scanner.feed(chunk, |event| {
                if let ScanEvent::Mark(mark) = event {
                    seen.push(mark);
                }
            });
        }
        seen
    }

    fn marks(bytes: &[u8]) -> Vec<Mark> {
        marks_of_chunks(&[bytes])
    }

    #[test]
    fn four_marks_are_recognised() {
        assert_eq!(
            marks(b"\x1b]133;A\x07"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
        assert_eq!(marks(b"\x1b]133;B\x07"), vec![Mark::PromptEnd]);
        assert_eq!(marks(b"\x1b]133;C\x07"), vec![Mark::CommandStart]);
        assert_eq!(
            marks(b"\x1b]133;D\x07"),
            vec![Mark::CommandEnd {
                exit: None,
                id: None
            }]
        );
    }

    #[test]
    fn command_end_carries_the_exit_code() {
        assert_eq!(
            marks(b"\x1b]133;D;0\x07"),
            vec![Mark::CommandEnd {
                exit: Some(0),
                id: None
            }]
        );
        assert_eq!(
            marks(b"\x1b]133;D;130\x07"),
            vec![Mark::CommandEnd {
                exit: Some(130),
                id: None
            }]
        );
    }

    #[test]
    fn unreadable_exit_code_still_ends_the_command() {
        // That the command ended is worth more than its code: even if the payload's
        // parameter is corrupt the mark is not dropped, only the code is unknown.
        assert_eq!(
            marks(b"\x1b]133;D;abc\x07"),
            vec![Mark::CommandEnd {
                exit: None,
                id: None
            }]
        );
    }

    #[test]
    fn the_block_id_is_read_from_the_payload() {
        assert_eq!(
            marks(b"\x1b]133;A;bt_block=42\x07"),
            vec![Mark::PromptStart {
                id: Some(42),
                click_events: false
            }]
        );
        assert_eq!(
            marks(b"\x1b]133;D;0;bt_block=42\x07"),
            vec![Mark::CommandEnd {
                exit: Some(0),
                id: Some(42)
            }]
        );
    }

    #[test]
    fn unknown_attributes_beside_the_mark_are_still_tolerated() {
        // Shells can attach key-values we do not recognize next to the mark; not knowing
        // them must lose neither the mark nor the identity.
        assert_eq!(
            marks(b"\x1b]133;A;cl=m;bt_block=9\x07"),
            vec![Mark::PromptStart {
                id: Some(9),
                click_events: false
            }]
        );
        assert_eq!(
            marks(b"\x1b]133;A;bt_block=\x07"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
    }

    #[test]
    fn a_code_less_command_end_keeps_its_id() {
        // If the first field were blindly counted as the code it would swallow
        // `bt_block=7` and the block would never close in the ledger.
        assert_eq!(
            marks(b"\x1b]133;D;bt_block=7\x07"),
            vec![Mark::CommandEnd {
                exit: None,
                id: Some(7)
            }]
        );
    }

    #[test]
    fn both_terminators_end_the_sequence() {
        assert_eq!(
            marks(b"\x1b]133;A\x07"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
        assert_eq!(
            marks(b"\x1b]133;A\x1b\\"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
    }

    #[test]
    fn bare_escape_dispatches_like_vte() {
        // `vte` dispatches the sequence on seeing ESC, without waiting for `\`: two
        // back-to-back sequences are read without a terminator between them.
        assert_eq!(
            marks(b"\x1b]133;A\x1b]133;B\x07"),
            vec![
                Mark::PromptStart {
                    id: None,
                    click_events: false
                },
                Mark::PromptEnd
            ]
        );
        // And a CSI following the ESC does not corrupt the sequence.
        assert_eq!(marks(b"\x1b]133;C\x1b[0m"), vec![Mark::CommandStart]);
    }

    #[test]
    fn sequence_split_at_every_byte_survives() {
        let seq: &[u8] = b"\x1b]133;D;7\x07";
        for at in 0..=seq.len() {
            let (head, tail) = seq.split_at(at);
            assert_eq!(
                marks_of_chunks(&[head, tail]),
                vec![Mark::CommandEnd {
                    exit: Some(7),
                    id: None
                }],
                "split point {at}"
            );
        }
    }

    #[test]
    fn escape_survives_the_bytes_vte_executes_in_place() {
        // On these bytes `advance_esc` stays in `Escape`, so the `]` that follows really
        // does open a sequence. A scanner that fell to Ground would silently lose the mark
        // and the state would split from the grid.
        assert_eq!(
            marks(b"\x1b\r]133;A\x07"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
        assert_eq!(marks(b"\x1b\x07]133;B\x07"), vec![Mark::PromptEnd]);
        assert_eq!(marks(b"\x1b\x80]133;C\x07"), vec![Mark::CommandStart]);

        // And on the two C0s that really **end** `Escape` (0x18, 0x1A) a sequence is not
        // opened — `advance_esc` takes them to Ground.
        assert_eq!(marks(b"\x1b\x18]133;A\x07"), vec![]);
        assert_eq!(marks(b"\x1b\x1a]133;A\x07"), vec![]);
    }

    /// Feeds the sequence in chunks; returns the counter and the marks seen after it
    /// together — so that both claims of the CSI arm ("did it set the flag", "did it
    /// swallow what comes after") can be asked in a single call.
    fn clears_and_marks_of_chunks(chunks: &[&[u8]]) -> (u32, Vec<Mark>) {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        let mut clears = 0;
        for chunk in chunks {
            scanner.feed(chunk, |event| {
                if let ScanEvent::Mark(mark) = event {
                    seen.push(mark);
                }
            });
            clears += scanner.take_screen_clears();
        }
        (clears, seen)
    }

    fn clears(bytes: &[u8]) -> u32 {
        clears_and_marks_of_chunks(&[bytes]).0
    }

    fn paste_ons_of_chunks(chunks: &[&[u8]]) -> u32 {
        let mut scanner = Scanner::new();
        let mut seen = 0;
        for chunk in chunks {
            scanner.feed(chunk, |event| {
                seen += u32::from(matches!(event, ScanEvent::PasteOn))
            });
            assert_eq!(scanner.take_screen_clears(), 0, "{chunk:?} is not a clear");
        }
        seen
    }

    fn paste_ons(bytes: &[u8]) -> u32 {
        paste_ons_of_chunks(&[bytes])
    }

    #[test]
    fn only_bracketed_paste_on_is_the_login_signal() {
        // `CSI ? 2004 h` — the leading `?` only, the one parameter,
        // the `h`.
        assert_eq!(paste_ons(b"\x1b[?2004h"), 1);
        assert_eq!(paste_ons(b"a\x1b[?2004hb\x1b[?2004h"), 2);
        for other in [
            &b"\x1b[?2004l"[..],
            b"\x1b[2004h",
            b"\x1b[?2004;1h",
            b"\x1b[?1049h",
            b"\x1b[??2004h",
            b"\x1b[2?004h",
            b"\x1b[>2004h",
        ] {
            assert_eq!(paste_ons(other), 0, "{other:?}");
        }
        // Split across two reads, like any CSI.
        assert_eq!(paste_ons_of_chunks(&[b"\x1b[?20", b"04h"]), 1);
        // A private marker does not make an erase: `CSI ? 2 J` is DECSED.
        assert_eq!(clears(b"\x1b[?2J"), 0);
        assert_eq!(clears(b"\x1b[2J"), 1);
    }

    #[test]
    fn only_erase_all_sets_the_screen_clear() {
        // The **only** recognized sequence is `CSI 2 J`. `CSI J` is a parameterless ED,
        // that is ED 0 (from the cursor down) and `CSI 3 J` deletes the history — neither
        // is deliberately clearing the screen.
        assert_eq!(clears(b"\x1b[2J"), 1);
        assert_eq!(
            clears(b"\x1b[02J"),
            1,
            "a leading zero must not break the sequence"
        );
        assert_eq!(clears(b"\x1b[J"), 0);
        assert_eq!(clears(b"\x1b[0J"), 0);
        assert_eq!(clears(b"\x1b[1J"), 0);
        assert_eq!(clears(b"\x1b[3J"), 0);
        assert_eq!(clears(b"\x1b[22J"), 0);
        assert_eq!(clears(b"\x1b[2K"), 0, "the terminator must match too");
        // A private marker (`?`, DECSED), a second parameter and an intermediate byte:
        // all three make the sequence unrecognized.
        assert_eq!(clears(b"\x1b[?2J"), 0);
        assert_eq!(clears(b"\x1b[2;2J"), 0);
        // The erase of the reset before a picture is written this way, to be the terminal's
        // own and nobody's clear.
        assert_eq!(clears(crate::reset::ERASE_OF_OUR_OWN.as_bytes()), 0);
        assert_eq!(clears(b"\x1b[2 J"), 0);
        // The parameter ceiling: the sequence becomes unrecognized before the counter overflows.
        assert_eq!(clears(b"\x1b[99999999999999999999J"), 0);
        // Two clears are counted twice: the consumer is a generation counter, not a flag.
        assert_eq!(clears(b"\x1b[2J\x1b[2J"), 2);
    }

    /// What the scanner makes of `chunks` read in turn: every event it gives, as text, the
    /// clears it counted, and the state it stands in after each read.
    fn scanned(chunks: &[&[u8]]) -> (Vec<String>, u32, Vec<ScanState>) {
        let mut scanner = Scanner::new();
        let (mut events, mut clears, mut states) = (Vec::new(), 0, Vec::new());
        for chunk in chunks {
            scanner.feed(chunk, |event| {
                events.push(match event {
                    ScanEvent::Mark(mark) => format!("{mark:?}"),
                    ScanEvent::PasteOn => "paste".to_owned(),
                    ScanEvent::CellSizeQuery => "cell".to_owned(),
                    _ => "other".to_owned(),
                });
            });
            clears += scanner.take_screen_clears();
            states.push(scanner.state);
        }
        (events, clears, states)
    }

    /// A CSI the scanner takes in one go when it is all in the read is the CSI stepped
    /// through: the same events, the same clears and, wherever the reads cut it, the same
    /// state at the end of each. Bytes one at a time never meet the whole-sequence path, so
    /// they are the stepping the rest is held to; a stream cut in one place and in two
    /// meets it with the sequence whole, cut at its start, in its parameters and before its
    /// final byte.
    #[test]
    fn a_csi_taken_whole_is_the_csi_stepped_through() {
        let mut streams: Vec<Vec<u8>> = [
            "\x1b[m\x1b[?1h\x1b[H\x1b[1;2;3;4:3;31m\x1b[38:5:24;48:2:125:136:147m",
            "\x1b[2J\x1b[02J\x1b[?2J\x1b[2;2J\x1b[2 J\x1b[16t\x1b[016t\x1b[?16t\x1b[?2004h",
            "\x1b[?2004l\x1b[2004h\x1b[?2004;1h\x1b[99999999999999999999J\x1b[22J\x1b[2K",
            "\x1b[2\x07J\x1b[2\x18J\x1b[2\x1b]133;A\x07\x1b[\x7fm\x1b[\u{e9}m\x1b[3\x00J\x1b[",
            "\x1b[2J\x1b]133;A\x07\x1b[16t\x1b]133;B\x07text\x1b[m\x1b[?2004h\x1b]133;C\x07",
        ]
        .iter()
        .map(|stream| stream.as_bytes().to_vec())
        .collect();
        let alphabet: &[u8] = b"\x1b\x1b\x1b[[[]\x07\x18\x1a\x00\x7f\x80\xe9;:?0126 JthmA3 a#";
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..96 {
            let stream = (0..40)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let pick = usize::try_from(seed % alphabet.len() as u64).unwrap_or(0);
                    alphabet.get(pick).copied().unwrap_or(b'x')
                })
                .collect();
            streams.push(stream);
        }
        for stream in &streams {
            let ends = |chunks: &[&[u8]]| {
                let (found, counted, states) = scanned(chunks);
                (found, counted, states.last().copied())
            };
            let one_by_one: Vec<&[u8]> = stream.chunks(1).collect();
            let stepped = ends(&one_by_one);
            assert_eq!(ends(&[stream]), stepped, "{stream:?} whole");
            for first in 0..=stream.len() {
                let (head, rest) = stream.split_at(first);
                assert_eq!(ends(&[head, rest]), stepped, "{stream:?} cut at {first}");
                for second in 0..=rest.len() {
                    let (middle, tail) = rest.split_at(second);
                    assert_eq!(
                        ends(&[head, middle, tail]),
                        stepped,
                        "{stream:?} cut at {first} and {}",
                        first + second
                    );
                }
            }
        }
    }

    #[test]
    fn a_csi_never_swallows_the_mark_behind_it() {
        // **The defect this test closes is silent:** a scanner stuck in a corrupt CSI
        // swallows the `ESC ] 133;…` that follows, and blocks, suppression of the input
        // line and the dock die together.
        let mark = vec![Mark::PromptStart {
            id: None,
            click_events: false,
        }];

        // (1) After completed CSIs: both recognized and unrecognized.
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[2J\x1b]133;A\x07"]),
            (1, mark.clone())
        );
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[?1049h\x1b]133;A\x07"]),
            (0, mark.clone())
        );
        // (2) `ESC` cancels a half-finished CSI (`vte::anywhere`), so our sequence opens
        // again.
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[2;3\x1b]133;A\x07"]),
            (0, mark.clone())
        );
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[\x1b]133;A\x07"]),
            (0, mark.clone())
        );
        // (3) `CAN`/`SUB` take the sequence to `Ground`; from there a new sequence can
        // open only with `ESC`.
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[2\x18", b"\x1b]133;A\x07"]),
            (0, mark.clone())
        );
        assert_eq!(
            clears_and_marks_of_chunks(&[b"\x1b[2\x18]133;A\x07"]),
            (0, vec![])
        );
        // (4) `ESC` also rescues a CSI whose terminator never arrives: the ceiling only
        // makes the parameter unrecognized, it does not leave the state.
        let long = b"\x1b["
            .iter()
            .copied()
            .chain(std::iter::repeat_n(b'9', 10_000));
        let stream: Vec<u8> = long.chain(b"\x1b]133;A\x07".iter().copied()).collect();
        assert_eq!(clears_and_marks_of_chunks(&[&stream]), (0, mark));
    }

    #[test]
    fn a_bel_inside_a_csi_is_not_a_terminator() {
        // OSC's terminator set is **not** valid in CSI: `vte`'s CSI states `execute` C0s
        // in place and do not change the state, so `ESC [ 2 BEL J` is still an ED 2. An
        // arrangement that shared the two sets would split the sequence boundary the grid
        // sees from ours.
        assert_eq!(clears(b"\x1b[2\x07J"), 1);
        assert_eq!(clears(b"\x1b[\r2J"), 1);
        // 0x7F and bytes above 0x7F are ignored too (`anywhere`'s last arm), they do not
        // leave the state.
        assert_eq!(clears(b"\x1b[2\x7fJ"), 1);
        assert_eq!(clears(b"\x1b[2\x80J"), 1);
    }

    #[test]
    fn the_screen_clear_survives_a_split_at_every_byte() {
        // The whole state has to be carried across a chunk boundary: "I'm in a CSI",
        // "parameter 2" and "the sequence is still plain" live between two `read()`s too.
        let seq: &[u8] = b"\x1b[2J";
        for at in 0..=seq.len() {
            let (head, tail) = seq.split_at(at);
            assert_eq!(
                clears_and_marks_of_chunks(&[head, tail]).0,
                1,
                "split point {at}"
            );
        }
    }

    #[test]
    fn unknown_submark_and_broken_payload_are_ignored() {
        assert_eq!(marks(b"\x1b]133;Z\x07"), vec![]);
        assert_eq!(marks(b"\x1b]133;AB\x07"), vec![]);
        assert_eq!(marks(b"\x1b]133;\x07"), vec![]);
        assert_eq!(marks(b"\x1b]133\x07"), vec![]);
    }

    #[test]
    fn other_osc_numbers_never_touch_the_buffer() {
        // OSC 52's payload can legitimately be megabytes; so that what the bound
        // distinguishes is preserved that path never touches the buffer.
        let mut stream = b"\x1b]52;c;".to_vec();
        stream.extend(std::iter::repeat_n(b'Z', 100_000));
        stream.push(0x07);
        stream.extend_from_slice(b"\x1b]133;B\x07");

        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        scanner.feed(&stream, |event| {
            if let ScanEvent::Mark(mark) = event {
                seen.push(mark);
            }
        });

        assert_eq!(seen, vec![Mark::PromptEnd]);
        assert_eq!(scanner.payload.capacity(), PAYLOAD_LIMIT);
    }

    #[test]
    fn oversized_payload_is_dropped_and_the_next_sequence_survives() {
        let mut stream = b"\x1b]133;D;".to_vec();
        stream.extend(std::iter::repeat_n(b'9', PAYLOAD_LIMIT + 1));
        stream.push(0x07);
        stream.extend_from_slice(b"\x1b]133;A\x07");

        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        scanner.feed(&stream, |event| {
            if let ScanEvent::Mark(mark) = event {
                seen.push(mark);
            }
        });

        assert_eq!(
            seen,
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
        assert_eq!(scanner.payload.capacity(), PAYLOAD_LIMIT);
    }

    #[test]
    fn control_bytes_inside_the_payload_are_dropped_like_vte() {
        // `vte` does not take it into the payload; if we had, a code with a line ending
        // pasted on would look corrupt.
        assert_eq!(
            marks(b"\x1b]133;D;0\r\x07"),
            vec![Mark::CommandEnd {
                exit: Some(0),
                id: None
            }]
        );
    }

    #[test]
    fn plain_text_around_the_marks_is_ignored() {
        assert_eq!(
            marks(b"merhaba\x1b]133;A\x07dunya\x1b]133;B\x07$ ls\r\n"),
            vec![
                Mark::PromptStart {
                    id: None,
                    click_events: false
                },
                Mark::PromptEnd
            ]
        );
    }

    #[test]
    fn marks_walk_the_state_through_a_whole_command() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Prompt));

        log.apply(Mark::PromptEnd);
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Input));

        log.apply(Mark::CommandStart);
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Running));

        log.apply(Mark::CommandEnd {
            exit: Some(2),
            id: None,
        });
        assert_eq!(
            log.local.state,
            Some(ShellState {
                phase: ShellPhase::Finished,
                last_exit: Some(2),
            })
        );
    }

    #[test]
    fn an_unreadable_code_does_not_inherit_the_previous_one() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::CommandEnd {
            exit: Some(2),
            id: None,
        });
        log.apply(Mark::CommandEnd {
            exit: None,
            id: None,
        });
        assert_eq!(log.local.state.and_then(|s| s.last_exit), None);
    }

    /// Opens and closes a block; the ledger's ordinary flow.
    fn run_block(log: &mut ShellLog, id: u32, exit: Option<i32>) {
        log.apply(Mark::PromptStart {
            id: Some(id),
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        log.apply(Mark::CommandEnd { exit, id: Some(id) });
    }

    /// The exit code the block recorded; `None` if it is not in the ledger or is
    /// still open.
    ///
    /// The tests below ask for the **code**, not the duration: the elapsed time comes
    /// from the real clock and cannot be made equal. Comparing with the whole
    /// `Outcome` would make them clock-dependent and brittle.
    fn exit_of(log: &ShellLog, id: u32) -> Option<Option<i32>> {
        match log.local.blocks.get(id)? {
            Outcome::Finished { exit, .. } => Some(exit),
            Outcome::Pending { .. } => None,
        }
    }

    #[test]
    fn the_log_remembers_each_block_by_its_id() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        run_block(&mut log, 1, Some(0));
        run_block(&mut log, 2, Some(130));
        log.apply(Mark::PromptStart {
            id: Some(3),
            click_events: false,
        });

        assert_eq!(exit_of(&log, 1), Some(Some(0)));
        assert_eq!(exit_of(&log, 2), Some(Some(130)));
        // Open but not closed: running or an empty prompt.
        assert_eq!(
            log.local.blocks.get(3),
            Some(Outcome::Pending { started: 0 })
        );
        assert_eq!(log.local.blocks.get(4), None);
    }

    /// The start's value comes from the wall clock; the tests compare it
    /// with the clock read around the mark and with itself, never with a
    /// fixed instant.
    fn started_of(log: &ShellLog, id: u32) -> Option<u32> {
        match log.local.blocks.get(id)? {
            Outcome::Pending { started } | Outcome::Finished { started, .. } => Some(started),
        }
    }

    #[test]
    fn a_block_keeps_the_start_its_first_command_mark_stamped() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        assert_eq!(started_of(&log, 1), Some(0), "no `C` yet: unknown");

        let before = wall_secs();
        log.apply(Mark::CommandStart);
        let after = wall_secs();
        let started = started_of(&log, 1).unwrap();
        assert!(
            started != 0 && (before..=after).contains(&started),
            "{before} ≤ {started} ≤ {after}"
        );

        // A second integration's `C` does not move it (the stamp is set
        // aside so that the same second would not hide an overwrite).
        log.local.blocks.entries[0] = Outcome::Pending { started: 7 };
        log.apply(Mark::CommandStart);
        assert_eq!(started_of(&log, 1), Some(7));
        // Nor does one after an identity-less `A` reset the clock: the open
        // block is still the same command's.
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert_eq!(started_of(&log, 1), Some(7));

        // `D` keeps it.
        log.apply(Mark::CommandEnd {
            exit: Some(2),
            id: Some(1),
        });
        assert!(matches!(
            log.local.blocks.get(1),
            Some(Outcome::Finished {
                exit: Some(2),
                started: 7,
                ..
            })
        ));

        // A `C` after an identity-less `A` is not the finished block's.
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert_eq!(started_of(&log, 1), Some(7));

        // A block that never saw `C` closes with its start unknown.
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(2),
        });
        assert_eq!(started_of(&log, 2), Some(0));
        // Nor does a later `C` stamp it: it is finished, not unstamped.
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert_eq!(started_of(&log, 2), Some(0));

        // A reopened identity starts over.
        run_block(&mut log, 3, Some(0));
        assert_ne!(started_of(&log, 3), Some(0));
        log.apply(Mark::PromptStart {
            id: Some(3),
            click_events: false,
        });
        assert_eq!(started_of(&log, 3), Some(0));
    }

    #[test]
    fn a_command_end_without_a_start_is_ignored() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::CommandEnd {
            exit: Some(1),
            id: Some(77),
        });
        assert_eq!(log.local.blocks.get(77), None);
    }

    #[test]
    fn the_oldest_block_falls_out_of_the_full_log() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        for id in 1..=(BLOCK_LOG_FLOOR as u32 + 2) {
            run_block(&mut log, id, Some(0));
        }
        // The dropped block has no color; the frame path **does not draw** it, does not draw it wrongly.
        assert_eq!(log.local.blocks.get(1), None);
        assert_eq!(log.local.blocks.get(2), None);
        assert_eq!(exit_of(&log, 3), Some(Some(0)));
        assert_eq!(exit_of(&log, BLOCK_LOG_FLOOR as u32 + 2), Some(Some(0)));
    }

    #[test]
    fn reopening_an_id_drops_only_what_followed_it() {
        // Defensive arm: our counter is monotonic across the shell instance, so this
        // happens only with a `bt_block=` we did not print. When it does, not the whole
        // ledger but what comes AFTER that identity is dropped.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        run_block(&mut log, 1, Some(0));
        run_block(&mut log, 2, Some(0));
        run_block(&mut log, 1, Some(3));

        assert_eq!(exit_of(&log, 1), Some(Some(3)));
        assert_eq!(log.local.blocks.get(2), None);
    }

    #[test]
    fn a_foreign_aid_is_ignored() {
        // `aid` in the specification is the "application id" and generally carries a pid,
        // that is, it is CONSTANT across the session. If we read it as an identity, an
        // integration that complies with the specification (the user's rc, a nested REPL,
        // the far side of SSH) would print the same value at every prompt and make the
        // ledger non-contiguous every time; a `D` falling into the range would overwrite
        // our block's color with someone else's code.
        assert_eq!(
            marks(b"\x1b]133;A;aid=4711\x07"),
            vec![Mark::PromptStart {
                id: None,
                click_events: false
            }]
        );
        assert_eq!(
            marks(b"\x1b]133;D;1;aid=4711\x07"),
            vec![Mark::CommandEnd {
                exit: Some(1),
                id: None
            }]
        );

        // And foreign marks cannot touch our ledger.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        run_block(&mut log, 1, Some(0));
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::CommandEnd {
            exit: Some(1),
            id: None,
        });
        assert_eq!(exit_of(&log, 1), Some(Some(0)));
    }

    /// The tests' encoder — in production its counterpart is the shell's pure-zsh arm.
    fn b64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let (a, b, c) = (
                u32::from(chunk[0]),
                chunk.get(1).map_or(0, |&b| u32::from(b)),
                chunk.get(2).map_or(0, |&b| u32::from(b)),
            );
            let word = a << 16 | b << 8 | c;
            for slot in 0..4 {
                if slot <= chunk.len() {
                    out.push(ALPHABET[(word >> (18 - 6 * slot) & 0x3f) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// The mirror sequence; `highlights` is joined with line breaks and base64'd.
    fn dock_update(
        cursor: usize,
        pre: &str,
        buffer: &str,
        post: &str,
        highlights: &[&str],
    ) -> Vec<u8> {
        format!(
            "\x1b]8133;u;{cursor};{};{};{};{}\x07",
            b64(pre.as_bytes()),
            b64(buffer.as_bytes()),
            b64(post.as_bytes()),
            b64(highlights.join("\n").as_bytes()),
        )
        .into_bytes()
    }

    /// Since `DockEvent` lends, the tests keep an owned copy.
    #[derive(Debug, PartialEq, Eq)]
    enum DockSnapshot {
        Update(DockState),
        End,
        Unavailable(DockFault),
        Branch(String),
        Editable,
        Grid,
    }

    fn dock_events_of_chunks(chunks: &[&[u8]]) -> Vec<DockSnapshot> {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        for chunk in chunks {
            scanner.feed(chunk, |event| {
                if let ScanEvent::Dock(event) = event {
                    seen.push(snapshot_of(event));
                }
            });
        }
        seen
    }

    fn snapshot_of(event: DockEvent<'_>) -> DockSnapshot {
        match event {
            DockEvent::Update(line) => DockSnapshot::Update(line.clone()),
            DockEvent::End => DockSnapshot::End,
            DockEvent::Unavailable(fault) => DockSnapshot::Unavailable(fault),
            DockEvent::Branch { branch, .. } => DockSnapshot::Branch(branch.to_owned()),
            DockEvent::Editable => DockSnapshot::Editable,
            DockEvent::Grid => DockSnapshot::Grid,
        }
    }

    /// The dock events that carry our remote shell's identity, with it.
    fn remote_dock_events(bytes: &[u8]) -> Vec<(RemoteShell, DockSnapshot)> {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        scanner.feed(bytes, |event| {
            if let ScanEvent::RemoteDock { shell, event } = event {
                seen.push((shell, snapshot_of(event)));
            }
        });
        seen
    }

    /// A dock sequence as our remote shell prints it: the identity of its
    /// block comes first, the rest is the local form byte for byte.
    fn remote_dock(parent: u32, id: u32, local_form: &[u8]) -> Vec<u8> {
        let head = b"\x1b]8133;";
        let mut out = head.to_vec();
        out.extend_from_slice(format!("bt_remote={parent}.9.{id};").as_bytes());
        out.extend_from_slice(local_form.strip_prefix(&head[..]).expect("a dock sequence"));
        out
    }

    fn dock_events(bytes: &[u8]) -> Vec<DockSnapshot> {
        dock_events_of_chunks(&[bytes])
    }

    /// The single `DockState` of an update; if anything else came, it drops.
    fn dock_line(bytes: &[u8]) -> DockState {
        match dock_events(bytes).pop() {
            Some(DockSnapshot::Update(line)) => line,
            other => panic!("an update was expected, got: {other:?}"),
        }
    }

    #[test]
    fn the_dock_arm_decodes_the_five_variables() {
        let line = dock_line(&dock_update(
            3,
            "❯ ",
            "git sta",
            "tus",
            &["0 3 fg=green,bold"],
        ));
        assert_eq!(line.status, DockStatus::Live);
        assert_eq!(line.predisplay, "❯ ");
        assert_eq!(line.buffer, "git sta");
        assert_eq!(line.postdisplay, "tus");
        // `$CURSOR` 3, `PREDISPLAY` two characters: 5 in the display space.
        assert_eq!(line.cursor, 5);
        assert_eq!(
            line.highlights,
            vec![Highlight {
                // `PREDISPLAY` is two characters: the unprefixed offset is counted after it.
                start: 2,
                end: 5,
                style: HighlightStyle {
                    fg: Some(HighlightColor::Indexed(2)),
                    bold: true,
                    ..HighlightStyle::default()
                },
            }]
        );
    }

    #[test]
    fn highlight_offsets_collapse_into_one_space() {
        // The `P` prefix ties the offset to the start of PREDISPLAY, the unprefixed one
        // to BUFFER's: both descend into the single space counted from the start of the
        // display.
        let line = dock_line(&dock_update(
            0,
            "ab",
            "cd",
            "",
            &["P0 2 fg=red", "0 2 bg=4"],
        ));
        assert_eq!(line.highlights[0].start, 0);
        assert_eq!(line.highlights[0].end, 2);
        assert_eq!(
            line.highlights[0].style.fg,
            Some(HighlightColor::Indexed(1))
        );
        assert_eq!(line.highlights[1].start, 2);
        assert_eq!(line.highlights[1].end, 4);
        assert_eq!(
            line.highlights[1].style.bg,
            Some(HighlightColor::Indexed(4))
        );
    }

    #[test]
    fn a_highlight_keeps_what_it_understands_and_drops_the_rest() {
        // `memo=` is a free tail field, `blink` an attribute we do not recognize; neither
        // must drop the record — if it did the whole range would be left colorless.
        let line = dock_line(&dock_update(
            0,
            "",
            "xy",
            "",
            &["0 2 fg=#ff8800,underline,blink memo=zsh-syntax-highlighting"],
        ));
        assert_eq!(
            line.highlights,
            vec![Highlight {
                start: 0,
                end: 2,
                style: HighlightStyle {
                    fg: Some(HighlightColor::Rgb(0xff8800)),
                    underline: true,
                    ..HighlightStyle::default()
                },
            }]
        );

        // A reversed range and an unreadable offset drop the record, not the sequence.
        let line = dock_line(&dock_update(0, "", "xy", "", &["5 1 fg=red", "a b fg=red"]));
        assert_eq!(line.highlights, vec![]);
    }

    #[test]
    fn offsets_never_point_past_the_mirrored_text() {
        // A `region_highlight` built from a stale `BUFFER` snapshot can point outside the
        // text; carrying it to the drawing side would create a clamping or panic debt
        // there.
        let line = dock_line(&dock_update(
            0,
            "ab",
            "cd",
            "",
            &["0 99 fg=red", "50 60 fg=red"],
        ));
        assert_eq!(line.highlights.len(), 1);
        assert_eq!(line.highlights[0].start, 2);
        assert_eq!(line.highlights[0].end, 4);

        // The cursor is not left to the shell's word either: at most the end of `BUFFER`.
        assert_eq!(dock_line(&dock_update(99, "ab", "cd", "ef", &[])).cursor, 4);
    }

    #[test]
    fn the_dock_end_closes_the_mirror() {
        assert_eq!(dock_events(b"\x1b]8133;e\x07"), vec![DockSnapshot::End]);
    }

    #[test]
    fn extra_trailing_fields_are_tolerated() {
        // A forward-looking field: a future special mode signal should be addable
        // without reopening this parser.
        let mut sequence = dock_update(1, "", "ab", "", &[]);
        sequence.pop();
        sequence.extend_from_slice(b";mode=isearch\x07");
        assert_eq!(dock_line(&sequence).buffer, "ab");
    }

    #[test]
    fn a_tab_in_the_buffer_carries_no_ink() {
        // **A measured defect** (user, 2026-09-18): pressing Tab with an empty dock made
        // the caret leap from the dock to the grid. The chain was measured in a real zsh —
        // Tab makes `BUFFER='\t'`, the mirror said `Some('\t')`, the grid said `None`
        // because it expands the tab into blanks; when the freshness gate
        // (`Session::frame`) did not match, suppression lifted and the caret's owner
        // changed.
        assert_eq!(dock_line(&dock_update(1, "", "\t", "", &[])).last_ink, None);
        // It must drop the previous letter when the tab is **at the end** too: on the grid
        // the line's last ink is still `s`.
        assert_eq!(
            dock_line(&dock_update(3, "", "ls\t", "", &[])).last_ink,
            Some('s')
        );
        // The text before the tab is not affected.
        assert_eq!(
            dock_line(&dock_update(3, "", "\tls", "", &[])).last_ink,
            Some('s')
        );
        // The blank's rule did not change and ink is still ink.
        assert_eq!(
            dock_line(&dock_update(3, "", "ls ", "", &[])).last_ink,
            Some('s')
        );
    }

    #[test]
    fn padding_is_optional() {
        // The encoding side is pure zsh; to require padding would tie the channel to an
        // implementation detail of it.
        let padded = dock_line(&dock_update(0, "", "abcd", "", &[]));
        let bare = dock_line(b"\x1b]8133;u;0;;YWJjZA;;\x07");
        assert_eq!(padded.buffer, "abcd");
        assert_eq!(bare.buffer, "abcd");
    }

    #[test]
    fn a_broken_payload_is_reported_not_panicked() {
        // Three corruptions, one answer: we cannot show it.
        for sequence in [
            &b"\x1b]8133;u;0;;!!!!;;\x07"[..], // not in the base64 alphabet
            &b"\x1b]8133;u;0;;YQ;\x07"[..],    // alan eksik
            &b"\x1b]8133;u;abc;;;;\x07"[..],   // the cursor is not a number
            &b"\x1b]8133;u;0;;gA;;\x07"[..],   // invalid UTF-8
            &b"\x1b]8133;z\x07"[..],           // unrecognized operation
            &b"\x1b]8133;\x07"[..],            // empty payload
        ] {
            assert_eq!(
                dock_events(sequence),
                vec![DockSnapshot::Unavailable(DockFault::Malformed)],
                "dizi: {:?}",
                String::from_utf8_lossy(sequence)
            );
        }
    }

    #[test]
    fn an_oversized_dock_payload_is_visible_and_the_next_sequence_survives() {
        // Unlike 133's silent drop, the overflow **returns a result** to the caller;
        // a sound sequence that follows is still seen.
        let mut stream = b"\x1b]8133;u;0;;".to_vec();
        stream.extend(std::iter::repeat_n(b'A', DOCK_PAYLOAD_LIMIT + 1));
        stream.push(0x07);
        stream.extend_from_slice(&dock_update(1, "", "ok", "", &[]));

        let seen = dock_events(&stream);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], DockSnapshot::Unavailable(DockFault::Overflow));
        assert!(matches!(&seen[1], DockSnapshot::Update(line) if line.buffer == "ok"));
    }

    /// The **local** paths the directory arm decodes.
    fn cwd_events(bytes: &[u8]) -> Vec<String> {
        cwd_events_of(bytes, true)
    }

    /// The paths the directory arm decodes, whose authority is local (`local`) or
    /// not.
    fn cwd_events_of(bytes: &[u8], local: bool) -> Vec<String> {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        scanner.feed(bytes, |event| {
            if let ScanEvent::Cwd { path, local: is } = event
                && is == local
            {
                seen.push(path.to_owned());
            }
        });
        seen
    }

    #[test]
    fn the_cwd_arm_decodes_a_percent_encoded_path() {
        // Percent decoding: a blank and a multi-byte character.
        assert_eq!(
            cwd_events(b"\x1b]7;file:///Users/a%20b/%C3%A7\x07"),
            ["/Users/a b/ç"]
        );
        // Both authorities are this machine: empty and `localhost`.
        assert_eq!(cwd_events(b"\x1b]7;file://localhost/tmp\x07"), ["/tmp"]);
        // The scheme is case-insensitive (RFC 3986).
        assert_eq!(cwd_events(b"\x1b]7;FILE:///tmp\x07"), ["/tmp"]);
        // The payload is **not split** into fields: a path carrying `;` is valid.
        assert_eq!(cwd_events(b"\x1b]7;file:///tmp/a;b\x07"), ["/tmp/a;b"]);
        // An unencoded path is read too: percent encoding is not mandatory.
        assert_eq!(cwd_events(b"\x1b]7;file:///tmp/plain\x07"), ["/tmp/plain"]);
    }

    #[test]
    fn a_named_host_is_foreign_and_a_broken_uri_is_ignored() {
        // A named host is **foreign**: it produces an event but is not local, so it
        // never writes to the local directory — it goes to the remote slot.
        let named = b"\x1b]7;file://remote.example/tmp\x07";
        assert_eq!(cwd_events(named), Vec::<String>::new());
        assert_eq!(cwd_events_of(named, false), ["/tmp"]);
        // The only answer for the rest: no event at all. The direction is safe — the old
        // path stays on screen.
        for sequence in [
            &b"\x1b]7;/tmp\x07"[..],          // no scheme
            b"\x1b]7;http://host/tmp\x07",    // foreign scheme
            b"\x1b]7;file:/tmp\x07",          // no authority section
            b"\x1b]7;file://localhost\x07",   // no path
            b"\x1b]7;file:///tmp/%zz\x07",    // corrupt percent escape
            b"\x1b]7;file:///tmp/%e0%80\x07", // not UTF-8
            b"\x1b]7;\x07",                   // empty payload
        ] {
            assert!(
                cwd_events(sequence).is_empty() && cwd_events_of(sequence, false).is_empty(),
                "the sequence passed: {}",
                String::from_utf8_lossy(sequence)
            );
        }
    }

    #[test]
    fn the_machines_own_name_is_local_when_supplied() {
        // With the name supplied (`SessionOptions::hostname`) `file://$HOST/…`
        // writes the local directory; without it the same bytes stay foreign.
        let named = b"\x1b]7;file://MyMac/tmp\x07";
        let mut scanner = Scanner::new().hostname(Some("mymac".to_owned()));
        let mut seen = Vec::new();
        scanner.feed(named, |event| {
            if let ScanEvent::Cwd { path, local } = event {
                seen.push((path.to_owned(), local));
            }
        });
        assert_eq!(seen, [("/tmp".to_owned(), true)]);
        assert_eq!(cwd_events_of(named, false), ["/tmp"]);
        assert!(is_local_authority("", None));
        assert!(is_local_authority("LOCALHOST", None));
        assert!(!is_local_authority("mymac", None));
        assert!(!is_local_authority("other", Some("mymac")));
        assert!(!is_local_authority("x", Some("")));
    }

    #[test]
    fn an_oversized_cwd_payload_is_dropped_and_the_next_sequence_survives() {
        // The overflow is **silent** (unlike the mirror arm): the directory is not an
        // invisible detail, its old value stays on screen and the next prompt refreshes it.
        let mut stream = b"\x1b]7;file:///".to_vec();
        stream.extend(std::iter::repeat_n(b'a', CWD_PAYLOAD_LIMIT + 1));
        stream.push(0x07);
        stream.extend_from_slice(b"\x1b]7;file:///tmp\x07");

        assert_eq!(cwd_events(&stream), ["/tmp"]);
    }

    #[test]
    fn the_branch_op_touches_only_the_branch() {
        // The branch comes from the mirror's channel but is not the mirror's **state**:
        // `b` must leave both the text and the `Live`/`Idle` distinction as they are,
        // otherwise the per-prompt branch would darken every line for a frame.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(&dock_update(2, "% ", "ls", "", &[]), |event| {
            log.apply_scan(event);
        });
        scanner.feed(
            format!("\x1b]8133;b;{}\x07", b64(b"main")).as_bytes(),
            |event| log.apply_scan(event),
        );

        assert_eq!(log.context.branch, "main");
        assert_eq!(log.dock.status, DockStatus::Live);
        assert_eq!(log.dock.buffer, "ls");

        // If it is not a repository the body is empty and the branch is deleted — the
        // previous repository's branch must not hang on in the new directory.
        scanner.feed(b"\x1b]8133;b;\x07", |event| log.apply_scan(event));
        assert_eq!(log.context.branch, "");
        assert_eq!(log.dock.status, DockStatus::Live);
    }

    /// The `b` sequence with the environment report after the branch, each
    /// field base64 like the scripts print it.
    fn branch_with(branch: &str, fields: [&str; 5]) -> Vec<u8> {
        let mut out = format!("\x1b]8133;b;{}", b64(branch.as_bytes()));
        for field in fields {
            out.push(';');
            out.push_str(&b64(field.as_bytes()));
        }
        out.push('\x07');
        out.into_bytes()
    }

    #[test]
    fn the_branch_op_carries_the_environment_report() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]7;file:///Users/me/api\x07", |event| {
            log.apply_scan(event);
        });
        let bytes = branch_with(
            "main",
            [
                "/Users/me/api/.venv",
                ".venv",
                "/Users/me/miniconda3",
                "(base) ",
                "/Users/me/.nvm/versions/node/v22.11.0/bin/node",
            ],
        );
        let mut outcome = ScanOutcome::default();
        scanner.feed(&bytes, |event| outcome = log.apply_scan_answering(event, 0));
        assert!(outcome.environment, "a new report is an edge");
        assert_eq!(log.context.branch, "main");
        let request = log.environment_request();
        assert_eq!(request.generation, 1);
        assert_eq!(request.cwd, "/Users/me/api");
        assert_eq!(
            request.reported,
            ShellEnvironment {
                virtual_env: "/Users/me/api/.venv".into(),
                virtual_env_prompt: ".venv".into(),
                conda_prefix: "/Users/me/miniconda3".into(),
                conda_prompt: "(base) ".into(),
                node: "/Users/me/.nvm/versions/node/v22.11.0/bin/node".into(),
            }
        );

        // The same report from the same directory — every ordinary prompt —
        // is not an edge: nothing is posted, nothing is read again.
        scanner.feed(&bytes, |event| outcome = log.apply_scan_answering(event, 0));
        assert!(!outcome.environment, "a repeated report is an edge");
        assert_eq!(log.environment_request().generation, 1);

        // The same report from another directory is: the Node project is the
        // directory's question.
        scanner.feed(b"\x1b]7;file:///Users/me\x07", |event| {
            log.apply_scan(event);
        });
        scanner.feed(&bytes, |event| outcome = log.apply_scan_answering(event, 0));
        assert!(outcome.environment);
        assert_eq!(log.environment_request().generation, 2);
        assert_eq!(log.environment_request().cwd, "/Users/me");
    }

    #[test]
    fn the_previous_branch_op_reports_no_environment() {
        // A shell still running the previous script sends the branch alone:
        // the report is empty — nothing active — and the branch reads as before.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(
            &branch_with("main", ["/v", "v", "", "", "/bin/node"]),
            |event| log.apply_scan(event),
        );
        scanner.feed(
            format!("\x1b]8133;b;{}\x07", b64(b"main")).as_bytes(),
            |event| log.apply_scan(event),
        );
        assert_eq!(log.context.branch, "main");
        assert_eq!(
            log.environment_request().reported,
            ShellEnvironment::default()
        );

        // A field that does not decode empties that field alone.
        scanner.feed(
            format!(
                "\x1b]8133;b;{};{};!!!!\x07",
                b64(b"main"),
                b64(b"/Users/me/api/.venv")
            )
            .as_bytes(),
            |event| log.apply_scan(event),
        );
        let reported = log.environment_request().reported;
        assert_eq!(reported.virtual_env, "/Users/me/api/.venv");
        assert_eq!(reported.virtual_env_prompt, "");
        assert_eq!(log.context.branch, "main");
    }

    #[test]
    fn an_environment_answer_is_for_its_own_report() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let shown = DockEnvironment {
            python: "(.venv)".into(),
            python_version: "3.12".into(),
            node: String::new(),
            node_wanted: String::new(),
        };
        // No report yet: generation 0 is the only one an answer can name.
        scanner.feed(
            &branch_with("main", ["/a/.venv", "", "", "", ""]),
            |event| {
                log.apply_scan(event);
            },
        );
        assert!(!log.set_environment(0, &shown), "a stale answer was taken");
        assert!(log.set_environment(1, &shown));
        assert_eq!(log.context.environment, shown);
        assert!(
            !log.set_environment(1, &shown),
            "the same answer is no change"
        );

        // A control character drops the answer whole: the strings come from
        // the shell's variables.
        let broken = DockEnvironment {
            python: "(.ve\x1bnv)".into(),
            ..shown.clone()
        };
        assert!(!log.set_environment(1, &broken));
        assert_eq!(log.context.environment, shown);

        // The answer stays while a command runs: it is the prompt's, not the
        // command's.
        scanner.feed(b"\x1b]133;C\x07\x1b]133;D;0\x07", |event| {
            log.apply_scan(event);
        });
        assert_eq!(log.context.environment, shown);
    }

    #[test]
    fn a_remote_shells_environment_report_is_ignored() {
        // Behind ssh the only `b` that can arrive is the server's: its paths
        // name the server's files, not this Mac's.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(
            &branch_with("main", ["", "", "", "", "/bin/node"]),
            |event| {
                log.apply_scan(event);
            },
        );
        log.set_remote(Some(&RemoteTarget::ssh("prod")));
        let mut outcome = ScanOutcome::default();
        scanner.feed(
            &branch_with("dev", ["/srv/.venv", "srv", "", "", ""]),
            |event| outcome = log.apply_scan_answering(event, 0),
        );
        assert!(!outcome.environment);
        assert_eq!(log.environment_request().reported.node, "/bin/node");
        assert_eq!(log.environment_request().reported.virtual_env, "");
    }

    /// **A fast command produces no handover** — the hold's core claim.
    ///
    /// The measured symptom: while `ls` runs the phase lasts 44
    /// ms, the cursor animation settles in 230 ms; the caret leaves the dock and comes
    /// back halfway and the eye reads that as a jump.
    ///
    /// That the handover starts **at `line-finish`** is pinned here too: without `C`
    /// arriving, as soon as the mirror drops to `Idle` the raw answer becomes `Grid`.
    /// A threshold tied to `running_since` would not see this first transition.
    #[test]
    fn a_fast_command_never_hands_the_caret_over() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]133;A\x07\x1b]133;B\x07", |event| {
            log.apply_scan(event)
        });
        scanner.feed(&dock_update(2, "% ", "ls", "", &[]), |event| {
            log.apply_scan(event)
        });

        // **`now` is taken after the events.** If it were taken first `caret_since` would
        // be ahead of it, `saturating_duration_since` would clamp to zero and the test
        // would stay green at every value with `HANDOVER_HOLD > 0` — even though a 1 ms
        // hold never catches `ls`'s 44 ms.
        let at_prompt = log.caret(Instant::now());
        assert_eq!(
            at_prompt.home,
            CaretHome::Dock,
            "at the prompt the caret is the dock's"
        );
        assert_eq!(
            at_prompt.hold_left, None,
            "no clock must be set while not holding: zero frames while idle"
        );

        // Enter → `line-finish`: the mirror released the line, the phase is still `Input`.
        scanner.feed(b"\x1b]8133;e\x07", |event| log.apply_scan(event));
        let now = Instant::now();
        // The mirror is held but the state the handover asks about is `Idle`.
        assert_eq!(
            caret_home(log.local.state, log.caret_status(), false),
            CaretHome::Grid,
            "the raw answer is already `Grid` at `line-finish`"
        );
        let handing_over = log.caret(now);
        assert_eq!(
            handing_over.home,
            CaretHome::Dock,
            "the hold must hide the handover"
        );
        assert!(
            handing_over.hold_left.is_some(),
            "the hold's remainder must request a frame, otherwise the handover would wait for the next damage"
        );

        // The command ran and finished — all inside the hold.
        scanner.feed(b"\x1b]133;C\x07", |event| log.apply_scan(event));
        assert_eq!(
            log.caret(now).home,
            CaretHome::Dock,
            "hidden while running too"
        );
        scanner.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07", |event| {
            log.apply_scan(event)
        });
        let after = log.caret(now);
        assert_eq!(after.home, CaretHome::Dock);
        assert_eq!(
            after.hold_left, None,
            "the raw answer returned to `Dock`: the clock must go out (named stop condition)"
        );
    }

    /// **A slow command's handover does happen**, delayed by the hold duration; and
    /// **the reverse direction is never held**.
    ///
    /// Both in a single test, because the second is the first's acceptance: if the
    /// hold applied in both directions the caret would hang on the grid when the
    /// command finishes, and when the user started typing they would see a line in the
    /// dock with no caret.
    #[test]
    fn a_slow_command_hands_over_after_the_hold_but_comes_back_at_once() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]133;A\x07\x1b]133;B\x07", |event| {
            log.apply_scan(event)
        });
        scanner.feed(&dock_update(2, "% ", "sleep 2", "", &[]), |event| {
            log.apply_scan(event)
        });
        scanner.feed(b"\x1b]8133;e\x07\x1b]133;C\x07", |event| {
            log.apply_scan(event)
        });

        let now = Instant::now();
        assert_eq!(log.caret(now).home, CaretHome::Dock, "the hold continues");
        // The instant the hold **exactly** expires: the remainder is zero, so the handover becomes visible.
        let expired = now + HANDOVER_HOLD;
        let handed = log.caret(expired);
        assert_eq!(
            handed.home,
            CaretHome::Grid,
            "a slow command must hand over"
        );
        assert_eq!(handed.hold_left, None, "an expired hold requests no frame");

        // The command finished: the reverse direction is **instant**, no hold.
        scanner.feed(b"\x1b]133;D;0\x07", |event| log.apply_scan(event));
        let back = log.caret(expired);
        assert_eq!(back.home, CaretHome::Dock, "Grid→Dock must not be delayed");
        assert_eq!(back.hold_left, None);
    }

    /// **The remote session comes before the hold**: a `set_remote`
    /// arriving right after `C`, while the hold is still going, takes the caret to the
    /// grid and sets no clock — on a band with no input line the caret would seat on
    /// the context line. When `D` deletes the remote state the predicate returns to
    /// today's answer.
    #[test]
    fn a_remote_session_takes_the_caret_before_the_hold() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]133;A\x07\x1b]133;B\x07", |event| {
            log.apply_scan(event)
        });
        scanner.feed(&dock_update(8, "% ", "ssh prod", "", &[]), |event| {
            log.apply_scan(event)
        });
        scanner.feed(b"\x1b]8133;e\x07\x1b]133;C\x07", |event| {
            log.apply_scan(event)
        });
        let now = Instant::now();
        assert_eq!(log.caret(now).home, CaretHome::Dock, "the hold continues");

        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        let remote = log.caret(now);
        assert_eq!(
            remote.home,
            CaretHome::Grid,
            "on the remote the caret is on the grid"
        );
        assert_eq!(
            remote.hold_left, None,
            "an answer that is not flipped requests no frame"
        );

        scanner.feed(b"\x1b]133;D;0\x07", |event| log.apply_scan(event));
        assert_eq!(log.context.remote, None);
        assert_eq!(log.caret(now + HANDOVER_HOLD).home, CaretHome::Dock);
    }

    /// **A remote session's identity-less OSC 8133 does not reach the local dock**: the
    /// mirror, the branch and the editing widget's capability stay as the local shell
    /// left them; our `D` ends the remote session and the next local 8133 applies.
    /// (Our remote shell's own, with its identity, is the remote dock's:
    /// `a_dock_event_that_is_not_our_remote_shells_leaves_the_dock_alone` and the tests
    /// around it.)
    #[test]
    fn a_remote_sessions_8133_is_ignored_until_the_local_d() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| log.apply_scan(event));
        };
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07");
        feed(
            &mut log,
            format!("\x1b]8133;b;{}\x07", b64(b"main")).as_bytes(),
        );
        feed(&mut log, &dock_update(8, "% ", "ssh prod", "", &[]));
        feed(&mut log, b"\x1b]8133;e\x07\x1b]133;C\x07");
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        let dock = log.dock.clone();
        let editable = log.dock_editable;

        feed(&mut log, &dock_update(2, "$ ", "rm", "", &[]));
        feed(
            &mut log,
            format!("\x1b]8133;b;{}\x07", b64(b"remote")).as_bytes(),
        );
        feed(&mut log, b"\x1b]8133;w\x07\x1b]8133;e\x07");
        assert_eq!(log.dock, dock, "the remote mirror is ignored");
        assert_eq!(log.context.branch, "main", "the remote branch is ignored");
        assert_eq!(log.dock_editable, editable, "the remote `w` is ignored");

        feed(&mut log, b"\x1b]133;D;0\x07");
        assert_eq!(log.context.remote, None);
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07");
        feed(&mut log, &dock_update(2, "% ", "ls", "", &[]));
        feed(
            &mut log,
            format!("\x1b]8133;b;{}\x07", b64(b"dev")).as_bytes(),
        );
        feed(&mut log, b"\x1b]8133;w\x07");
        assert_eq!(log.dock.buffer, "ls", "the local mirror applies again");
        assert_eq!(log.context.branch, "dev");
        assert!(log.dock_editable);
    }

    /// The first input after a remote login: one edge per command
    /// generation, none before the login is seen or once the command ended,
    /// and a new command starts over.
    #[test]
    fn the_first_input_after_a_login_is_one_edge_per_generation() {
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| {
                log.apply_scan_answering(event, 0);
            });
        };
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
        let first = log.command;
        assert!(!log.note_typed(), "the password: no login yet");
        log.login = Some(first);
        assert!(log.note_typed());
        assert_eq!(log.typed, Some(first));
        assert!(!log.note_typed(), "once per generation");
        // The command ended: its login vouches for nothing.
        feed(&mut log, b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07");
        log.typed = None;
        assert!(!log.note_typed());
        // The next command's login starts over.
        feed(&mut log, b"\x1b]133;C\x07");
        assert_ne!(log.command, first);
        assert!(!log.note_typed(), "an older generation's login");
        log.login = Some(log.command);
        assert!(log.note_typed());
        assert_eq!(log.typed, Some(log.command));
    }

    /// The remote bootstrap's `up` (`8133;i;up;{nonce}`): recorded
    /// with the command's generation while a command runs — before the probe
    /// and under a remote session alike, past `set_remote` and `D` — and
    /// ignored at a local prompt; a malformed nonce or another `i` word says
    /// nothing; neither touches the mirror or the dock.
    #[test]
    fn the_bootstraps_up_is_kept_with_its_generation_only_while_a_command_runs() {
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            let mut up = false;
            scanner.feed(bytes, |event| up |= log.apply_scan_answering(event, 0).up);
            up
        };
        // At a local prompt: no command, nothing recorded.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07");
        let dock = log.dock.clone();
        assert!(!feed(&mut log, b"\x1b]8133;i;up;00c0ffee00c0ffee\x07"));
        assert_eq!(log.remote_up, None, "a local prompt vouches for nothing");
        assert_eq!(log.dock, dock, "the mirror is untouched");

        // A command runs, the probe has not landed: kept with the generation.
        feed(&mut log, b"\x1b]133;C\x07");
        let generation = log.command;
        assert!(feed(&mut log, b"\x1b]8133;i;up;00c0ffee00c0ffee\x07"));
        assert_eq!(
            log.remote_up,
            Some((generation, "00c0ffee00c0ffee".to_owned()))
        );
        assert_eq!(log.dock, dock, "the mirror is untouched");
        // The probe's answer and the remote 8133 defense keep it; a second `up`
        // replaces it.
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(feed(&mut log, b"\x1b]8133;i;up;0123456789abcdef\x07"));
        assert_eq!(
            log.remote_up,
            Some((generation, "0123456789abcdef".to_owned())),
            "under the remote session too"
        );
        // Malformed or foreign: nothing, the last one stays.
        for bytes in [
            &b"\x1b]8133;i;up\x07"[..],
            b"\x1b]8133;i;up;\x07",
            b"\x1b]8133;i;up;00C0FFEE\x07",
            b"\x1b]8133;i;up;00c0ffee;x\x07",
            b"\x1b]8133;i;up;0x12\x07",
            b"\x1b]8133;i;ready;00c0ffee\x07",
            b"\x1b]8133;i\x07",
        ] {
            assert!(!feed(&mut log, bytes), "{bytes:?}");
            assert_eq!(
                log.remote_up,
                Some((generation, "0123456789abcdef".to_owned()))
            );
        }
        let long = format!("\x1b]8133;i;up;{}\x07", "a".repeat(NONCE_LIMIT + 1));
        assert!(!feed(&mut log, long.as_bytes()), "past the bound");
        // Our `D` ends the remote session, not the record: the pane's check may
        // come after it. The next `C` is a new generation.
        feed(&mut log, b"\x1b]133;D;0\x07");
        assert_eq!(log.context.remote, None);
        assert_eq!(
            log.remote_up.as_ref().map(|(generation, _)| *generation),
            Some(generation)
        );
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
        assert_ne!(
            log.command, generation,
            "a stale record is the caller's to see"
        );

        // Locally, without the remote defense, an `i` never makes the dock
        // unavailable (an unknown op would).
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07");
        feed(&mut log, &dock_update(2, "% ", "ls", "", &[]));
        feed(&mut log, b"\x1b]8133;i;whatever\x07");
        assert_eq!(log.dock.buffer, "ls");
        assert_eq!(log.dock.status, DockStatus::Live);
    }

    /// The remote bootstrap's fault (`8133;f`) reaches the remote state
    /// whether or not the probe has landed, never touches the mirror, and goes
    /// with the remote state; an unknown code says nothing.
    #[test]
    fn the_remote_bootstraps_fault_lives_with_the_remote_state() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| log.apply_scan(event));
        };
        feed(&mut log, b"\x1b]133;A\x07\x1b]133;B\x07");
        feed(&mut log, &dock_update(8, "% ", "ssh prod", "", &[]));
        feed(&mut log, b"\x1b]8133;e\x07\x1b]133;C\x07");
        let dock = log.dock.clone();
        // Before the probe: still recorded.
        feed(&mut log, b"\x1b]8133;f;write\x07");
        assert_eq!(log.context.remote_setup, Some(RemoteSetupFault::Write));
        assert_eq!(log.dock, dock, "the fault is not a mirror event");
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert_eq!(
            log.context.remote_setup,
            Some(RemoteSetupFault::Write),
            "the probe keeps it"
        );
        // While remote: recorded too (the 8133 gate is the dock's, not this).
        feed(&mut log, b"\x1b]8133;f;shell\x07");
        assert_eq!(log.context.remote_setup, Some(RemoteSetupFault::Shell));
        feed(&mut log, b"\x1b]8133;f;newer\x07\x1b]8133;f\x07");
        assert_eq!(
            log.context.remote_setup,
            Some(RemoteSetupFault::Shell),
            "unknown codes say nothing"
        );
        assert_eq!(log.dock, dock);
        feed(&mut log, b"\x1b]133;D;0\x07");
        assert_eq!(log.context.remote_setup, None, "our `D` clears it");
    }

    /// The stamp moves **on change**, not on every event.
    ///
    /// Every keystroke produces a mirror event; if the stamp were refreshed with them
    /// the hold would never expire and in a slow command the handover would **never**
    /// happen.
    #[test]
    fn the_stamp_moves_on_change_not_on_every_event() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(b"\x1b]133;A\x07\x1b]133;B\x07", |event| {
            log.apply_scan(event)
        });
        scanner.feed(&dock_update(0, "% ", "", "", &[]), |event| {
            log.apply_scan(event)
        });
        scanner.feed(b"\x1b]8133;e\x07", |event| log.apply_scan(event));
        let stamped = log.caret_since;

        // Events arriving after the handover do not change the raw answer (`Running` is
        // `Grid` too), so the stamp must stay in place.
        scanner.feed(b"\x1b]133;C\x07", |event| log.apply_scan(event));
        assert_eq!(
            log.caret_since, stamped,
            "an unchanged answer must not move the stamp"
        );
    }

    /// **A display carrying a line break is `Live`**: the dock breaks lines, so
    /// it can show it. Before multi-line input this mirror was `Multiline` and both the line and its
    /// caret stayed on the grid.
    #[test]
    fn a_newline_anywhere_in_the_display_keeps_the_mirror_live() {
        for (pre, buffer, post) in [
            ("", "echo a\necho b\n", ""),
            ("", "for x in 1 2 3; do\n  echo $x", ""),
            ("% \n", "ls", ""),
            ("", "ls", " a\nb"),
        ] {
            let line = dock_line(&dock_update(0, pre, buffer, post, &[]));
            assert_eq!(
                line.status,
                DockStatus::Live,
                "display carrying a line break: {pre:?} {buffer:?} {post:?}"
            );
            assert_eq!(line.buffer, buffer);
        }
    }

    /// **The last ink is from the display's last line**: the other half of the
    /// gate scans the grid's last input line. In a paste of `echo a\necho b\n` zsh
    /// keeps the final line break in the buffer and the cursor is on an empty line —
    /// the mirror must say `None` too. `\n` itself is not ink (the old filter passed it
    /// because its width was `None`).
    #[test]
    fn the_last_ink_comes_from_the_last_row_of_the_display() {
        let ink = |buffer: &str| dock_line(&dock_update(0, "", buffer, "", &[])).last_ink;
        assert_eq!(ink("echo a\necho b\n"), None);
        assert_eq!(ink("echo a\necho b"), Some('b'));
        assert_eq!(ink("echo a\n  "), None);
        assert_eq!(ink("\n"), None);
        // The suggestion is counted on the last line too, if it carries no line break.
        assert_eq!(
            dock_line(&dock_update(0, "", "ls\ngi", "t", &[])).last_ink,
            Some('t')
        );
    }

    /// **With clustered reading the last ink is the last cluster's head**: the
    /// grid's cell keeps `👍🏽` with `c = 👍`; if the mirror said `🏽` the gate would
    /// permanently say "stale" (the clustered sibling of the zero-width guard). The closed
    /// reading is as today: a skin tone is ink on its own.
    #[test]
    fn the_clustered_last_ink_is_the_head_of_the_last_cluster() {
        let ink = |cluster: bool, buffer: &str| {
            let mut scanner = Scanner::new().cluster(cluster);
            let mut seen = None;
            scanner.feed(&dock_update(0, "", buffer, "", &[]), |event| {
                if let ScanEvent::Dock(DockEvent::Update(line)) = event {
                    assert_eq!(
                        line.cluster, cluster,
                        "the reading was not carried to the mirror"
                    );
                    seen = Some(line.last_ink);
                }
            });
            seen.expect("an update was expected")
        };
        assert_eq!(ink(true, "ls 👍🏽"), Some('👍'));
        assert_eq!(ink(true, "🇹🇷"), Some('🇹'));
        assert_eq!(ink(true, "a 👨\u{200D}👩\u{200D}👧"), Some('👨'));
        assert_eq!(ink(true, "❤\u{FE0F} "), Some('❤'));
        assert_eq!(ink(true, "a\n🇹🇷\n"), None, "the last line is empty");
        assert_eq!(ink(true, "ls\t"), Some('s'), "a tab is not ink");
        // The closed reading: code point by code point, zero width is skipped.
        assert_eq!(ink(false, "ls 👍🏽"), Some('🏽'));
        assert_eq!(ink(false, "🇹🇷"), Some('🇷'));
        assert_eq!(ink(false, "❤\u{FE0F}"), Some('❤'));
    }

    /// **A control character the dock does not draw lowers the line to `Control`**
    /// — independent of position and body; tab excepted.
    #[test]
    fn a_control_char_anywhere_in_the_display_marks_the_mirror_control() {
        for (pre, buffer, post) in [
            ("", "\x01foo", ""),
            ("", "foo\x01", ""),
            ("", "echo \x1b[0m", ""),
            ("% \x7f", "ls", ""),
            ("", "ls", " \x02"),
        ] {
            let line = dock_line(&dock_update(0, pre, buffer, post, &[]));
            assert_eq!(
                line.status,
                DockStatus::Control,
                "a display carrying a control character stayed `Live`: {pre:?} {buffer:?} {post:?}"
            );
            assert_eq!(line.buffer, buffer, "the fields stay");
        }
        // **Tab is an exception**: it carries no information and a Ctrl-V Tab line must
        // stay in the dock. Emoji, an empty line and plain text are `Live` too.
        for buffer in ["ls\t", "\t", "🥰", "", "echo a"] {
            let line = dock_line(&dock_update(0, "% ", buffer, "", &[]));
            assert_eq!(line.status, DockStatus::Live, "{buffer:?}");
        }
        // A line break is not counted as a control character, another control
        // character is `Control` in a display with line breaks too.
        let both = dock_line(&dock_update(0, "", "a\x01\nb", "", &[]));
        assert_eq!(both.status, DockStatus::Control);
        // A control character in `PREBUFFER` too: the dock draws that too.
        let prebuffer = format!(
            "\x1b]8133;u;0;;{};;;{};{}\x07",
            b64(b"b"),
            b64(b"main"),
            b64(b"a\x01\n")
        );
        assert_eq!(dock_line(prebuffer.as_bytes()).status, DockStatus::Control);
        // The return is automatic: when the control character is deleted the next mirror is `Live`.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(&dock_update(4, "", "\x01foo", "", &[]), |event| {
            log.apply_scan(event)
        });
        assert_eq!(log.dock.status, DockStatus::Control);
        scanner.feed(&dock_update(3, "", "foo", "", &[]), |event| {
            log.apply_scan(event)
        });
        assert_eq!(log.dock.status, DockStatus::Live);
    }

    /// **`Control` is not held either** — `Unavailable`'s twin and the same reason: the
    /// caret of a line we cannot show is on the grid and must not stand in the dock,
    /// even for 150 ms.
    #[test]
    fn a_control_mirror_is_never_held() {
        let typing = Some(ShellState {
            phase: ShellPhase::Input,
            last_exit: None,
        });
        for held in [false, true] {
            assert_eq!(
                caret_home(typing, DockStatus::Control, held),
                CaretHome::Grid,
                "held={held}"
            );
        }
    }

    /// **The mirror takes its stamp in the same turn as the content**:
    /// `answers` is written at the mirror event, does not move on other events and
    /// `End` re-stamps it with the current generation.
    #[test]
    fn the_mirror_carries_the_generation_it_answers() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(&dock_update(2, "", "ls", "", &[]), |event| {
            log.apply_scan_answering(event, 7);
        });
        assert_eq!(log.dock.answers, 7);
        // A mark or branch event does not touch the stamp.
        scanner.feed(b"\x1b]133;B\x07", |event| {
            log.apply_scan_answering(event, 9);
        });
        assert_eq!(log.dock.answers, 7);
        scanner.feed(b"\x1b]8133;e\x07", |event| {
            log.apply_scan_answering(event, 9);
        });
        // In the `Input` phase `e` is held but the stamp is current at
        // once: the held line is ⏎'s answer.
        assert_eq!(
            log.dock.answers, 9,
            "the held mirror must carry the current stamp"
        );
        // A closed mirror does not carry the **old** stamp, it carries the current one:
        // the `Idle` base enters the dock's typing animations' input bound too.
        let _ = log.expire_end(Instant::now() + HANDOVER_HOLD);
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert_eq!(
            log.dock.answers, 9,
            "the closed mirror must carry the current stamp"
        );
    }

    /// **A `line-finish` between `PS2` lines is held**.
    ///
    /// zsh prints `e` at every `PS2` acceptance and right after it comes the new
    /// line's mirror (`u`, `PREBUFFER` filled); in between the phase is `Input`.
    /// Without the hold every ⏎ would shrink the band for a frame and the accepted
    /// line would appear on the grid for a moment. `Multiline`'s no-hold guard was
    /// replaced by this: that arm was removed, the hold's rule arrived.
    #[test]
    fn a_line_finish_while_typing_is_held_until_the_next_mirror() {
        let typing = |log: &mut ShellLog, scanner: &mut Scanner| {
            scanner.feed(b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07", |event| {
                log.apply_scan(event)
            });
            scanner.feed(&dock_update(16, "", "for i in 1 2; do", "", &[]), |event| {
                log.apply_scan_answering(event, 3);
            });
        };
        let end = |log: &mut ShellLog, scanner: &mut Scanner| {
            scanner.feed(b"\x1b]8133;e\x07", |event| {
                log.apply_scan_answering(event, 4);
            });
        };

        // `e` → display, band and suppression stay in place; the floor is the anchor's row.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        typing(&mut log, &mut scanner);
        end(&mut log, &mut scanner);
        let now = Instant::now();
        assert_eq!(log.dock.status, DockStatus::Live);
        assert_eq!(log.dock.buffer, "for i in 1 2; do");
        let input = log
            .suppressed_input()
            .expect("the held line must be suppressed");
        assert!(input.from_anchor, "the held line's floor is the anchor");
        assert_eq!(input.answers, 4, "`e` is ⏎'s answer");
        // The caret is in the dock and the clock is set: a frame is needed when the hold expires.
        let caret = log.caret(now);
        assert_eq!(caret.home, CaretHome::Dock);
        assert!(caret.hold_left.is_some());
        assert!(log.expire_end(now).is_some());

        // If `u` arrives the new mirror passes and the hold ends.
        let next = format!(
            "\x1b]8133;u;0;;;;;{};{}\x07",
            b64(b"main"),
            b64(b"for i in 1 2; do\n")
        );
        scanner.feed(next.as_bytes(), |event| {
            log.apply_scan_answering(event, 4);
        });
        assert_eq!(log.expire_end(now), None);
        assert_eq!(log.dock.prebuffer, "for i in 1 2; do\n");
        assert!(
            log.suppressed_input()
                .is_some_and(|input| input.from_anchor)
        );
        assert_eq!(log.caret(now).home, CaretHome::Dock);

        // `C` (the command ran) ends the hold instantly.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        typing(&mut log, &mut scanner);
        end(&mut log, &mut scanner);
        scanner.feed(b"\x1b]133;C\x07", |event| log.apply_scan(event));
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert_eq!(log.expire_end(Instant::now()), None);

        // When the time is up, today's reset; the stamp stays in place.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        typing(&mut log, &mut scanner);
        end(&mut log, &mut scanner);
        let later = Instant::now() + HANDOVER_HOLD;
        assert_eq!(log.expire_end(later), None);
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert!(log.dock.buffer.is_empty());
        assert_eq!(log.dock.answers, 4);
        assert_eq!(log.caret(later).home, CaretHome::Grid);

        // If the phase is not `Input` there is no hold (`e` does not arrive while a
        // command runs, but if it did it would be as today): instantly `Idle`.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        typing(&mut log, &mut scanner);
        scanner.feed(b"\x1b]133;C\x07", |event| log.apply_scan(event));
        end(&mut log, &mut scanner);
        assert_eq!(log.dock.status, DockStatus::Idle);
    }

    /// **The wheel's window is tied to the caret's place**: a change of
    /// suggestion leaves it, a change of the caret or the text removes it — a user
    /// typing or pressing an arrow key must see their caret.
    #[test]
    fn the_dock_scroll_ends_when_the_caret_moves() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| log.apply_scan(event));
        };
        feed(&mut log, &dock_update(2, "", "ls", "", &[]));
        log.dock_scroll = Some(0);
        feed(&mut log, &dock_update(2, "", "ls", " -la", &[]));
        assert_eq!(log.dock_scroll, Some(0), "a suggestion leaves the window");
        feed(&mut log, &dock_update(1, "", "ls", " -la", &[]));
        assert_eq!(log.dock_scroll, None, "the caret moved");
        log.dock_scroll = Some(0);
        feed(&mut log, &dock_update(1, "", "lxs", "", &[]));
        assert_eq!(log.dock_scroll, None, "the text changed");
    }

    /// **An empty mirror is measured by character**: a lone `\n` pushes the
    /// cursor down, so it is not empty; if `PREBUFFER` is filled it is not empty either
    /// (on a `for>` line the cursor is legitimately below the anchor) and the floor is
    /// the anchor.
    #[test]
    fn a_blank_mirror_has_no_character_at_all() {
        let input = |update: &[u8]| {
            let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
            let mut scanner = Scanner::new();
            scanner.feed(b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07", |event| {
                log.apply_scan(event)
            });
            scanner.feed(update, |event| log.apply_scan(event));
            log.suppressed_input().expect("the suppressed line")
        };
        let empty = input(&dock_update(0, "", "", "", &[]));
        assert!(empty.blank && !empty.from_anchor);
        // The shape of a bracketed paste: the caret is behind the trailing line break.
        let pasted = input(&dock_update(14, "", "echo a\necho b\n", "", &[]));
        assert!(!pasted.blank);
        assert_eq!(pasted.last_ink, None);
        assert!(!input(&dock_update(1, "", "\n", "", &[])).blank);
        let ps2 = format!(
            "\x1b]8133;u;0;;;;;{};{}\x07",
            b64(b"main"),
            b64(b"for i in 1 2; do\n")
        );
        let ps2 = input(ps2.as_bytes());
        assert!(!ps2.blank && ps2.from_anchor);
    }

    /// **The mirror's failure is not held** — the carve-out's deterministic guard.
    ///
    /// The integration test (`the_grid_keeps_the_input_line_when_the_mirror_
    /// cannot_show_it`) sees this only if `frame()` runs within 150 ms, so on a loaded
    /// machine it could stay green even if the carve-out were deleted — a guard that
    /// **leaks**. The query here is independent of the clock.
    #[test]
    fn a_faulty_mirror_is_never_held() {
        let typing = Some(ShellState {
            phase: ShellPhase::Input,
            last_exit: None,
        });
        for fault in [DockFault::Overflow, DockFault::Malformed] {
            assert_eq!(
                caret_home(typing, DockStatus::Unavailable(fault), true),
                CaretHome::Grid,
                "the caret of a line we cannot show cannot be held: {fault:?}"
            );
        }
        // The opposite end, with the same `held`: the arm where the hold is really
        // applied. Without the two together the test would stay green in the "the hold
        // does not work at all" state too.
        assert_eq!(
            caret_home(typing, DockStatus::Idle, true),
            CaretHome::Dock,
            "`Input`+`Idle` is the arm that can be held"
        );
    }

    /// The two deadlines **combine**, neither overwrites the other.
    ///
    /// Today `resolve_blocks` writes `next_tick` directly and that path depends on the
    /// running block's anchor being visible; the handover cannot be tied to it.
    /// Overwriting is silent in both directions: either the counter freezes or the
    /// handover never happens.
    #[test]
    fn two_deadlines_merge_into_the_sooner_one() {
        let tick = Duration::from_millis(600);
        let hold = Duration::from_millis(150);
        assert_eq!(sooner(Some(tick), Some(hold)), Some(hold));
        assert_eq!(
            sooner(Some(hold), Some(tick)),
            Some(hold),
            "order does not matter"
        );
        // One-sided states: the one that exists wins, the one that does not exist loses nothing.
        assert_eq!(sooner(Some(tick), None), Some(tick));
        assert_eq!(sooner(None, Some(hold)), Some(hold));
        assert_eq!(
            sooner(None, None),
            None,
            "if both sides are empty no clock is set"
        );
    }

    #[test]
    fn the_keymap_field_opens_the_gate_only_for_insert_keymaps() {
        // Allow list: the three names we recognize pass, **everything else** (a command
        // keymap, a name the user created with `bindkey -N`, a field that never arrived)
        // is closed. The direction is safe — not knowing closes the exception
        // (`Session::can_be_typed`).
        let with = |keymap: &str| {
            let sequence = format!(
                "\x1b]8133;u;0;;{};;;{}\x07",
                b64(b"ls"),
                b64(keymap.as_bytes())
            );
            dock_line(sequence.as_bytes()).insert_keymap
        };
        for keymap in ["main", "emacs", "viins"] {
            assert!(with(keymap), "{keymap} was not counted as an insert keymap");
        }
        for keymap in ["vicmd", "visual", "viopp", "isearch", "command", "mine", ""] {
            assert!(!with(keymap), "{keymap} was counted as an insert keymap");
        }
        // If the field is absent altogether (old script) the gate is closed, but the
        // payload is **not corrupt**: the line is still drawn.
        let line = dock_line(&dock_update(0, "", "ls", "", &[]));
        assert_eq!(line.status, DockStatus::Live);
        assert_eq!(line.buffer, "ls");
        assert!(!line.insert_keymap);
    }

    #[test]
    fn a_six_body_mirror_from_an_old_script_still_decodes() {
        // **A window running with an old script**: the seventh body
        // (`PREBUFFER`) is absent altogether. Its absence does not corrupt the payload,
        // `PREBUFFER` is counted as empty — `KEYMAP`'s precedent.
        let sequence = format!("\x1b]8133;u;2;;{};;;{}\x07", b64(b"ls"), b64(b"main"));
        let line = dock_line(sequence.as_bytes());
        assert_eq!(line.status, DockStatus::Live);
        assert_eq!(line.buffer, "ls");
        assert!(line.insert_keymap);
        assert_eq!(line.prebuffer, "");
    }

    #[test]
    fn the_seventh_body_carries_the_prebuffer_and_stays_out_of_the_line() {
        // `for i in 1 2` + Enter: ZLE takes the previous line into `PREBUFFER` and
        // `BUFFER` starts with the new line. `PREBUFFER` **always** ends with `\n` and
        // does not drop the mirror from `Live`. It does not enter the display space: the
        // caret, length and last ink come only from `PREDISPLAY ++ BUFFER ++ POSTDISPLAY`.
        let sequence = format!(
            "\x1b]8133;u;2;;{};;;{};{}\x07",
            b64(b"do"),
            b64(b"main"),
            b64(b"for i in 1 2\n")
        );
        let line = dock_line(sequence.as_bytes());
        assert_eq!(line.status, DockStatus::Live);
        assert_eq!(line.prebuffer, "for i in 1 2\n");
        assert_eq!(line.buffer, "do");
        assert_eq!(line.cursor, 2);
        assert_eq!(line.display_chars, 2);
        assert_eq!(line.last_ink, Some('o'));

        // A corrupt seventh body is under the same rule as the other text bodies: the
        // payload is corrupt, the line is on the grid.
        let broken = format!("\x1b]8133;u;0;;{};;;{};!!!!\x07", b64(b"ls"), b64(b"main"));
        assert_eq!(
            dock_events(broken.as_bytes()),
            vec![DockSnapshot::Unavailable(DockFault::Malformed)]
        );
    }

    #[test]
    fn a_broken_branch_never_drops_the_mirror() {
        // Both corruption forms of the branch must drop only the branch: `Unavailable`
        // means "I cannot show the input line" and would bring the grid into play — so
        // because of a truncated branch sequence the user would see what they typed on the
        // grid, not in the dock (found in review).
        for sequence in [
            &b"\x1b]8133;b\x07"[..], // no field at all
            b"\x1b]8133;b;!!!!\x07", // not in the base64 alphabet
            b"\x1b]8133;b;gA\x07",   // valid base64, invalid UTF-8
        ] {
            let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
            let mut scanner = Scanner::new();
            scanner.feed(&dock_update(2, "% ", "ls", "", &[]), |event| {
                log.apply_scan(event);
            });
            scanner.feed(sequence, |event| log.apply_scan(event));

            assert_eq!(
                log.dock.status,
                DockStatus::Live,
                "the sequence dropped the mirror: {}",
                String::from_utf8_lossy(sequence)
            );
            assert_eq!(log.dock.buffer, "ls");
            assert_eq!(log.context.branch, "");
        }
    }

    #[test]
    fn the_cwd_survives_a_finished_line() {
        // The context line is not tied to the mirror's lifetime: `line-finish` deletes the
        // text but the directory and branch stay until the next prompt.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut stream = b"\x1b]7;file:///tmp\x07".to_vec();
        stream.extend_from_slice(format!("\x1b]8133;b;{}\x07", b64(b"main")).as_bytes());
        stream.extend_from_slice(&dock_update(0, "", "ls", "", &[]));
        stream.extend_from_slice(b"\x1b]8133;e\x07");
        scanner.feed(&stream, |event| log.apply_scan(event));

        assert_eq!(log.dock.status, DockStatus::Idle);
        assert_eq!(log.dock.buffer, "");
        assert_eq!(log.context.cwd, "/tmp");
        assert_eq!(log.context.branch, "main");
    }

    /// The path of the shell script (`assets/shell/zsh/bateri.zsh`).
    ///
    /// The test runs it from its **source**, not from the bundle: `make bundle` checks
    /// the copy with `cmp`, so the gate for the two being identical is there.
    fn script_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/shell/zsh")
    }

    /// The bytes the script prints for the given ZLE state.
    ///
    /// **The encoder really is zsh.** What these tests hold is not `parse_dock`'s
    /// correctness — it has its own tests — but that the **two ends** of the wire speak
    /// the same format: the encoder is in the shell, the decoder here, and the two are
    /// written in separate languages.
    ///
    /// `zsh -f`: none of the user's startup files is read, so the result is independent
    /// of the plugins installed on the machine.
    ///
    /// **The values pass through the environment**, not embedded in the script: what is
    /// carried is exactly bytes like `;`, `ESC`, backslash and quote, and embedding them
    /// in a zsh string would turn the test into a test of quoting rules.
    ///
    /// If the script cannot run (no zsh) the test **fails**, it is not skipped: bt-core
    /// is *compiled* for the Linux target, its tests run on macOS and `/bin/zsh` is
    /// always there.
    fn script_output(
        cursor: usize,
        pre: &str,
        buffer: &str,
        post: &str,
        highlights: &[&str],
    ) -> Vec<u8> {
        script_output_after(cursor, "", pre, buffer, post, highlights)
    }

    /// [`script_output`], with `PREBUFFER` filled.
    fn script_output_after(
        cursor: usize,
        prebuffer: &str,
        pre: &str,
        buffer: &str,
        post: &str,
        highlights: &[&str],
    ) -> Vec<u8> {
        run_script(
            "source $ZDOTDIR/bateri.zsh
             PREDISPLAY=$T_PRE BUFFER=$T_BUF POSTDISPLAY=$T_POST CURSOR=$T_CURSOR
             region_highlight=( ${(f)T_HL} ) KEYMAP=$T_KEYMAP PREBUFFER=$T_PREBUF
             __bateri_dock_redraw",
            &[
                ("T_CURSOR", &cursor.to_string()),
                ("T_PRE", pre),
                ("T_BUF", buffer),
                ("T_POST", post),
                ("T_HL", &highlights.join("\n")),
                // `$KEYMAP` is a ZLE parameter and is empty outside a hook; the test sets it by
                // hand so that the wire's sixth body runs too.
                ("T_KEYMAP", "main"),
                // `$PREBUFFER` likewise; the seventh body.
                ("T_PREBUF", prebuffer),
            ],
        )
    }

    fn run_script(body: &str, env: &[(&str, &str)]) -> Vec<u8> {
        let mut command = std::process::Command::new("zsh");
        command
            .args(["-f", "-c", body])
            .env("ZDOTDIR", script_path());
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().expect("zsh did not run");
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "the script did not run cleanly: {:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    #[test]
    fn the_script_encodes_what_the_scanner_decodes() {
        // The bodies are base64 exactly for these bytes: a `;` would be a field, `ESC`
        // would end the sequence. Backslash is here too — the encoder's first draft read it
        // with the arithmetic `##` form and saw 32 instead of 92.
        let buffer = "echo 'a;b' \\ \u{1b}[0m çığır";
        let line = dock_line(&script_output(
            5,
            "❯ ",
            buffer,
            " --dry-run",
            &[
                "P0 2 fg=blue",
                "0 4 fg=green,bold memo=zsh-syntax-highlighting",
            ],
        ));

        // The wire is sound but the line is not the dock's: `ESC` is a control character,
        // the dock does not draw it and zsh prints `^[` on the grid
        // ([`DockStatus::Control`]). The text is still decoded in full — the claims
        // below test the wire itself.
        assert_eq!(line.status, DockStatus::Control);
        assert_eq!(line.predisplay, "❯ ");
        assert_eq!(line.buffer, buffer);
        assert_eq!(line.postdisplay, " --dry-run");
        // `$CURSOR` 5, `PREDISPLAY` two characters: 7 in the display space.
        assert_eq!(line.cursor, 7);
        assert_eq!(line.highlights.len(), 2);
        assert_eq!(line.highlights[0].start, 0);
        assert_eq!(line.highlights[0].end, 2);
        assert_eq!(line.highlights[1].start, 2);
        assert_eq!(line.highlights[1].end, 6);
        assert!(line.highlights[1].style.bold);
        // The sixth body passes through the wire too: the shell prints `$KEYMAP` and the
        // decoder turns it into the insert gate.
        assert!(line.insert_keymap, "the keymap body was lost on the wire");
    }

    #[test]
    fn the_script_sends_the_prebuffer_as_the_seventh_body() {
        // The `for` loop's second line: the shell prints `PREBUFFER`, the decoder keeps it
        // separate and the line is `Live` with a single-line `BUFFER`.
        let line = dock_line(&script_output_after(2, "for i in 1 2\n", "", "do", "", &[]));
        assert_eq!(line.status, DockStatus::Live);
        assert_eq!(line.prebuffer, "for i in 1 2\n");
        assert_eq!(line.buffer, "do");
        assert_eq!(line.cursor, 2);
        // An empty `PREBUFFER` (the ordinary single-line command) is a field too: an empty body.
        let line = dock_line(&script_output(0, "", "ls", "", &[]));
        assert_eq!(line.prebuffer, "");
        assert_eq!(line.status, DockStatus::Live);
    }

    #[test]
    fn the_script_encodes_every_padding_remainder() {
        // base64 grinds three bytes at a time; the three lengths with remainders 0, 1 and 2
        // are tested too. UTF-8 is multiple bytes per character, so "character count" and
        // "byte count" diverge here.
        for text in ["abc", "abcd", "abcde", "ç", "çi", "çığ", "😀"] {
            let line = dock_line(&script_output(0, "", text, "", &[]));
            assert_eq!(line.buffer, text, "metin: {text}");
        }
        // An empty display is valid too: the first mirror arriving as soon as the prompt is drawn is this.
        let line = dock_line(&script_output(0, "", "", "", &[]));
        assert_eq!(line.buffer, "");
        assert_eq!(line.status, DockStatus::Live);
    }

    #[test]
    fn the_script_closes_the_mirror_when_the_line_is_finished() {
        let bytes = run_script("source $ZDOTDIR/bateri.zsh; __bateri_dock_finish", &[]);
        assert_eq!(dock_events(&bytes), vec![DockSnapshot::End]);
    }

    #[test]
    fn a_line_too_long_to_mirror_is_refused_before_it_is_encoded() {
        // The shell-side gate: encoding runs per keystroke and its cost is linear in the
        // length, so encoding a payload the terminal will reject anyway is wasted time. The
        // result of the two ends **must** be the same (`DockFault::Overflow`), otherwise
        // which side the bound is held on would show up to the user as different behavior.
        let long = "x".repeat(4097);
        assert_eq!(
            dock_events(&script_output(0, "", &long, "", &[])),
            vec![DockSnapshot::Unavailable(DockFault::Overflow)]
        );

        // A line below the bound is in the mirror; the gate does not quietly narrow.
        let fits = "x".repeat(4096);
        assert_eq!(
            dock_line(&script_output(0, "", &fits, "", &[])).buffer,
            fits
        );

        // **`PREBUFFER` enters the sum too**: the earlier lines of a pasted loop are
        // part of the display and can exceed the bound together with `BUFFER`.
        let before = format!("{}\n", "x".repeat(4095));
        assert_eq!(
            dock_events(&script_output_after(0, &before, "", "ls", "", &[])),
            vec![DockSnapshot::Unavailable(DockFault::Overflow)]
        );

        // **The fourth body is subject to the gate too.** Syntax highlighting leaves one
        // record per token, so next to a short text `region_highlight` alone can exceed the
        // bound; if the gate measured only the text, the comment would claim more than it
        // really does.
        let many: Vec<String> = (0..200)
            .map(|at| format!("{at} {at} fg=green memo=zsh-syntax-highlighting"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(
            dock_events(&script_output(0, "", "ls", "", &many)),
            vec![DockSnapshot::Unavailable(DockFault::Overflow)]
        );
    }

    #[test]
    fn the_script_prints_a_cwd_the_scanner_decodes() {
        // The encoder is really zsh, the decoder is here: percent encoding is written in
        // two separate languages at the two ends and the bytes it carries are exactly the
        // ones that can break a URI (blank, `%`, `;`, multi-byte character).
        //
        // The directories are **really created**: assigning `PWD` by hand would stop this
        // from testing the shell's own value — zsh sets it itself at startup.
        let root = std::env::temp_dir().join(format!("bateri-cwd-{}", std::process::id()));
        let names = ["plain", "a b", "a%b", "a;b", "çığır", "😀"];
        for name in names {
            std::fs::create_dir_all(root.join(name)).expect("the directory could not be created");
        }

        for name in names {
            let path = root.join(name);
            let path = path.to_string_lossy().into_owned();
            let bytes = run_script(
                "source $ZDOTDIR/bateri.zsh; cd -q -- $T_DIR; __bateri_cwd",
                &[("T_DIR", &path)],
            );
            assert_eq!(
                cwd_events(&bytes),
                std::slice::from_ref(&path),
                "yol: {path}"
            );
        }

        // The root directory: the edge where the path is a single character.
        let bytes = run_script("source $ZDOTDIR/bateri.zsh; cd -q -- /; __bateri_cwd", &[]);
        assert_eq!(cwd_events(&bytes), ["/"]);

        std::fs::remove_dir_all(&root).expect("the temporary directory could not be deleted");
    }

    #[test]
    fn the_script_prints_the_branch_from_the_repository() {
        // While there is no repository the branch is empty; the separator drops with it
        // (`dock::render`). The temporary directory is **not a repository**, so this arm
        // witnesses the repository's absence, not its presence.
        let outside = std::env::temp_dir();
        let bytes = run_script(
            "source $ZDOTDIR/bateri.zsh; cd -q -- $T_DIR; __bateri_branch_print",
            &[("T_DIR", &outside.to_string_lossy())],
        );
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        scanner.feed(&bytes, |event| log.apply_scan(event));
        assert_eq!(log.context.branch, "");

        // Inside the repository the branch name arrives. Our own repository: if `git` is
        // absent the test is not skipped, the branch stays empty and the claim says so.
        let inside = script_path();
        let bytes = run_script(
            "source $ZDOTDIR/bateri.zsh; cd -q -- $T_DIR; __bateri_branch_print",
            &[("T_DIR", &inside.to_string_lossy())],
        );
        scanner.feed(&bytes, |event| log.apply_scan(event));
        assert!(
            !log.context.branch.is_empty(),
            "the branch stayed empty inside the repository: {:?}",
            log.context.branch
        );
    }

    #[test]
    fn the_script_reports_the_environment_after_the_branch() {
        // The variables as `activate`, conda and a `PATH` with node leave them;
        // `-f` keeps the user's files out. A `;` in a value would be a field of
        // its own without the encoding.
        let bin = std::env::temp_dir().join(format!("bateri-env-bin-{}", std::process::id()));
        std::fs::create_dir_all(&bin).expect("bin");
        let node = bin.join("node");
        std::fs::write(&node, "#!/bin/sh\n").expect("node");
        std::fs::set_permissions(&node, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let body = "source $ZDOTDIR/bateri.zsh; cd -q -- /; __bateri_branch_print; \
                    __bateri_branch_print; unset VIRTUAL_ENV; __bateri_branch_print";
        let bytes = run_script(
            body,
            &[
                ("PATH", &path),
                ("VIRTUAL_ENV", "/Users/me/a;b/.venv"),
                ("VIRTUAL_ENV_PROMPT", "(.venv) "),
                ("CONDA_PREFIX", "/Users/me/miniconda3"),
                ("CONDA_PROMPT_MODIFIER", "(base) "),
            ],
        );
        let mut scanner = Scanner::new();
        let mut reports = Vec::new();
        scanner.feed(&bytes, |event| {
            if let ScanEvent::Dock(DockEvent::Branch { environment, .. }) = event {
                reports.push(environment.clone());
            }
        });
        let _ = std::fs::remove_dir_all(&bin);
        let first = ShellEnvironment {
            virtual_env: "/Users/me/a;b/.venv".into(),
            virtual_env_prompt: "(.venv) ".into(),
            conda_prefix: "/Users/me/miniconda3".into(),
            conda_prompt: "(base) ".into(),
            node: node.to_string_lossy().into_owned(),
        };
        // The repeated prompt sends the same report from its saved encoding,
        // and a `deactivate` is seen at the next one.
        let deactivated = ShellEnvironment {
            virtual_env: String::new(),
            ..first.clone()
        };
        assert_eq!(reports, [first.clone(), first, deactivated]);
    }

    #[test]
    fn the_three_arms_do_not_touch_each_others_buffers() {
        // The mirror's wide bound must not loosen 133's narrow bound; 133's narrow bound
        // must not cut the mirror either. The directory arm's bound is a third budget too.
        // The proof that the buffers are separate.
        let mut scanner = Scanner::new();
        let mut marks = Vec::new();
        let mut lines = Vec::new();
        let mut paths = Vec::new();
        let mut stream = dock_update(2, "", "ls", "", &[]);
        stream.extend_from_slice(b"\x1b]133;B\x07");
        stream.extend_from_slice(b"\x1b]7;file:///tmp\x07");
        stream.extend_from_slice(&dock_update(3, "", "lsx", "", &[]));
        scanner.feed(&stream, |event| match event {
            ScanEvent::Mark(mark) => marks.push(mark),
            ScanEvent::Dock(DockEvent::Update(line)) => lines.push(line.buffer.clone()),
            ScanEvent::Dock(_) => {}
            ScanEvent::Cwd { path, .. } => paths.push(path.to_owned()),
            ScanEvent::PasteOn
            | ScanEvent::RemoteSetup(_)
            | ScanEvent::RemoteUp(_)
            | ScanEvent::RemoteMark(_)
            | ScanEvent::RemoteDock { .. }
            | ScanEvent::StatusQuery
            | ScanEvent::CellSizeQuery
            | ScanEvent::Status(_)
            | ScanEvent::Progress(_)
            | ScanEvent::Notify(_)
            | ScanEvent::Complete { .. } => {}
        });

        assert_eq!(marks, vec![Mark::PromptEnd]);
        assert_eq!(lines, vec!["ls".to_string(), "lsx".to_string()]);
        assert_eq!(paths, vec!["/tmp".to_string()]);
        assert_eq!(scanner.payload.capacity(), PAYLOAD_LIMIT);
        assert_eq!(scanner.dock.capacity(), DOCK_PAYLOAD_LIMIT);
        assert_eq!(scanner.cwd.capacity(), CWD_PAYLOAD_LIMIT);
    }

    #[test]
    fn a_dock_sequence_split_at_every_byte_survives() {
        let sequence = dock_update(1, "p", "ab", "c", &["0 1 fg=red"]);
        let expected = dock_line(&sequence);
        for at in 0..=sequence.len() {
            let (head, tail) = sequence.split_at(at);
            let seen = dock_events_of_chunks(&[head, tail]);
            assert_eq!(
                seen,
                vec![DockSnapshot::Update(expected.clone())],
                "split point {at}"
            );
        }
    }

    #[test]
    fn the_log_clears_the_mirror_when_it_cannot_be_drawn() {
        // Leaving stale text would mean the dock showing the previous command while the
        // grid is suppressed.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let staged = DockState {
            status: DockStatus::Live,
            buffer: "git status".to_string(),
            cursor: 10,
            ..DockState::default()
        };
        log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
        assert_eq!(log.dock.buffer, "git status");

        log.apply_scan(ScanEvent::Dock(DockEvent::Unavailable(DockFault::Overflow)));
        assert_eq!(
            log.dock.status,
            DockStatus::Unavailable(DockFault::Overflow)
        );
        assert_eq!(log.dock.buffer, "");
        assert_eq!(log.dock.cursor, 0);

        log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
        log.apply_scan(ScanEvent::Dock(DockEvent::End));
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert_eq!(log.dock.buffer, "");
    }

    #[test]
    fn the_grid_word_is_a_bodiless_8133_word() {
        assert_eq!(
            dock_events_of_chunks(&[b"\x1b]8133;g\x07"]),
            [DockSnapshot::Grid]
        );
        // Cut anywhere, and with a body a newer script might add.
        assert_eq!(
            dock_events_of_chunks(&[b"\x1b]81", b"33;g", b";future\x07"]),
            [DockSnapshot::Grid]
        );
    }

    /// A fish prompt as the script prints it: our `A`, the grid word, `B`.
    fn grid_prompt_events(log: &mut ShellLog, id: u32) {
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: Some(id),
            click_events: false,
        }));
        log.apply_scan(ScanEvent::Dock(DockEvent::Grid));
        log.apply_scan(ScanEvent::Mark(Mark::PromptEnd));
    }

    fn typed(text: &str) -> DockState {
        DockState {
            status: DockStatus::Live,
            buffer: text.to_owned(),
            cursor: text.chars().count(),
            display_chars: text.chars().count(),
            ..DockState::default()
        }
    }

    #[test]
    fn a_grid_line_is_published_as_the_mirror_while_its_prompt_is_open() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        // No prompt, no word: nothing to publish, and the mirror's gate is
        // the one in force.
        assert!(!log.publish_grid(&typed("ls"), &[], 1, 1));
        grid_prompt_events(&mut log, 1);
        let input = log.suppressed_input().expect("the prompt is open");
        assert!(input.grid && input.block == 1);
        assert!(
            !input.insert_keymap,
            "nothing can be typed through a grid line"
        );

        assert!(log.publish_grid(&typed("ls"), &[], 1, 3));
        assert_eq!(
            (log.dock.status, log.dock.buffer.as_str()),
            (DockStatus::Live, "ls")
        );
        assert_eq!(log.dock.answers, 3);
        // The same line again is not an answer to anything.
        assert!(!log.publish_grid(&typed("ls"), &[], 1, 4));
        assert_eq!(log.dock.answers, 3, "the stamp moved without the text");
        assert!(log.publish_grid(&typed("lsx"), &[], 1, 5));
        assert_eq!(log.dock.answers, 5);

        // `line-finish` hands the line to the grid: the held copy stays for the
        // hold, but nothing publishes over it and the word is gone.
        log.apply_scan(ScanEvent::Dock(DockEvent::End));
        assert!(!log.dock_grid && log.holding_end());
        assert!(!log.publish_grid(&typed("lsxy"), &[], 1, 6));
        assert_eq!(log.dock.buffer, "lsx");
        assert!(!log.suppressed_input().is_some_and(|input| input.grid));
    }

    #[test]
    fn a_line_read_for_an_earlier_block_is_not_published() {
        // The frame read block 1's line before the lock; by the time it publishes, the
        // reader thread has run the command and opened block 2 with its own `g`.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        grid_prompt_events(&mut log, 1);
        assert!(log.publish_grid(&typed("ls"), &[], 1, 1));
        for event in [
            ScanEvent::Dock(DockEvent::End),
            ScanEvent::Mark(Mark::CommandStart),
            ScanEvent::Mark(Mark::CommandEnd {
                exit: Some(0),
                id: Some(1),
            }),
        ] {
            log.apply_scan(event);
        }
        grid_prompt_events(&mut log, 2);
        assert!(log.dock_grid);
        assert!(
            !log.publish_grid(&typed("ls"), &[], 1, 2),
            "the old line was brought to the new prompt"
        );
        assert_eq!(log.dock.buffer, "");
        // The new prompt's own line is.
        assert!(log.publish_grid(&typed("pwd"), &[], 2, 2));
    }

    #[test]
    fn the_grid_word_lasts_one_prompt_and_not_a_remote_one() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        grid_prompt_events(&mut log, 1);
        assert!(log.dock_grid);
        // fish prints an identity-less `A` on every redraw, the script's word
        // comes after it in the prompt string: the `A` forgets, the word is back.
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: None,
            click_events: false,
        }));
        assert!(!log.dock_grid);
        log.apply_scan(ScanEvent::Dock(DockEvent::Grid));
        assert!(log.dock_grid);
        // A new prompt that never says it is not grid-sourced.
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        }));
        assert!(!log.dock_grid);

        // Behind ssh the only 8133 that can arrive is the far end's.
        log.apply_scan(ScanEvent::Mark(Mark::PromptEnd));
        log.apply_scan(ScanEvent::Mark(Mark::CommandStart));
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply_scan(ScanEvent::Dock(DockEvent::Grid));
        assert!(!log.dock_grid, "the remote shell's word was taken");
    }

    #[test]
    fn a_grid_prompt_owns_the_caret_before_its_first_line() {
        // Until the frame has read the line the mirror is `Idle`; the caret must
        // not go to the grid for that frame and come back.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        }));
        log.apply_scan(ScanEvent::Mark(Mark::PromptEnd));
        // Past the Dock→Grid hold, which would mask the raw answer.
        let later = Instant::now() + Duration::from_secs(1);
        assert_eq!(log.caret(later).home, CaretHome::Grid, "no word, no mirror");
        log.apply_scan(ScanEvent::Dock(DockEvent::Grid));
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert_eq!(log.caret(later).home, CaretHome::Dock);
    }

    #[test]
    fn a_published_grid_line_follows_the_mirrors_selection_rule() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        grid_prompt_events(&mut log, 1);
        assert!(log.publish_grid(&typed("git status"), &[], 1, 1));
        let word = DockPoint {
            index: 0,
            half: CellHalf::Left,
        };
        log.dock_selection = Some(DockSelection::new(
            SelectKind::Word,
            word,
            word,
            &log.dock.buffer,
            false,
        ));
        // The suggestion changing does not move the selected text.
        let mut next = typed("git status");
        next.postdisplay = " -s".to_owned();
        assert!(log.publish_grid(&next, &[], 1, 2));
        assert!(
            log.dock_selection.is_some(),
            "a new suggestion deleted the selection"
        );
        // The text changing does.
        next.buffer = "git statu".to_owned();
        assert!(log.publish_grid(&next, &[], 1, 3));
        assert_eq!(log.dock_selection, None);
    }

    #[test]
    fn the_click_announcement_is_a_field_of_the_prompts_mark() {
        let prompt = |click_events| Mark::PromptStart {
            id: None,
            click_events,
        };
        assert_eq!(marks(b"\x1b]133;A;click_events=1\x1b\\"), [prompt(true)]);
        // Beside our identity, in either order, and in a chunked stream.
        assert_eq!(
            marks(b"\x1b]133;A;bt_block=3;click_events=1\x07"),
            [Mark::PromptStart {
                id: Some(3),
                click_events: true
            }]
        );
        assert_eq!(
            marks_of_chunks(&[b"\x1b]133;A;click_ev", b"ents=1;bt_block=3\x07"]),
            [Mark::PromptStart {
                id: Some(3),
                click_events: true
            }]
        );
        // Anything else is not the announcement, and no other mark carries it.
        assert_eq!(marks(b"\x1b]133;A\x07"), [prompt(false)]);
        assert_eq!(marks(b"\x1b]133;A;click_events=0\x07"), [prompt(false)]);
        assert_eq!(marks(b"\x1b]133;A;click_events\x07"), [prompt(false)]);
        assert_eq!(marks(b"\x1b]133;B;click_events=1\x07"), [Mark::PromptEnd]);
        assert_eq!(
            marks(b"\x1b]133;C;click_events=1\x07"),
            [Mark::CommandStart]
        );
    }

    #[test]
    fn the_click_announcement_lasts_one_prompt_and_every_a_sets_it() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let prompt = |id, click_events| ScanEvent::Mark(Mark::PromptStart { id, click_events });
        // Our `A`, then fish's with the announcement: the last one of the prompt tells.
        log.apply_scan(prompt(Some(1), false));
        assert!(!log.click_events);
        log.apply_scan(prompt(None, true));
        assert!(log.click_events);
        // A redraw: fish's `A` again.
        log.apply_scan(prompt(None, true));
        assert!(log.click_events);
        // The next prompt of a shell that does not announce clicks.
        log.apply_scan(prompt(Some(2), false));
        assert!(!log.click_events);
    }

    /// The cells of a line "ab" (and the place after it) on line 2 of the grid.
    fn cells_of_ab() -> [GridPos; 3] {
        [
            GridPos { line: 2, col: 2 },
            GridPos { line: 2, col: 3 },
            GridPos { line: 2, col: 4 },
        ]
    }

    /// A fish prompt that announced clicks, with `ab` published and the caret at its end;
    /// a click before the character at `index` is staged.
    fn clicked_log(index: usize) -> ShellLog {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        }));
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: None,
            click_events: true,
        }));
        log.apply_scan(ScanEvent::Dock(DockEvent::Grid));
        log.apply_scan(ScanEvent::Mark(Mark::PromptEnd));
        assert!(log.publish_grid(&typed("ab"), &cells_of_ab(), 1, 1));
        let point = DockPoint {
            index,
            half: CellHalf::Left,
        };
        log.dock_selection = Some(DockSelection::new(
            SelectKind::Simple,
            point,
            point,
            &log.dock.buffer,
            false,
        ));
        log
    }

    #[test]
    fn a_click_in_a_grid_line_is_the_place_its_character_was_drawn() {
        // Before `a` and before `b`: their own cells; at the end: the place after `b`.
        for (index, place) in [(0, cells_of_ab()[0]), (1, cells_of_ab()[1])] {
            // The caret is at the end (2), so none of these is where it already is.
            assert_eq!(clicked_log(index).grid_click(), Some(place), "{index}");
        }
        // The caret already there: nothing to send.
        assert_eq!(clicked_log(2).grid_click(), None);
    }

    #[test]
    fn a_click_in_a_grid_line_goes_nowhere_it_cannot_be_trusted() {
        // The shell did not announce clicks at this prompt.
        let mut log = clicked_log(0);
        log.click_events = false;
        assert_eq!(log.grid_click(), None);
        // Not a click but a drag, a word or a line.
        let mut log = clicked_log(0);
        let point = |index| DockPoint {
            index,
            half: CellHalf::Left,
        };
        log.dock_selection = Some(DockSelection::new(
            SelectKind::Simple,
            point(0),
            point(1),
            &log.dock.buffer,
            false,
        ));
        assert_eq!(log.grid_click(), None, "a drag is a selection");
        log.dock_selection = Some(DockSelection::new(
            SelectKind::Word,
            point(0),
            point(0),
            &log.dock.buffer,
            false,
        ));
        assert_eq!(log.grid_click(), None, "a double click is a word");
        // Places that do not belong to the line on show.
        let mut log = clicked_log(0);
        log.dock_cells.pop();
        assert_eq!(log.grid_click(), None, "a place short of the line");
        // A line that has scrolled into the history cannot be addressed.
        let mut log = clicked_log(0);
        log.dock_cells[0].line = -1;
        assert_eq!(log.grid_click(), None);
        // The line was handed to the grid (`e`) or a new prompt began.
        let mut log = clicked_log(0);
        log.apply_scan(ScanEvent::Dock(DockEvent::End));
        assert_eq!(log.grid_click(), None, "the line is the grid's after Enter");
        assert!(log.dock_cells.is_empty());
        let mut log = clicked_log(0);
        log.apply_scan(ScanEvent::Mark(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        }));
        assert_eq!(log.grid_click(), None);
        assert!(log.dock_cells.is_empty());
    }

    #[test]
    fn the_places_follow_the_cells_when_the_text_does_not_change() {
        // A resize reflows the line: same characters, other cells. The dock's text is not
        // republished (no new answer), the places are.
        let mut log = clicked_log(0);
        assert_eq!(log.dock.answers, 1);
        let moved = [
            GridPos { line: 3, col: 5 },
            GridPos { line: 3, col: 6 },
            GridPos { line: 3, col: 7 },
        ];
        assert!(!log.publish_grid(&typed("ab"), &moved, 1, 2));
        assert_eq!(log.dock.answers, 1, "the stamp moved without the text");
        assert_eq!(log.grid_click(), Some(moved[0]));
    }

    #[test]
    fn a_grid_line_taller_than_the_screen_leaves_the_dock_until_it_fits() {
        // The line outgrew the screen: the grid shows it, so the dock keeps nothing of it
        // — no text, no places, no selection — and the caret is the grid's.
        let mut log = clicked_log(0);
        assert_eq!(log.caret(Instant::now()).home, CaretHome::Dock);
        assert!(log.release_grid(1));
        assert_eq!(log.dock.status, DockStatus::Unavailable(DockFault::Tall));
        assert_eq!(log.dock.buffer, "");
        assert!(log.dock_cells.is_empty());
        assert!(log.dock_selection.is_none());
        assert_eq!(log.caret(Instant::now()).home, CaretHome::Grid);
        // Every frame asks again while it is too tall; only the first one changes the dock.
        assert!(!log.release_grid(1));
        // Deleted back until it fits: the dock has the line again, and the caret.
        assert!(log.publish_grid(&typed("ab"), &cells_of_ab(), 1, 2));
        assert_eq!(log.dock.status, DockStatus::Live);
        assert_eq!(log.dock.buffer, "ab");
        assert_eq!(log.caret(Instant::now()).home, CaretHome::Dock);

        // Another block's line is not the open prompt's: the dock stays, the places go.
        let mut log = clicked_log(0);
        assert!(!log.release_grid(2));
        assert_eq!(log.dock.status, DockStatus::Live);
        assert!(log.dock_cells.is_empty());
    }

    /// fish prints its own identity-less marks beside ours; in the recorded
    /// order a redraw is: our `A`, fish's `A`, then the prompt string — our
    /// anchor, the grid word, our `B` — and fish's `B`. The word comes after
    /// fish's `A`, so it survives every redraw, and fish's `C` and `D` around a
    /// command (before ours) do not bring it back to life.
    #[test]
    fn fishs_own_marks_do_not_take_the_grid_word_back() {
        const PROMPT: &[u8] = b"\x1b]133;A;bt_block=1\x07\x1b[?2004h\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/1\x07 \x1b[90m \x1b[m\x1b]8133;g\x07\x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[2C";
        // A redraw (window resize, a job notice): no `A` of ours, fish's own
        // again, and the cached prompt string with the word in it.
        const REDRAW: &[u8] = b"\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/1\x07 \x1b[90m \x1b[m\x1b]8133;g\x07\x1b]133;B\x07\x1b]133;B\x1b\\";
        const COMMAND: &[u8] = b"ls\r\n\x1b]133;C;cmdline_url=ls\x1b\\\x1b]8;;\x07\x1b]133;C\x07\x1b]133;D;0\x1b\\\x1b]133;D;0;bt_block=1\x07";
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| {
                log.apply_scan(event);
            });
        };
        feed(&mut log, PROMPT);
        assert!(log.dock_grid && log.suppressed_input().is_some_and(|input| input.grid));
        assert!(log.click_events, "fish's `A` after ours announces clicks");
        feed(&mut log, b"\x1b]133;A;click_events=1\x1b\\");
        assert!(!log.dock_grid, "fish's own `A` should forget the word");
        feed(&mut log, REDRAW);
        assert!(log.dock_grid, "the word did not survive a redraw");
        assert!(
            log.click_events,
            "the announcement did not survive a redraw"
        );
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Input));
        assert_eq!(log.last_block(), Some(BlockKey::Local(1)));

        feed(&mut log, COMMAND);
        assert!(
            log.suppressed_input().is_none(),
            "the command's line is the grid's"
        );
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Finished));
    }

    #[test]
    fn a_new_buffer_clears_the_dock_selection_and_a_new_prompt_does_not() {
        // The selection's indices are `BUFFER`'s characters; when `BUFFER`
        // changes they would point at another text. The prompt being redrawn or a change
        // of suggestion does not move the selected text.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut staged = DockState {
            status: DockStatus::Live,
            predisplay: "% ".to_string(),
            buffer: "git status".to_string(),
            cursor: 12,
            ..DockState::default()
        };
        log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
        let word = DockPoint {
            index: 0,
            half: CellHalf::Left,
        };
        let select = |log: &mut ShellLog| {
            log.dock_selection = Some(DockSelection::new(
                SelectKind::Word,
                word,
                word,
                &log.dock.buffer,
                false,
            ));
        };
        select(&mut log);
        assert_eq!(log.dock_selection.and_then(|s| s.range()), Some((0, 3)));

        staged.predisplay = "%% ".to_string();
        staged.postdisplay = " -s".to_string();
        log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
        assert!(
            log.dock_selection.is_some(),
            "a prompt change deleted the selection"
        );

        staged.buffer = "git statu".to_string();
        log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
        assert_eq!(
            log.dock_selection, None,
            "a new BUFFER did not delete the selection"
        );

        for (name, event) in [
            ("End", DockEvent::End),
            ("Unavailable", DockEvent::Unavailable(DockFault::Overflow)),
        ] {
            log.apply_scan(ScanEvent::Dock(DockEvent::Update(&staged)));
            select(&mut log);
            log.apply_scan(ScanEvent::Dock(event));
            assert_eq!(
                log.dock_selection, None,
                "{name} did not delete the selection"
            );
        }
    }

    #[test]
    fn shift_arrows_step_the_moving_end_of_the_selection() {
        let range = |selection: DockSelection| selection.range;
        // If there is no selection it starts from the caret.
        let one = DockSelection::stepped(None, 2, true, "abcd", false);
        assert_eq!(range(one), (2, 3));
        let two = DockSelection::stepped(Some(one), 2, true, "abcd", false);
        assert_eq!(range(two), (2, 4));
        // It stays at the end of the line.
        assert_eq!(
            range(DockSelection::stepped(Some(two), 2, true, "abcd", false)),
            (2, 4)
        );
        let back = DockSelection::stepped(Some(two), 2, false, "abcd", false);
        assert_eq!(range(back), (2, 3));
        // A selection that descends to empty does not lose its end: the next step is from there.
        let empty = DockSelection::stepped(Some(back), 2, false, "abcd", false);
        assert_eq!((empty.range(), range(empty)), (None, (2, 2)));
        assert_eq!(
            range(DockSelection::stepped(Some(empty), 0, false, "abcd", false)),
            (1, 2)
        );

        // If the head is to the left of the anchor the moving end is the range's start (a
        // mouse selection dragged left).
        let point = |index| DockPoint {
            index,
            half: CellHalf::Left,
        };
        let leftward = DockSelection::new(SelectKind::Simple, point(3), point(1), "abcd", false);
        assert_eq!(
            range(DockSelection::stepped(
                Some(leftward),
                0,
                false,
                "abcd",
                false
            )),
            (0, 3)
        );
        assert_eq!(
            range(DockSelection::stepped(
                Some(leftward),
                0,
                true,
                "abcd",
                false
            )),
            (2, 3)
        );

        // A word selection grows with a letter step, its end is the moving one.
        let word = DockSelection::new(SelectKind::Word, point(1), point(1), "ab cd", false);
        assert_eq!(range(word), (0, 2));
        assert_eq!(
            range(DockSelection::stepped(Some(word), 0, true, "ab cd", false)),
            (0, 3)
        );

        // The combining mark does not separate from its base: `é` = `e` + U+0301.
        let text = "e\u{301}x";
        assert_eq!(
            range(DockSelection::stepped(None, 0, true, text, false)),
            (0, 2)
        );
        assert_eq!(
            range(DockSelection::stepped(None, 3, false, text, false)),
            (2, 3)
        );
        assert_eq!(
            range(DockSelection::stepped(None, 2, false, text, false)),
            (0, 2)
        );
    }

    #[test]
    fn shift_arrows_step_over_a_cluster_whole() {
        // In `a🇹🇷b`, ⇧← takes the flag whole from the end, ⇧→ takes the flag
        // after `a` from the start. In the closed reading the step is a code point.
        let range = |selection: DockSelection| selection.range;
        let text = "a🇹🇷b";
        let back = DockSelection::stepped(None, 3, false, text, true);
        assert_eq!(range(back), (1, 3));
        // The caret is between two RIs: both directions take the flag whole.
        assert_eq!(
            range(DockSelection::stepped(None, 2, false, text, true)),
            (1, 3)
        );
        assert_eq!(
            range(DockSelection::stepped(None, 2, true, text, true)),
            (1, 3)
        );
        let forward = DockSelection::stepped(None, 1, true, text, true);
        assert_eq!(range(forward), (1, 3));
        assert_eq!(
            range(DockSelection::stepped(Some(forward), 1, true, text, true)),
            (1, 4)
        );
        assert_eq!(
            range(DockSelection::stepped(None, 3, false, text, false)),
            (2, 3)
        );
    }

    #[test]
    fn the_edit_capability_lives_for_one_prompt() {
        // `w` is the editing gate's fourth condition: it has no payload,
        // does not touch the mirror's state and goes with the prompt's lifetime —
        // `line-finish` (`e`) and the start of the prompt (`A`) both delete it.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let mut stream = dock_update(0, "", "ls", "", &[]);
        stream.extend_from_slice(b"\x1b]8133;w\x07");
        scanner.feed(&stream, |event| log.apply_scan(event));
        assert!(log.dock_editable, "w did not set the capability");
        assert_eq!(log.dock.status, DockStatus::Live, "w moved the mirror");
        assert_eq!(log.dock.buffer, "ls");

        // Not every keystroke of the mirror deletes the capability: the scanner's
        // `clone_from` only refreshes the mirror.
        scanner.feed(&dock_update(0, "", "ls -l", "", &[]), |event| {
            log.apply_scan(event)
        });
        assert!(log.dock_editable, "the mirror deleted the capability");

        scanner.feed(b"\x1b]8133;e\x07", |event| log.apply_scan(event));
        assert!(
            !log.dock_editable,
            "line-finish did not delete the capability"
        );

        scanner.feed(b"\x1b]8133;w\x07", |event| log.apply_scan(event));
        assert!(log.dock_editable);
        scanner.feed(b"\x1b]133;A;bt_block=3\x07", |event| log.apply_scan(event));
        assert!(
            !log.dock_editable,
            "the start of the prompt did not delete the capability"
        );
    }

    #[test]
    fn the_script_arms_the_widget_before_it_announces_it() {
        // The script's `line-init` hook: binding to three keymaps, then `w`. It runs
        // without ZLE (`zsh -f -c`), so what is tested is the two ends of the wire
        // speaking the same letter; the binding in a real ZLE is seen by `session.rs`'s
        // end-to-end tests.
        let bytes = run_script(
            "source $ZDOTDIR/bateri.zsh
             zmodload zsh/zle
             __bateri_dock_arm
             for map in main emacs viins; do bindkey -M $map $'\\e[8133~'; done",
            &[],
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.starts_with("\x1b]8133;w\x07"),
            "the capability was not printed: {text:?}"
        );
        assert_eq!(
            text.matches("__bateri_dock_edit").count(),
            3,
            "the widget was not bound to three keymaps: {text:?}"
        );
        assert_eq!(dock_events(&bytes[..9]), vec![DockSnapshot::Editable]);
    }

    #[test]
    fn the_mirror_reuses_its_buffers() {
        // The criterion: no per-keystroke allocation in steady state. The capacity not
        // growing in the second round is the observable face of this.
        let mut scanner = Scanner::new();
        let long = "x".repeat(200);
        let sequence = dock_update(0, "", &long, "", &[]);
        scanner.feed(&sequence, |_| {});
        let capacity = scanner.line.buffer.capacity();
        for _ in 0..10 {
            scanner.feed(&sequence, |_| {});
        }
        assert_eq!(scanner.line.buffer.capacity(), capacity);
    }

    #[test]
    fn the_capacity_follows_the_scrollback() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR * 4);
        for id in 1..=(BLOCK_LOG_FLOOR as u32 * 4) {
            run_block(&mut log, id, Some(0));
        }
        // If it had been the floor this block would have long since dropped.
        assert_eq!(exit_of(&log, BLOCK_LOG_FLOOR as u32 + 1), Some(Some(0)));
    }

    /// The counter's four tiers; **both sides** of the boundaries are tested.
    ///
    /// Writing a `<` instead of `<=` at a tier boundary would be a defect with no
    /// symptom: a counter that writes `10.0s` instead of `10s` is not wrong, just
    /// outside the design — and no compiler sees it.
    #[test]
    fn the_counter_reads_its_four_tiers() {
        let text = |ms| {
            Counter::new(Duration::from_millis(ms), Precision::Tenths)
                .as_str()
                .to_owned()
        };

        // **The decimal in a finished value, across the whole seconds tier.** From just
        // above the threshold to just below a minute: the boundary is **not** ten seconds
        // (user decision) — a frozen value pays nothing for the decimal and the "real
        // number" question holds after ten seconds too.
        assert_eq!(text(1_000), "1.0s");
        assert_eq!(text(1_449), "1.4s");
        assert_eq!(text(9_999), "9.9s");
        assert_eq!(text(10_000), "10.0s");
        assert_eq!(text(45_300), "45.3s");
        assert_eq!(text(59_999), "59.9s");
        // Truncation, not rounding: 1.49 seconds is "1.4s", not "1.5s". The counter
        // should be honest backwards, not forwards.
        assert_eq!(text(1_499), "1.4s");

        // From the minute the decimal drops: `1m 05.3s` is both long and unreadable, what
        // is sought there is the rough magnitude. The seconds are two digits, otherwise
        // "1m 5s" and "1m 50s" get confused.
        assert_eq!(text(60_000), "1m 00s");
        assert_eq!(text(65_000), "1m 05s");
        assert_eq!(text(3_599_999), "59m 59s");

        // Saat.
        assert_eq!(text(3_600_000), "1h 00m");
        assert_eq!(text(3_720_000), "1h 02m");
    }

    /// **A running counter shows no decimal**, a finished one does.
    ///
    /// The reason for the distinction is both reading and battery: every change of a
    /// running counter requests a frame, so tenths would be **ten frames per second**.
    /// If the distinction is removed this goes red and the clock would quietly climb
    /// to 10 Hz.
    ///
    /// Tested at both ends, because the decimal now extends up to the minute: a
    /// running `45s` and a finished `45.3s` are born from the same duration.
    #[test]
    fn a_running_counter_costs_one_frame_a_second() {
        let elapsed = Duration::from_millis(3_400);
        assert_eq!(
            Counter::new(elapsed, Precision::Whole).as_str(),
            "3s",
            "the running counter shows a decimal"
        );
        assert_eq!(Counter::new(elapsed, Precision::Tenths).as_str(), "3.4s");

        // Above the old ceiling of tenths (10 s): a running one is still whole seconds.
        let long = Duration::from_millis(45_300);
        assert_eq!(
            Counter::new(long, Precision::Whole).as_str(),
            "45s",
            "the running counter must stay whole seconds after ten seconds too"
        );
        assert_eq!(Counter::new(long, Precision::Tenths).as_str(), "45.3s");

        // The tick is set to the whole second: at 3.4 seconds 600 ms remain.
        assert_eq!(next_tick(elapsed), Duration::from_millis(600));
        // On the whole second not zero but **one** second: a zero-duration clock would
        // put the callback in a loop.
        assert_eq!(next_tick(Duration::from_secs(3)), Duration::from_secs(1));
        // Below the threshold the next change is the counter's **appearance**.
        assert_eq!(
            next_tick(Duration::from_millis(200)),
            Duration::from_millis(800)
        );
    }

    /// In the hour tier the tick is **once a minute**, not once a second.
    ///
    /// The text (`1h 07m`) changes once a minute; waking every second would have an
    /// hour draw 3540 **identical** frames and we would be the first to violate the
    /// "content must genuinely change" condition we wrote into the module header
    /// (found in review).
    #[test]
    fn the_hour_tier_ticks_once_a_minute() {
        // 1 hour 7 minutes 20 seconds: 40 seconds to the next minute.
        let elapsed = Duration::from_secs(3600 + 7 * 60 + 20);
        assert_eq!(Counter::new(elapsed, Precision::Whole).as_str(), "1h 07m");
        assert_eq!(next_tick(elapsed), Duration::from_secs(40));

        // On the whole minute not zero but **one minute**: a zero-duration clock would put
        // the callback in a loop.
        assert_eq!(
            next_tick(Duration::from_secs(3600)),
            Duration::from_secs(60)
        );

        // Below the boundary it is still once a second: `59m 59s` changes every second.
        assert_eq!(next_tick(Duration::from_secs(3599)), Duration::from_secs(1));
    }

    /// The seconds tier ends at the hour, where [`counter_period`] changes, and the minutes tier
    /// is the last.
    #[test]
    fn the_period_changes_once_at_the_hour() {
        let secs = Duration::from_secs;
        assert_eq!(counter_period(Duration::from_millis(3_599_999)), secs(1));
        assert_eq!(counter_period(secs(3600)), secs(60));
        assert_eq!(counter_period(secs(7200)), secs(60));
    }

    /// A lost `D` is not written to the **next** block.
    ///
    /// If the clock were consumed only at `D`, after an OSC cut halfway a stale
    /// `Instant` would stay standing and the next block's `D` would consume it: an
    /// instant command would look like it took minutes (found in review). `A`
    /// is the second reset point.
    #[test]
    fn a_lost_command_end_does_not_charge_the_next_block() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        // The 1st block is running but its `D` never arrives.
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert!(log.local.running_since.is_some());

        // Block 2's prompt: the clock must be reset here.
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        assert!(
            log.local.running_since.is_none(),
            "`A` should have cleared the stale clock"
        );

        // Block 2 closes without seeing `C` (the shell prints `D` anyway).
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(2),
        });
        assert_eq!(
            log.duration(BlockKey::Local(2), RunningBlocks::default()),
            Some(Duration::ZERO),
            "a lost `D` wrote a duration to the next block"
        );
    }

    /// **A second OSC 133 source does not steal the clock.**
    ///
    /// If iTerm2's integration is installed in the user's shell
    /// (`~/.iterm2_shell_integration.zsh`) every command produces **two** `C`s and
    /// **two** `D`s; its own is identity-less, ours carries `bt_block=`. The sequence
    /// was measured on a real machine and is exactly this.
    ///
    /// The identity-less `D` used to consume the clock: ours found it empty, the
    /// duration was written as **zero** and the counter stayed below the threshold and
    /// was never drawn. That was the defect the user saw and no test could see it,
    /// because all of them assumed a single-source stream.
    #[test]
    fn a_foreign_integration_does_not_steal_the_clock() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        // Two `C`s: foreign + ours. The first must win.
        log.apply(Mark::CommandStart);
        log.apply(Mark::CommandStart);
        std::thread::sleep(Duration::from_millis(60));
        // Two `D`s: first the foreign identity-less one, then ours.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: None,
        });
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });

        let measured = log
            .duration(BlockKey::Local(1), RunningBlocks::default())
            .expect("a finished block must have a duration");
        assert!(
            measured >= Duration::from_millis(50),
            "a foreign `D` stole the clock, the duration fell to zero: {measured:?}"
        );
    }

    /// **A stream recorded from a real fish** (4.9.3, the wrapper loaded, the default prompt, a
    /// git repository on the branch `main`, the dock decision left to the default so the branch
    /// is printed), replayed through the scanner.
    ///
    /// fish prints its own OSC 133 beside ours, without an identity — `A` with
    /// `click_events`, `B`, `C` with the command line, `D` — and its own OSC 7 with the host's
    /// name, and the ledger has to come out as if only ours were there. The record keeps fish's
    /// order: its `C` and `D` come BEFORE ours, its `A` and `B` after, so a command ends once for
    /// the clock and once for the book. Each command's chunk is split at its `D` with a pause, so
    /// the duration is a real one and neither of fish's marks may take it.
    #[test]
    fn a_recorded_fish_stream_opens_and_closes_every_block() {
        const FIRST_PROMPT: &[u8] = b"\r\x1b]7;file://mymac/home/user\x07\x1b]133;A;bt_block=1\x07\x1b]7;file:///home/user\x07\x1b]8133;b;\x07\x1b]0;~\x1b\\\x1b[m\x1b]11;?\x1b\\\x1b[6n\x1b[0c\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/1\x07\x1b[92muser\x1b[m@\x1b[mmymac\x1b[m \x1b[32m~\x1b[m\x1b[m> \x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[23C";
        const CD_INTO_A_REPOSITORY: &[u8] = b"cd \r\x1b[26C\x1b[?2004l\x1b[?2031l\x1b[>4;0m\x1b>proj\r\x1b[30C\x1b[7Dcd \x1b[36mproj\x1b[39m\r\x1b[30C\r\n\x1b[m\x1b]133;C;cmdline_url=cd%20proj\x1b\\\x1b]8;;\x07\x1b]133;C\x07\x1b]0;cd proj ~\x1b\\\x1b[m\r\x1b]7;file://mymac/home/user/proj\x07\x1b]133;D;0\x1b\\\x1b]133;D;0;bt_block=1\x07\x1b[?25h\x1b[2m\xe2\x8f\x8e\x1b[m                                                                               \r\xe2\x8f\x8e \r\x1b[K\x1b]133;A;bt_block=2\x07\x1b]7;file:///home/user/proj\x07\x1b]8133;b;bWFpbg==\x07\x1b]7;file://mymac/home/user/proj\x07\x1b]0;~/proj\x1b\\\x1b[m\x1b]11;?\x1b\\\x1b[6n\x1b[0c\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/2\x07\x1b[92muser\x1b[m@\x1b[mmymac\x1b[m \x1b[32m~/proj\x1b[m (main)\x1b[m> \x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[35C";
        const A_FAILING_COMMAND: &[u8] = b"sleep \r\x1b[41C0.3;\r\x1b[45C \r\x1b[46C\x1b[?2004l\x1b[?2031l\x1b[>4;0m\x1b>false\r\x1b[51C\x1b[16Dsleep \x1b[36m0.3\x1b[32m;\x1b[39m false\r\x1b[51C\r\n\x1b[m\x1b]133;C;cmdline_url=sleep%200.3%3B%20false\x1b\\\x1b]8;;\x07\x1b]133;C\x07\x1b]0;sleep 0.3; false ~/proj\x1b\\\x1b[m\r\x1b]133;D;1\x1b\\\x1b]133;D;1;bt_block=2\x07\x1b[?25h\x1b[2m\xe2\x8f\x8e\x1b[m                                                                               \r\xe2\x8f\x8e \r\x1b[K\x1b]133;A;bt_block=3\x07\x1b]7;file:///home/user/proj\x07\x1b]8133;b;bWFpbg==\x07\x1b]7;file://mymac/home/user/proj\x07\x1b]0;~/proj\x1b\\\x1b[m\x1b]11;?\x1b\\\x1b[6n\x1b[0c\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/3\x07\x1b[92muser\x1b[m@\x1b[mmymac\x1b[m \x1b[32m~/proj\x1b[m (main)\x1b[m \x1b[m\x1b[31m[\x1b[31;1m1\x1b[m\x1b[31m]\x1b[m\x1b[m> \x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[39C";
        const AN_EMPTY_ENTER: &[u8] = b"\x1b[?2004l\x1b[?2031l\x1b[>4;0m\x1b>\r\n\x1b[m\x1b[2m\xe2\x8f\x8e\x1b[m                                                                               \r\xe2\x8f\x8e \r\x1b[K\x1b]133;A;bt_block=4\x07\x1b]7;file:///home/user/proj\x07\x1b]8133;b;bWFpbg==\x07\x1b]7;file://mymac/home/user/proj\x07\x1b]0;~/proj\x1b\\\x1b[m\x1b]11;?\x1b\\\x1b[6n\x1b[0c\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/4\x07\x1b[92muser\x1b[m@\x1b[mmymac\x1b[m \x1b[32m~/proj\x1b[m (main)\x1b[m \x1b[m\x1b[31m[\x1b[31m1\x1b[m\x1b[31m]\x1b[m\x1b[m> \x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[39C";
        const A_SUCCEEDING_COMMAND: &[u8] = b"\x1b[?2004l\x1b[?2031l\x1b[>4;0m\x1b>true\r\x1b[43C\r\n\x1b[m\x1b]133;C;cmdline_url=true\x1b\\\x1b]8;;\x07\x1b]133;C\x07\x1b]0;true ~/proj\x1b\\\x1b[m\r\x1b]133;D;0\x1b\\\x1b]133;D;0;bt_block=4\x07\x1b[?25h\x1b[2m\xe2\x8f\x8e\x1b[m                                                                               \r\xe2\x8f\x8e \r\x1b[K\x1b]133;A;bt_block=5\x07\x1b]7;file:///home/user/proj\x07\x1b]8133;b;bWFpbg==\x07\x1b]7;file://mymac/home/user/proj\x07\x1b]0;~/proj\x1b\\\x1b[m\x1b]11;?\x1b\\\x1b[6n\x1b[0c\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=\x1b]133;A;click_events=1\x1b\\\x1b]8;;bateri://block/5\x07\x1b[92muser\x1b[m@\x1b[mmymac\x1b[m \x1b[32m~/proj\x1b[m (main)\x1b[m> \x1b]133;B\x07\x1b]133;B\x1b\\\x1b[K\r\x1b[35C";
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        // The host's name in fish's OSC 7 is the machine's: supplied, it is local.
        let mut scanner = Scanner::new().hostname(Some("mymac".to_owned()));
        let mut feed = |log: &mut ShellLog, bytes: &[u8]| {
            scanner.feed(bytes, |event| {
                log.apply_scan(event);
            });
        };
        let ran = |feed: &mut dyn FnMut(&mut ShellLog, &[u8]), log: &mut ShellLog, chunk: &[u8]| {
            let at = chunk
                .windows(8)
                .position(|window| window == b"\x1b]133;D;")
                .expect("a command's D");
            feed(log, &chunk[..at]);
            std::thread::sleep(Duration::from_millis(60));
            feed(log, &chunk[at..]);
        };
        let running = RunningBlocks::default();

        feed(&mut log, FIRST_PROMPT);
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Input));
        assert_eq!(log.context.cwd, "/home/user");
        assert_eq!(log.context.branch, "");
        assert!(
            log.context.remote.is_none(),
            "fish's own OSC 7 made a remote slot"
        );

        // `cd proj` is block 1; its prompt is block 2, in the repository.
        ran(&mut feed, &mut log, CD_INTO_A_REPOSITORY);
        assert_eq!(log.context.cwd, "/home/user/proj");
        assert_eq!(log.context.branch, "main");
        assert_eq!(
            log.stripe(BlockKey::Local(1), running),
            Some(Stripe::Success)
        );
        assert!(
            log.duration(BlockKey::Local(1), running)
                .is_some_and(|measured| measured >= Duration::from_millis(50)),
            "a mark of fish's own took the clock: {:?}",
            log.duration(BlockKey::Local(1), running)
        );

        ran(&mut feed, &mut log, A_FAILING_COMMAND);
        assert_eq!(log.stripe(BlockKey::Local(2), running), Some(Stripe::Error));
        assert!(
            log.duration(BlockKey::Local(2), running)
                .is_some_and(|measured| measured >= Duration::from_millis(50))
        );
        assert_eq!(log.local.state.map(|s| s.phase), Some(ShellPhase::Input));

        // Enter on an empty line: a new prompt, a new block, no command in between.
        feed(&mut log, AN_EMPTY_ENTER);
        assert_eq!(log.last_block(), Some(BlockKey::Local(4)));
        assert_eq!(log.stripe(BlockKey::Local(3), running), None);

        ran(&mut feed, &mut log, A_SUCCEEDING_COMMAND);
        assert_eq!(
            log.stripe(BlockKey::Local(4), running),
            Some(Stripe::Success)
        );
        assert_eq!(log.last_block(), Some(BlockKey::Local(5)));
        assert_eq!(log.ends, Ends { ok: 2, failed: 1 });
    }

    /// What the past of a terminal shown again ends — commands' `D`s, a program's `done` and
    /// `error` — is taken as seen in the very turn that counts it: a reader of the results
    /// between two of its events (the tab, on the main thread, while the past is scanned) never
    /// sees an end. They are counted all the same, and what ends after the past is news.
    #[test]
    fn the_past_ends_nothing_a_reader_can_see_even_between_its_events() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let mut scanner = Scanner::new();
        let past: &[u8] = b"\x1b]133;A;bt_block=1\x07$ a\x1b]133;C\x07\r\n\
            \x1b]133;D;0;bt_block=1\x07\x1b]133;A;bt_block=2\x07$ b\x1b]133;C\x07\r\n\
            \x1b]133;D;1;bt_block=2\x07\x1b]7501;state=done\x1b\\\
            \x1b]7501;state=error:id=build\x1b\\";
        let mut events = 0;
        scanner.feed(past, |event| {
            log.apply_past_scan(event, 0);
            events += 1;
            assert_eq!(
                log.results(),
                Ends::default(),
                "after the past's event {events}"
            );
        });
        assert!(events >= 8, "every mark and report was an event: {events}");
        assert_eq!(
            log.ended(),
            Ends { ok: 2, failed: 2 },
            "the past's ends are counted, as state"
        );
        scanner.feed(
            b"\x1b]133;A;bt_block=3\x07$ c\x1b]133;C\x07\r\n\x1b]133;D;0;bt_block=3\x07",
            |event| {
                log.apply_scan_answering(event, 0);
            },
        );
        assert_eq!(
            log.results(),
            Ends { ok: 1, failed: 0 },
            "a live end is news"
        );
    }

    /// The buffer's ceiling takes the longest representable text.
    ///
    /// [`Counter::CAPACITY`] is a derivation, not a guess: the duration is `u32`
    /// milliseconds, that is at most ~1193 hours. If the ceiling is reduced,
    /// `Counter::new`'s `debug_assert` blows up here — in a release build the text
    /// would be silently truncated.
    #[test]
    fn the_longest_counter_fits_the_buffer() {
        let longest = Counter::new(
            Duration::from_millis(u64::from(u32::MAX)),
            Precision::Tenths,
        );
        assert_eq!(longest.as_str(), "1193h 02m");
        assert!(
            longest.as_str().len() <= Counter::CAPACITY,
            "the counter buffer does not take the longest text: {}",
            longest.as_str()
        );
    }

    /// A block whose `D` arrives without `C` records a **zero** duration, not a
    /// made-up one.
    ///
    /// The path is real: a `D` arriving after an identity-less `A`, or a shell that
    /// prints half the integration. Zero stays below the threshold, so the counter is
    /// not drawn — the duration arm of the "the unknown is not drawn" rule.
    #[test]
    fn a_command_that_never_started_records_no_time() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });

        let duration = log
            .duration(BlockKey::Local(1), RunningBlocks::default())
            .expect("a finished block must have a duration");
        assert_eq!(duration, Duration::ZERO);
        assert!(
            duration < COUNTER_FLOOR,
            "a zero duration must not pass the threshold"
        );
    }

    /// The clock is **consumed** at `D`: between two commands there is no running
    /// command.
    ///
    /// If it were a read instead of `take`, in the `Finished` phase (which contains a
    /// `git` fork) a finished command would still look like it was counting and
    /// the clock would never stop.
    #[test]
    fn the_clock_is_spent_when_the_command_ends() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert!(
            log.local.running_since.is_some(),
            "`C` should have planted the clock"
        );

        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert!(
            log.local.running_since.is_none(),
            "`D` should have consumed the clock"
        );
    }

    /// [`title_of`] in one line, with nothing known of the place it runs in.
    fn plain(
        osc: Option<&str>,
        cwd: Option<&str>,
        home: Option<&Path>,
        remote: Option<&str>,
    ) -> String {
        title_of(osc, cwd, home, remote, Here::default()).whole()
    }

    #[test]
    fn a_shells_stock_title_gives_way_to_its_name_and_folder() {
        let home = Path::new("/Users/someone");
        let here = Here {
            shell: Some("zsh"),
            server_shell: None,
            server_prompt: false,
            before_remote: None,
        };
        let at = |osc, cwd| title_of(osc, cwd, Some(home), None, here);
        let stock = at(Some("someone@MacBookPro:~/Projects/bateri-term"), None);
        assert_eq!(stock.who, "zsh", "the header's part");
        assert_eq!(stock.place.as_deref(), Some("bateri-term"));
        assert_eq!(stock.whole(), "zsh bateri-term");
        assert_eq!(stock.place_len(), " bateri-term".len());
        // Debian's bash has a space after the colon; home is `~`.
        assert_eq!(at(Some("someone@MacBookPro: ~"), None).whole(), "zsh ~");
        // No title at all reads the same, from the working directory.
        assert_eq!(at(None, Some("/Users/someone/proj")).whole(), "zsh proj");
        assert_eq!(at(None, Some("/Users/someone")).whole(), "zsh ~");
        assert_eq!(at(None, None).whole(), "zsh");
        // A program's title and a command's name stay, whole, with no place.
        for own in ["vim - notes.txt", "cargo build", "target/release/textpen"] {
            let title = at(Some(own), Some("/tmp"));
            assert_eq!((title.who.as_str(), title.place), (own, None));
        }
        // While a command runs there is no shell's name to say: the folder alone.
        let running = Here {
            shell: None,
            ..here
        };
        assert_eq!(
            title_of(
                Some("someone@MacBookPro:~/proj"),
                None,
                Some(home),
                None,
                running
            )
            .whole(),
            "proj"
        );
    }

    #[test]
    fn a_program_in_front_opens_a_command_only_where_none_is_known() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert_eq!(
            log.running_command(),
            None,
            "no marks: nothing runs, as far as they say"
        );
        assert!(log.program_in_front(Some("/work/api")));
        let command = log.running_command().expect("a command runs");
        assert_eq!(log.context.cwd, "/work/api");
        // Told again, or told with marks that already say it: no new command, no other place.
        assert!(!log.program_in_front(Some("/elsewhere")));
        assert_eq!(log.running_command(), Some(command));
        assert_eq!(log.context.cwd, "/work/api");
        // The program ends: the shell's marks close it, and the next prompt is a prompt.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(7),
        });
        log.apply(Mark::PromptStart {
            id: Some(8),
            click_events: false,
        });
        assert_eq!(log.running_command(), None);
        assert!(log.at_prompt());
        // A command the marks opened is not opened twice.
        log.apply(Mark::CommandStart);
        assert!(!log.program_in_front(None));
    }

    #[test]
    fn a_stock_title_names_no_other_computer_without_a_remote_session() {
        let prompt = Here {
            shell: Some("zsh"),
            ..Here::default()
        };
        // This computer under the name it had on another network: the same pane, at its prompt.
        let renamed = title_of(Some("me@MacBookPro:~/work/api"), None, None, None, prompt);
        assert_eq!(renamed.whole(), "zsh api");
        assert_eq!(renamed.server, None, "no dot on a tab of this computer");
        // While a command runs: the folder alone, and still no other computer.
        let running = title_of(
            Some("me@MacBookPro:~/work/api"),
            None,
            None,
            None,
            Here::default(),
        );
        assert_eq!((running.whole().as_str(), running.server), ("api", None));
        // A server's title left behind when its session ended: the shell knows where it is.
        let left = title_of(
            Some("deploy@web-01:/var/www"),
            Some("/Users/me/work/api"),
            None,
            None,
            prompt,
        );
        assert_eq!(left.whole(), "zsh api");
    }

    #[test]
    fn a_stock_title_of_a_remote_session_says_that_computer() {
        let here = Here {
            shell: None,
            server_shell: Some("zsh"),
            server_prompt: false,
            before_remote: None,
        };
        let title = title_of(
            Some("me@proAlfred:~/work/api"),
            Some("/tmp"),
            None,
            Some("proAlfred"),
            here,
        );
        assert_eq!(title.who, "zsh");
        assert_eq!(title.place.as_deref(), Some("proAlfred · api"));
        assert_eq!(title.server.as_deref(), Some("proAlfred"));
        assert_eq!(title.group_seed(), "proAlfred");
        assert_eq!(
            title_of(Some("me@proAlfred:~"), None, None, Some("proAlfred"), here).whole(),
            "zsh proAlfred"
        );
        // A remote session says its target's name, and the folder its shell says.
        let remote = title_of(
            Some("deploy@web-01: /var/www/app"),
            None,
            None,
            Some("prod"),
            here,
        );
        assert_eq!(remote.whole(), "zsh prod · app");
        assert_eq!(remote.who, "zsh");
        assert_eq!(remote.place_len(), " prod · app".len());
        assert_eq!(
            title_of(Some("deploy@web-01: ~"), None, None, Some("prod"), here).whole(),
            "zsh prod"
        );
        // No shell's name: the server says everything, and all of it is the place.
        let bare = title_of(
            Some("deploy@web-01: ~"),
            None,
            None,
            Some("prod"),
            Here::default(),
        );
        assert_eq!(bare.whole(), "prod");
        assert_eq!(bare.place_len(), "prod".len());
    }

    #[test]
    fn the_folder_row_says_the_home_as_a_tilde() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.home = Some(PathBuf::from("/Users/someone"));
        let mut at = |path: &str| {
            log.apply_scan_answering(ScanEvent::Cwd { path, local: true }, 0);
            (log.context.cwd.clone(), log.context.shown_cwd().to_owned())
        };
        let under = at("/Users/someone/Projects/bateri-term");
        assert_eq!(
            under.0, "/Users/someone/Projects/bateri-term",
            "what the shell said stays"
        );
        assert_eq!(under.1, "~/Projects/bateri-term");
        assert_eq!(at("/Users/someone").1, "~");
        assert_eq!(
            at("/Users/someone2/x").1,
            "/Users/someone2/x",
            "another user's home"
        );
        assert_eq!(at("/etc").1, "/etc");
    }

    #[test]
    fn the_title_prefers_the_application_then_the_directory() {
        let home = Path::new("/Users/someone");
        // OSC 0/2 wins, whatever the directory.
        assert_eq!(plain(Some("vim"), Some("/tmp"), Some(home), None), "vim");
        // An empty (or whitespace-only) OSC title is ignored and falls to the directory.
        assert_eq!(plain(Some(""), Some("/tmp"), Some(home), None), "tmp");
        assert_eq!(plain(Some("  "), Some("/tmp"), Some(home), None), "tmp");
        // `ResetTitle` deletes the slot: the title returns to the directory.
        assert_eq!(plain(None, Some("/usr/local/bin"), Some(home), None), "bin");
        // The home directory itself is `~`, its subdirectory the last component.
        assert_eq!(plain(None, Some("/Users/someone"), Some(home), None), "~");
        assert_eq!(plain(None, Some("/Users/someone/"), Some(home), None), "~");
        assert_eq!(
            plain(None, Some("/Users/someone/proj"), Some(home), None),
            "proj"
        );
        // If the home directory is unknown, home is an ordinary directory too.
        assert_eq!(plain(None, Some("/Users/someone"), None, None), "someone");
        // Root.
        assert_eq!(plain(None, Some("/"), Some(home), None), "/");
        // None: the application's name.
        assert_eq!(plain(None, None, Some(home), None), "bateri");
        assert_eq!(plain(None, Some(""), Some(home), None), "bateri");
    }

    /// At the server's prompt a title that is not the shell's own is one a program left behind.
    #[test]
    fn a_program_gone_from_the_server_leaves_no_name() {
        let here = |server_prompt| Here {
            server_shell: Some("zsh"),
            server_prompt,
            ..Here::default()
        };
        let on = |osc, prompt| title_of(Some(osc), None, None, Some("rasp"), here(prompt)).whole();
        assert_eq!(on("✳ Claude Code", false), "✳ Claude Code", "while it runs");
        assert_eq!(on("✳ Claude Code", true), "zsh rasp", "once it has gone");
        assert_eq!(
            on("me@rasp:~/api", true),
            "zsh rasp · api",
            "the shell's own"
        );
    }

    /// The title from before the session is the local shell's, wherever a program leaves it.
    #[test]
    fn the_title_from_before_the_session_is_not_the_servers() {
        let on = |osc, server_prompt| {
            title_of(
                Some(osc),
                None,
                None,
                Some("rasp"),
                Here {
                    server_shell: Some("zsh"),
                    server_prompt,
                    before_remote: Some("ssh rasp"),
                    ..Here::default()
                },
            )
            .whole()
        };
        assert_eq!(on("ssh rasp", false), "zsh rasp");
        assert_eq!(on("ssh rasp", true), "zsh rasp");
        assert_eq!(on("vim notes", false), "vim notes");
    }

    #[test]
    fn a_remote_session_names_its_server() {
        // While remote is active the directory is never consulted; the OSC
        // title as it is, otherwise the host.
        let home = Path::new("/Users/someone");
        let remote = Some("prod");
        let vim = title_of(
            Some("vim"),
            Some("/tmp"),
            Some(home),
            remote,
            Here::default(),
        );
        assert_eq!(vim.whole(), "vim");
        assert_eq!(
            vim.server.as_deref(),
            Some("prod"),
            "the tile says where it runs"
        );
        assert_eq!(vim.place_len(), 0);
        assert_eq!(plain(None, Some("/tmp"), Some(home), remote), "prod");
        // An empty OSC title is ignored: it falls to the host, not to the directory.
        assert_eq!(plain(Some(" "), Some("/tmp"), Some(home), remote), "prod");
        // The host even when there is no directory.
        assert_eq!(plain(None, None, None, remote), "prod");
    }

    #[test]
    fn only_a_different_directory_changes_the_title_input() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let title = |log: &mut ShellLog, event| log.apply_scan_answering(event, 0).title;
        assert!(title(&mut log, local_cwd("/tmp")));
        // A second `precmd` printing the same directory produces no notification.
        assert!(!title(&mut log, local_cwd("/tmp")));
        assert!(title(&mut log, local_cwd("/")));
        // Non-directory events never touch the title's input.
        assert!(!title(&mut log, ScanEvent::Mark(Mark::PromptEnd)));
        assert!(!title(&mut log, ScanEvent::Dock(DockEvent::End)));
        // While there is no remote state `A` and `D` do not touch it either.
        assert!(!title(
            &mut log,
            ScanEvent::Mark(Mark::PromptStart {
                id: None,
                click_events: false
            })
        ));
        assert_eq!(log.context.cwd, "/");
    }

    fn local_cwd(path: &str) -> ScanEvent<'_> {
        ScanEvent::Cwd { path, local: true }
    }

    fn foreign_cwd(path: &str) -> ScanEvent<'_> {
        ScanEvent::Cwd { path, local: false }
    }

    /// A ledger with a command running (`C`); its generation and phase are ready.
    fn running_log() -> ShellLog {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        log.apply(Mark::CommandStart);
        log
    }

    #[test]
    fn only_the_transition_into_running_starts_a_command() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert_eq!(log.command, 0);
        let first = log.apply(Mark::CommandStart);
        assert!(first.started, "the first `C` is a transition");
        assert_eq!(log.command, 1);
        // A second `C` (iTerm2) is not a transition: the generation does not move, no notification.
        assert!(!log.apply(Mark::CommandStart).started);
        assert_eq!(log.command, 1);
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: None,
        });
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        assert!(log.apply(Mark::CommandStart).started);
        assert_eq!(log.command, 2);
    }

    #[test]
    fn the_second_command_start_keeps_the_remote_host() {
        let mut log = running_log();
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        // A second `C` in the middle of a command does not delete the remote state: the
        // probe is locked until `D` and the indicator would not come back.
        let outcome = log.apply(Mark::CommandStart);
        assert_eq!(outcome, ScanOutcome::default());
        assert_eq!(log.context.remote_host(), Some("prod"));
    }

    #[test]
    fn end_and_prompt_clear_the_remote_state() {
        for mark in [
            Mark::CommandEnd {
                exit: Some(0),
                id: Some(1),
            },
            Mark::PromptStart {
                id: Some(2),
                click_events: false,
            },
        ] {
            let mut log = running_log();
            assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
            log.apply_scan_answering(foreign_cwd("/srv"), 0);
            assert_eq!(log.context.remote_cwd, "/srv");
            let outcome = log.apply(mark);
            assert!(outcome.title, "{mark:?}: deletion is the title's input");
            assert_eq!(log.context.remote, None, "{mark:?}");
            assert_eq!(log.context.remote_cwd, "", "{mark:?}");
            // Deleting an already deleted state is not a notification.
            assert!(!log.apply(mark).title, "{mark:?}");
        }
    }

    #[test]
    fn only_our_identified_prompt_announces_the_prompt() {
        // The trigger of the session's first input: only an identified `A`.
        // An identity-less `A` (another tool's integration) and the other marks do not say
        // our shell reached the prompt.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        for mark in [
            Mark::PromptStart {
                id: None,
                click_events: false,
            },
            Mark::PromptEnd,
            Mark::CommandStart,
            Mark::CommandEnd {
                exit: Some(0),
                id: Some(1),
            },
        ] {
            assert!(!log.apply(mark).prompt, "{mark:?}");
        }
        assert!(
            log.apply(Mark::PromptStart {
                id: Some(2),
                click_events: false
            })
            .prompt
        );
        // While a remote session is going too: an identified `A` passes, deleting the remote state.
        let mut log = running_log();
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(
            !log.apply(Mark::PromptStart {
                id: None,
                click_events: false
            })
            .prompt
        );
        assert!(
            log.apply(Mark::PromptStart {
                id: Some(3),
                click_events: false
            })
            .prompt
        );
    }

    #[test]
    fn foreign_marks_leave_a_remote_session_alone() {
        // The fish 4 / kitty integration at the far end of ssh: the remote `A`, `B`, `C`,
        // `D` do not carry our identity and neither delete the remote state, nor advance
        // the generation, nor take the phase out of `Running`.
        let mut log = running_log();
        let command = log.running_command();
        assert!(command.is_some());
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        for mark in [
            Mark::PromptStart {
                id: None,
                click_events: false,
            },
            Mark::PromptEnd,
            Mark::CommandStart,
            Mark::CommandEnd {
                exit: Some(1),
                id: None,
            },
        ] {
            assert_eq!(log.apply(mark), ScanOutcome::default(), "{mark:?}");
            assert_eq!(log.context.remote_host(), Some("prod"), "{mark:?}");
            assert_eq!(log.running_command(), command, "{mark:?}");
        }
        // Our `D` ends the command and deletes the remote state.
        let outcome = log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert!(outcome.title);
        assert_eq!(log.context.remote, None);
        assert_eq!(log.running_command(), None);
    }

    #[test]
    fn the_raw_bit_holds_only_for_its_own_generation() {
        let mut log = running_log();
        assert!(!log.raw_active(), "nothing seen yet");
        log.raw = log.running_command();
        assert!(log.raw_active());
        // A second `C` (iTerm2) is not a transition: the bit stays.
        log.apply(Mark::CommandStart);
        assert!(log.raw_active());
        // A remote session's status bar wins: ssh is raw too.
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(!log.raw_active(), "the remote state comes first");
        // Our `D` ends the command; the next `C` is a new generation and the
        // old bit invalidates itself — nothing clears it.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert!(!log.raw_active(), "no command runs");
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert!(
            log.raw.is_some(),
            "the old generation's stamp is still there"
        );
        assert!(!log.raw_active(), "a new `C` invalidates it");
    }

    #[test]
    fn a_prompt_is_where_no_command_runs_on_the_shell_that_has_the_keys() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert!(!log.at_prompt(), "no marks: a shell we cannot see");
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        assert!(log.at_prompt(), "the prompt is being drawn");
        log.apply(Mark::PromptEnd);
        assert!(log.at_prompt());
        log.apply(Mark::CommandStart);
        assert!(!log.at_prompt(), "a program has the keys");
        // ssh: the local command runs, the remote shell's trail answers.
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(!log.at_prompt(), "no remote shell of ours has spoken");
        log.apply_remote(remote(1, 1, Mark::PromptEnd));
        assert!(log.at_prompt(), "the remote prompt");
        log.apply_remote(remote(1, 1, Mark::CommandStart));
        assert!(!log.at_prompt(), "a remote program");
        log.apply_remote(remote(
            1,
            1,
            Mark::CommandEnd {
                exit: Some(0),
                id: None,
            },
        ));
        assert!(log.at_prompt(), "between remote commands");
        // Our `D` ends ssh: the local prompt again.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert!(log.at_prompt());
    }

    #[test]
    fn foreign_marks_leave_a_raw_program_alone() {
        // A nested fish 4 started from the prompt: its identity-less `A`, `B`, `C`,
        // `D` neither end the command nor open a new generation, so the bit and
        // the phase stay put.
        let mut log = running_log();
        let command = log.running_command();
        log.raw = command;
        for mark in [
            Mark::PromptStart {
                id: None,
                click_events: false,
            },
            Mark::PromptEnd,
            Mark::CommandStart,
            Mark::CommandEnd {
                exit: Some(1),
                id: None,
            },
        ] {
            assert_eq!(log.apply(mark), ScanOutcome::default(), "{mark:?}");
            assert_eq!(log.running_command(), command, "{mark:?}");
            assert!(log.raw_active(), "{mark:?}");
            assert_eq!(
                log.local.state.map(|state| state.phase),
                Some(ShellPhase::Running),
                "{mark:?}"
            );
        }
        // Our `D` ends it.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.running_command(), None);
        assert!(!log.raw_active());
    }

    fn python_bar() -> ProgramBar {
        ProgramBar {
            title: "Python 3.14.5".into(),
            detail: "venv".into(),
            path: "~/proj/.venv/bin/python3".into(),
            hint: "⌃D exit".into(),
            host: String::new(),
            subject: MarkSubject::Host,
            tone: ProgramTone::Info,
        }
    }

    #[test]
    fn a_program_bar_belongs_to_its_command() {
        let mut log = running_log();
        log.raw = log.running_command();
        let bar = python_bar();
        assert!(log.set_program(Some(&bar)));
        assert!(!log.set_program(Some(&bar)), "the same bar is no change");
        // A bar carrying a control character is no bar: its strings come
        // from an argv or an environment variable.
        for bad in [
            ProgramBar {
                path: "/tmp/a\nb/python3".into(),
                ..python_bar()
            },
            ProgramBar {
                detail: "\u{1b}[31mvenv".into(),
                ..python_bar()
            },
        ] {
            assert!(log.set_program(Some(&bad)), "{bad:?}");
            assert_eq!(log.context.program, None, "{bad:?}");
            assert!(!log.set_program(Some(&bad)), "still none: {bad:?}");
            assert!(log.set_program(Some(&bar)));
        }
        // A nested shell's identity-less marks and a second `C` leave it.
        for mark in [
            Mark::PromptStart {
                id: None,
                click_events: false,
            },
            Mark::PromptEnd,
            Mark::CommandStart,
            Mark::CommandEnd {
                exit: Some(1),
                id: None,
            },
        ] {
            log.apply(mark);
            assert_eq!(log.context.program.as_ref(), Some(&bar), "{mark:?}");
        }
        // Our `D`, our `A` and the next `C` each end it.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.context.program, None, "`D`");
        assert!(log.set_program(Some(&bar)));
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        assert_eq!(log.context.program, None, "`A`");
        log.apply(Mark::PromptEnd);
        assert!(log.set_program(Some(&bar)));
        log.apply(Mark::CommandStart);
        assert_eq!(log.context.program, None, "`C`");
    }

    #[test]
    fn a_nested_shells_marks_leave_its_bar_and_the_raw_bit() {
        // A nested fish 4 (or a root shell's own integration) prints its
        // identity-less `A`, `B`, `C`, `D` around every command it runs: the
        // bar that says where the keys go and the bit that keeps the band
        // down both stay, for a nested shell's bar and a root one's alike.
        for bar in [
            ProgramBar {
                title: "nested fish".into(),
                hint: "exit to return".into(),
                ..ProgramBar::default()
            },
            ProgramBar {
                title: "root".into(),
                hint: "exit to leave".into(),
                tone: ProgramTone::Error,
                ..ProgramBar::default()
            },
        ] {
            let mut log = running_log();
            let command = log.running_command();
            log.raw = command;
            assert!(log.set_program(Some(&bar)));
            for _ in 0..2 {
                for mark in [
                    Mark::PromptStart {
                        id: None,
                        click_events: false,
                    },
                    Mark::PromptEnd,
                    Mark::CommandStart,
                    Mark::CommandEnd {
                        exit: Some(0),
                        id: None,
                    },
                ] {
                    log.apply(mark);
                    assert_eq!(log.running_command(), command, "{mark:?}");
                    assert!(log.raw_active(), "{mark:?}");
                    assert_eq!(log.context.program.as_ref(), Some(&bar), "{mark:?}");
                }
            }
            // `exit`: our `D` ends the command, the bar and the bit with it.
            log.apply(Mark::CommandEnd {
                exit: Some(0),
                id: Some(1),
            });
            assert!(!log.raw_active());
            assert_eq!(log.context.program, None);
        }
    }

    #[test]
    fn the_context_copy_keeps_the_program_bar() {
        // The frame path's `clone_from`: the bar crosses with the context,
        // its host and its resolved mark with it.
        let mut log = running_log();
        log.set_host_rules(&[marked("db.prod", HostMark::Staging)]);
        assert!(log.set_program(Some(&postgres_bar("db.prod"))));
        let mut copy = DockContext::default();
        copy.clone_from(&log.context);
        assert_eq!(copy.program, Some(postgres_bar("db.prod")));
        assert_eq!(copy.program_mark, HostMark::Staging);
        copy.clone_from(&DockContext::default());
        assert_eq!(copy.program, None);
        assert_eq!(copy.program_mark, HostMark::None);
    }

    fn marked(pattern: &str, mark: HostMark) -> HostRule {
        HostRule {
            pattern: pattern.into(),
            mark: Some(mark),
            integration: None,
            commands: None,
            profiles: None,
        }
    }

    /// A database client's bar, connected to `host`.
    fn postgres_bar(host: &str) -> ProgramBar {
        ProgramBar {
            title: "postgres".into(),
            detail: String::new(),
            path: format!("app@{host}:5432/main"),
            hint: "\\q to leave".into(),
            host: host.into(),
            subject: MarkSubject::Host,
            tone: ProgramTone::Info,
        }
    }

    /// A Kubernetes session's bar in `context`: the name is matched whole.
    fn kubernetes_bar(context: &str) -> ProgramBar {
        ProgramBar {
            title: format!("k8s {context}"),
            detail: String::new(),
            path: "pod/api-7f9c".into(),
            hint: "exit to leave".into(),
            host: context.into(),
            subject: MarkSubject::Whole,
            tone: ProgramTone::Info,
        }
    }

    #[test]
    fn a_kubernetes_context_is_marked_whole() {
        // kubeadm's context carries an `@` that is no user's: the ssh host
        // `kubernetes`'s entry does not color it, its own entry does.
        let mut log = running_log();
        log.raw = log.running_command();
        let context = "kubernetes-admin@kubernetes";
        log.set_host_rules(&[marked("kubernetes", HostMark::Production)]);
        assert!(log.set_program(Some(&kubernetes_bar(context))));
        assert_eq!(log.context.program_mark, HostMark::None);
        assert!(log.set_host_rules(&[
            marked(context, HostMark::Staging),
            marked("kubernetes", HostMark::Production),
        ]));
        assert_eq!(log.context.program_mark, HostMark::Staging);
        // The same name as a server's host is matched after its `@`.
        log.set_host_rules(&[marked("kubernetes", HostMark::Production)]);
        assert_eq!(log.context.program_mark, HostMark::None);
        assert!(log.set_program(Some(&ProgramBar {
            subject: MarkSubject::Host,
            ..kubernetes_bar(context)
        })));
        assert_eq!(log.context.program_mark, HostMark::Production);
    }

    #[test]
    fn a_program_bars_host_takes_its_mark() {
        let mut log = running_log();
        log.raw = log.running_command();
        let rules = [marked("db.prod", HostMark::Production)];
        assert!(!log.set_host_rules(&rules), "no bar, no mark moves");
        assert!(log.set_program(Some(&postgres_bar("db.prod"))));
        assert_eq!(log.context.program_mark, HostMark::Production);
        // The list changes: re-resolved, and the change reported.
        assert!(log.set_host_rules(&[]));
        assert_eq!(log.context.program_mark, HostMark::None);
        assert!(log.set_host_rules(&rules));
        assert_eq!(log.context.program_mark, HostMark::Production);
        // Another server, another mark.
        assert!(log.set_program(Some(&postgres_bar("db.stage"))));
        assert_eq!(log.context.program_mark, HostMark::None);
        // An empty host is nothing to mark, even under `*`.
        let wide = [marked("*", HostMark::Development)];
        assert!(log.set_host_rules(&wide));
        assert_eq!(log.context.program_mark, HostMark::Development);
        assert!(log.set_program(Some(&python_bar())));
        assert_eq!(log.context.program_mark, HostMark::None, "no host");
        assert!(!log.set_host_rules(&[]), "still none: nothing moved");
        // A host with a control character drops the bar, mark and all.
        assert!(!log.set_host_rules(&rules), "a bar without a host");
        assert!(log.set_program(Some(&postgres_bar("db.prod"))));
        assert_eq!(log.context.program_mark, HostMark::Production);
        assert!(log.set_program(Some(&postgres_bar("db.prod\u{1b}"))));
        assert_eq!(log.context.program, None);
        assert_eq!(log.context.program_mark, HostMark::None);
        // The command's end takes the mark with the bar.
        assert!(log.set_program(Some(&postgres_bar("db.prod"))));
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.context.program, None);
        assert_eq!(log.context.program_mark, HostMark::None);
    }

    #[test]
    fn a_raw_program_keeps_the_caret_in_the_grid_through_the_hold() {
        // Right after `C` the hold keeps the caret in the dock; a raw program
        // has no input row to keep it in, so the bit cuts the hold short.
        let mut log = running_log();
        let now = Instant::now();
        log.caret_since = now;
        assert_eq!(log.caret(now).home, CaretHome::Dock, "the hold");
        log.raw = log.running_command();
        let decision = log.caret(now);
        assert_eq!(decision.home, CaretHome::Grid);
        assert_eq!(decision.hold_left, None, "no frame for an unflipped answer");
    }

    #[test]
    fn a_foreign_prompt_before_the_probe_keeps_the_command_running() {
        // The remote `A` arrived in the same read before the probe: the phase went back to
        // `Prompt` but our `D` did not arrive, so the command is running and the probe's
        // answer is accepted.
        let mut log = running_log();
        let command = log.running_command();
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        assert_eq!(log.running_command(), command);
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.running_command(), None);
    }

    #[test]
    fn a_foreign_shell_without_a_remote_session_drives_the_phase() {
        // `exec fish`: our identity never arrives again. While there is no remote session
        // fish's marks drive the phase, otherwise `Running` would never end and the clock
        // would request frames while idle.
        let mut log = running_log();
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: None,
        });
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        assert_ne!(
            log.local.state.map(|state| state.phase),
            Some(ShellPhase::Running)
        );
        assert_eq!(log.local.running_since, None, "the clock stopped");
    }

    #[test]
    fn without_our_marks_foreign_marks_still_drive_the_phase() {
        // A shell with integration off + its own 133: our identity never arrived, so an
        // identity-less `D` has to end the command — otherwise `Running` would go on
        // forever.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        assert!(log.running_command().is_some());
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: None,
        });
        assert_eq!(log.running_command(), None);
    }

    #[test]
    fn a_new_command_clears_a_foreign_directory() {
        // A foreign OSC 7 that arrives before the probe waits in the remote slot; but the
        // leftover from the previous command is not carried over to the next.
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply_scan_answering(foreign_cwd("/srv"), 0);
        assert_eq!(log.context.remote_cwd, "/srv");
        log.apply(Mark::CommandStart);
        assert_eq!(log.context.remote_cwd, "");
    }

    #[test]
    fn osc7_routes_by_authority_and_remote_state() {
        let mut log = running_log();
        // A local authority goes to the local directory as today.
        assert!(log.apply_scan_answering(local_cwd("/Users/me"), 0).title);
        // A foreign authority to the remote slot; the local directory and the title do not move.
        let outcome = log.apply_scan_answering(foreign_cwd("/var/www"), 0);
        assert!(!outcome.title);
        assert_eq!(
            (log.context.cwd.as_str(), log.context.remote_cwd.as_str()),
            ("/Users/me", "/var/www")
        );
        // While remote is active **an empty authority too** goes to the remote slot: the
        // local shell is behind ssh with blocks.
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        let outcome = log.apply_scan_answering(local_cwd("/home/deploy"), 0);
        assert!(!outcome.title);
        assert_eq!(
            (log.context.cwd.as_str(), log.context.remote_cwd.as_str()),
            ("/Users/me", "/home/deploy")
        );
    }

    #[test]
    fn set_remote_reports_only_a_change() {
        let mut log = running_log();
        assert!(!log.set_remote(None), "none → none is not a change");
        assert!(
            !log.set_remote(Some(&RemoteTarget::ssh(""))),
            "an empty host is not remote"
        );
        assert!(
            !log.set_remote(Some(&RemoteTarget::ssh("prod\n"))),
            "control character"
        );
        assert!(
            !log.set_remote(Some(&RemoteTarget::ssh("\u{1b}[31mprod"))),
            "ESC"
        );
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(!log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(log.set_remote(Some(&RemoteTarget::ssh("deploy@10.0.0.5"))));
        assert_eq!(log.context.remote_host(), Some("deploy@10.0.0.5"));
        assert!(log.set_remote(None));
        assert_eq!(log.context.remote, None);
    }

    #[test]
    fn the_login_signals_belong_to_the_running_command() {
        // Termios decides the modes, the output's signals only while
        // remote and only since `C`.
        assert!(
            !TtyModes {
                canonical: true,
                echo: true
            }
            .logged_in(),
            "host key question"
        );
        assert!(
            !TtyModes {
                canonical: true,
                echo: false
            }
            .logged_in(),
            "password prompt"
        );
        assert!(
            !TtyModes {
                canonical: false,
                echo: true
            }
            .logged_in()
        );
        assert!(
            TtyModes {
                canonical: false,
                echo: false
            }
            .logged_in(),
            "logged in"
        );

        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        // The local prompt's own `?2004h`, and one from the command line before
        // ssh (`ssh $(fzf)`), are not recorded — in stream order, as the scanner
        // hands them over within one read.
        let mut scanner = Scanner::new();
        scanner.feed(
            b"\x1b]133;A;bt_block=1\x07\x1b[?2004h\x1b]133;B\x07\x1b[?2004l\x1b]133;C\x07\x1b[?2004h",
            |event| {
                log.apply_scan_answering(event, 0);
            },
        );
        assert_eq!(log.running_command(), Some(1));
        assert!(!log.paste_since_remote);
        assert!(!log.login_signalled(false), "not remote");
        log.set_remote(Some(&RemoteTarget::ssh("prod")));
        assert!(!log.paste_since_remote, "before the remote state");
        assert!(!log.login_signalled(false), "nothing came yet");
        assert!(log.login_signalled(true), "a title of the shell's shape");
        log.note_paste_on();
        assert!(log.login_signalled(false));
        // A new command clears it, and the remote state with it.
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        log.apply(Mark::CommandStart);
        log.set_remote(Some(&RemoteTarget::ssh("prod")));
        assert!(!log.login_signalled(false));
        log.context.remote_cwd.push_str("/srv");
        assert!(log.login_signalled(false), "a remote OSC 7");
    }

    /// A load sample for the clearing tests: the value itself is not asked.
    fn sample(mem: u8) -> RemoteStats {
        RemoteStats {
            cpu: Some(20),
            mem,
            ..RemoteStats::default()
        }
    }

    #[test]
    fn the_load_goes_with_the_remote_state() {
        // `C`/`D`/`A` and a new target clear the indicator — a new
        // host must not show the previous one's numbers.
        let remote = |log: &mut ShellLog| {
            assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
            log.context.stats = Some(sample(40));
        };
        for mark in [
            Mark::CommandEnd {
                exit: Some(0),
                id: Some(1),
            },
            Mark::PromptStart {
                id: Some(2),
                click_events: false,
            },
        ] {
            let mut log = running_log();
            remote(&mut log);
            log.apply(mark);
            assert_eq!(log.context.stats, None, "{mark:?}");
        }
        // `C`'s transition into `Running`: in a shell that never showed our
        // identity (with it, an identity-less `C` is the far end's and ignored).
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: None,
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        remote(&mut log);
        log.apply(Mark::CommandStart);
        assert_eq!(log.context.stats, None, "C");

        // The same host re-reported keeps it; another host or none clears it.
        let mut log = running_log();
        remote(&mut log);
        assert!(!log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert_eq!(log.context.stats, Some(sample(40)), "same host");
        assert!(log.set_remote(Some(&RemoteTarget::ssh("stage"))));
        assert_eq!(log.context.stats, None, "another host");
        log.context.stats = Some(sample(40));
        assert!(log.set_remote(None));
        assert_eq!(log.context.stats, None, "local");
    }

    #[test]
    fn the_load_compares_only_what_is_drawn() {
        // The history's slots past `len` do not take part (the equality gate).
        let mut a = sample(40);
        a.history = [1, 2, 0, 0, 0, 0, 0, 0];
        a.len = 2;
        let mut b = a;
        b.history[5] = 7;
        assert_eq!(a, b);
        assert_eq!(a.history(), [1, 2]);
        b.history[1] = 3;
        assert_ne!(a, b);
        assert_ne!(sample(40), sample(41));
        assert_eq!(RemoteStatsMode::Off.form(), None);
        assert_eq!(
            RemoteStatsMode::Sparkline.form(),
            Some(StatsForm::Sparkline)
        );
    }

    fn rule(pattern: &str, mark: HostMark) -> HostRule {
        HostRule {
            pattern: pattern.to_owned(),
            mark: Some(mark),
            integration: None,
            commands: None,
            profiles: None,
        }
    }

    #[test]
    fn the_remote_target_is_kept_whole_and_its_mark_resolved() {
        // The target stands as a whole; the mark is resolved in
        // `set_remote` and at a change of the list, and `C`/`D`/`A` delete it too.
        let mut log = running_log();
        assert!(!log.set_host_rules(&[rule("prod-*", HostMark::Production)]));
        let target = RemoteTarget {
            host: "deploy@prod-web-1".to_owned(),
            port: None,
            kind: RemoteKind::Ssh,
            argv: ["ssh", "-p", "2222", "deploy@prod-web-1"]
                .map(str::to_owned)
                .to_vec(),
            line: "ssh -p 2222 deploy@prod-web-1".to_owned(),
        };
        assert!(log.set_remote(Some(&target)));
        assert_eq!(log.context.remote.as_ref(), Some(&target));
        assert_eq!(log.context.remote_mark, HostMark::Production);

        // The same host, another argv: the target is written but the title's input is the same.
        let other = RemoteTarget {
            argv: ["ssh", "deploy@prod-web-1"].map(str::to_owned).to_vec(),
            line: "ssh deploy@prod-web-1".to_owned(),
            ..target.clone()
        };
        assert!(!log.set_remote(Some(&other)));
        assert_eq!(log.context.remote.as_ref(), Some(&other));

        // A change of list re-resolves the mark; the same list is a no-op, a list that
        // does not move the mark is `false`.
        let staging = [rule("*", HostMark::Staging)];
        assert!(log.set_host_rules(&staging));
        assert_eq!(log.context.remote_mark, HostMark::Staging);
        assert!(!log.set_host_rules(&staging));
        assert!(!log.set_host_rules(&[rule("prod-web-?", HostMark::Staging)]));
        assert!(log.set_host_rules(&[]));
        assert_eq!(log.context.remote_mark, HostMark::None);

        // Our `D` deletes the remote state together with its mark.
        assert!(log.set_host_rules(&staging));
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.context.remote, None);
        assert_eq!(log.context.remote_mark, HostMark::None);
    }

    /// `D;{exit}` with our identity.
    fn our_end(exit: i32) -> Mark {
        Mark::CommandEnd {
            exit: Some(exit),
            id: Some(1),
        }
    }

    #[test]
    fn our_ssh_255_leaves_a_reconnect_offer() {
        // Remote ssh + our `D;255` → offer (host, resolved mark, line); `A`
        // does not delete it, the next `C` does.
        let mut log = running_log();
        log.set_host_rules(&[rule("prod", HostMark::Production)]);
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply(our_end(255));
        assert_eq!(
            log.context.remote, None,
            "the remote state is deleted again"
        );
        let offer = Reconnect {
            host: "prod".to_owned(),
            port: None,
            mark: HostMark::Production,
            line: "ssh prod".to_owned(),
        };
        assert_eq!(log.context.reconnect.as_ref(), Some(&offer));
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        log.apply(Mark::PromptEnd);
        assert_eq!(
            log.context.reconnect.as_ref(),
            Some(&offer),
            "`A`/`B` silmiyor"
        );
        // A change of mark refreshes the offer's color and reports it.
        assert!(log.set_host_rules(&[]));
        assert_eq!(
            log.context.reconnect.as_ref().map(|offer| offer.mark),
            Some(HostMark::None)
        );
        log.apply(Mark::CommandStart);
        assert_eq!(log.context.reconnect, None, "sonraki `C` siliyor");
    }

    fn on_port(host: &str, port: Option<u16>) -> RemoteTarget {
        RemoteTarget {
            port,
            ..RemoteTarget::ssh(host)
        }
    }

    #[test]
    fn a_port_is_shown_only_when_the_user_named_one_other_than_22() {
        for (host, port, shown) in [
            ("prod", None, "prod"),
            ("prod", Some(22), "prod"),
            ("prod", Some(2222), "prod:2222"),
            ("10.0.0.5", Some(2222), "10.0.0.5:2222"),
            ("deploy@10.0.0.5", Some(2222), "deploy@10.0.0.5:2222"),
            ("example.com", Some(2222), "example.com:2222"),
            // The port's colon must not read as part of the address.
            ("::1", Some(2222), "[::1]:2222"),
            ("deploy@fe80::1", Some(2222), "deploy@[fe80::1]:2222"),
            ("deploy@::1", Some(22), "deploy@::1"),
            ("::1", None, "::1"),
            // Already bracketed (as typed): left as it is.
            ("[::1]", Some(2222), "[::1]:2222"),
        ] {
            assert_eq!(host_label(host, port), shown, "{host} {port:?}");
            assert_eq!(on_port(host, port).label(), shown, "{host} {port:?}");
        }
        // The reconnect placeholder spells it the same way.
        let offer = Reconnect {
            host: "deploy@prod".to_owned(),
            port: Some(2222),
            ..Reconnect::default()
        };
        assert_eq!(offer.label(), "deploy@prod:2222");
    }

    #[test]
    fn a_port_is_part_of_what_the_title_shows_but_not_of_the_key() {
        let mut log = running_log();
        log.set_host_rules(&[rule("prod", HostMark::Production)]);
        assert!(log.set_remote(Some(&on_port("prod", Some(2222)))));
        // The key is the bare host: the mark, the marks menu and the saved
        // password do not see the port.
        assert_eq!(log.context.remote_host(), Some("prod"));
        assert_eq!(log.context.remote_label(), Some("prod:2222"));
        assert_eq!(log.context.remote_mark, HostMark::Production);
        // The same target re-reported is no change and keeps the load.
        log.context.stats = Some(sample(40));
        assert!(!log.set_remote(Some(&on_port("prod", Some(2222)))));
        assert_eq!(log.context.stats, Some(sample(40)));
        // Another port is another machine to the reader — the title's
        // input changed and the previous one's load is gone.
        assert!(log.set_remote(Some(&on_port("prod", Some(2223)))));
        assert_eq!(log.context.remote_label(), Some("prod:2223"));
        assert_eq!(log.context.stats, None);
        assert!(log.set_remote(Some(&on_port("prod", None))));
        assert_eq!(log.context.remote_label(), Some("prod"));
        // Naming the default port is showing none.
        assert!(log.set_remote(Some(&on_port("prod", Some(22)))));
        assert_eq!(log.context.remote_label(), Some("prod"));
        // The context line takes the label with the rest of the context.
        assert!(log.set_remote(Some(&on_port("prod", Some(2222)))));
        let mut copy = DockContext::default();
        copy.clone_from(&log.context);
        assert_eq!(copy.remote_label(), Some("prod:2222"));
        assert_eq!(
            copy.remote.as_ref().map(|target| target.port),
            Some(Some(2222))
        );
        assert!(log.set_remote(None));
        assert_eq!(log.context.remote_label(), None);
        assert_eq!(log.context.remote_label, "");
    }

    #[test]
    fn the_reconnect_offer_keeps_the_port_the_dropped_target_had() {
        let mut log = running_log();
        assert!(log.set_remote(Some(&on_port("deploy@prod", Some(2222)))));
        log.apply(our_end(255));
        let offer = log.context.reconnect.as_ref().expect("an offer");
        assert_eq!(
            (offer.host.as_str(), offer.port),
            ("deploy@prod", Some(2222))
        );
        assert_eq!(offer.label(), "deploy@prod:2222");
    }

    #[test]
    fn only_our_ssh_255_makes_an_offer() {
        let mosh = RemoteTarget {
            kind: RemoteKind::Mosh,
            argv: vec!["mosh".to_owned(), "prod".to_owned()],
            line: "mosh prod".to_owned(),
            ..RemoteTarget::ssh("prod")
        };
        for (target, end) in [
            (RemoteTarget::ssh("prod"), our_end(0)),
            (RemoteTarget::ssh("prod"), our_end(1)),
            // mosh does not exit on a drop; its 255 does not carry this meaning.
            (mosh, our_end(255)),
        ] {
            let mut log = running_log();
            assert!(log.set_remote(Some(&target)));
            log.apply(end);
            assert_eq!(log.context.reconnect, None, "{end:?} {:?}", target.kind);
        }
        // While there is no remote session 255 is the code of a local command.
        let mut log = running_log();
        log.apply(our_end(255));
        assert_eq!(log.context.reconnect, None);
        // An identity-less `D;255`: in a session that has seen our identity it is the
        // remote shell's mark (touches nothing), and in one that has not it does not
        // produce an offer either.
        let foreign = Mark::CommandEnd {
            exit: Some(255),
            id: None,
        };
        let mut log = running_log();
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply(foreign);
        assert_eq!(log.context.reconnect, None);
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::CommandStart);
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply(foreign);
        assert_eq!(log.context.remote, None, "in a foreign shell `D` ends it");
        assert_eq!(log.context.reconnect, None);
    }

    #[test]
    fn a_new_remote_target_drops_the_offer() {
        let mut log = running_log();
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.apply(our_end(255));
        assert!(log.context.reconnect.is_some());
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        // A new remote session (the probe after `C`) does not leave the old one's offer —
        // `C` already deleted it, `set_remote` is the second belt.
        log.context.reconnect = Some(Reconnect::default());
        assert!(log.set_remote(Some(&RemoteTarget::ssh("staging"))));
        assert_eq!(log.context.reconnect, None);
    }

    #[test]
    fn the_title_gives_the_directory_only_in_the_user_at_host_shape() {
        assert_eq!(title_directory("root@kararla-production: ~"), Some("~"));
        assert_eq!(
            title_directory("deploy@web-01: /var/www/app"),
            Some("/var/www/app")
        );
        assert_eq!(
            title_directory("deploy@web-01: ~/My Drive"),
            Some("~/My Drive")
        );
        // oh-my-zsh's `termsupport`: `%n@%m:%~`, no space after the colon.
        assert_eq!(title_directory("tdgunes@tdg-fw13:~"), Some("~"));
        assert_eq!(
            title_directory("tdgunes@tdg-fw13:~/Projects"),
            Some("~/Projects")
        );
        assert_eq!(title_directory("vim - notes.txt"), None);
        assert_eq!(title_directory("deploy@web-01: relative"), None);
        assert_eq!(title_directory("deploy@web-01:relative"), None);
        assert_eq!(title_directory("host:/x"), None);
        assert_eq!(title_directory("a b@host: /x"), None);
        assert_eq!(title_directory("deploy@: /x"), None);
    }

    // ─── our remote shell's blocks ─────────────────────────────────────

    fn events(bytes: &[u8]) -> Vec<RemoteMark> {
        let mut scanner = Scanner::new();
        let mut out = Vec::new();
        scanner.feed(bytes, |event| {
            if let ScanEvent::RemoteMark(mark) = event {
                out.push(mark);
            }
        });
        out
    }

    /// The remote shell `9` under the local block `parent`.
    fn shell(parent: u32) -> RemoteShell {
        RemoteShell { parent, pid: 9 }
    }

    fn remote(parent: u32, id: u32, mark: Mark) -> RemoteMark {
        RemoteMark {
            shell: shell(parent),
            id,
            mark,
        }
    }

    #[test]
    fn the_remote_field_routes_all_four_letters_to_their_own_arm() {
        assert_eq!(
            events(
                b"\x1b]133;A;bt_remote=7.9.1\x07\x1b]133;B;bt_remote=7.9.1\x07\
                  \x1b]133;C;bt_remote=7.9.1\x07\x1b]133;D;2;bt_remote=7.9.1\x07"
            ),
            vec![
                remote(
                    7,
                    1,
                    Mark::PromptStart {
                        id: None,
                        click_events: false
                    }
                ),
                remote(7, 1, Mark::PromptEnd),
                remote(7, 1, Mark::CommandStart),
                remote(
                    7,
                    1,
                    Mark::CommandEnd {
                        exit: Some(2),
                        id: None
                    }
                ),
            ]
        );
        // None of them is a local mark.
        assert!(
            marks(b"\x1b]133;A;bt_remote=7.9.1\x07\x1b]133;D;0;bt_remote=7.9.1\x07").is_empty()
        );
        // The field wins over a `bt_block=` beside it, and a code-less `D` keeps its identity.
        assert_eq!(
            events(b"\x1b]133;D;bt_block=3;bt_remote=7.9.2\x07"),
            vec![remote(
                7,
                2,
                Mark::CommandEnd {
                    exit: None,
                    id: None
                }
            )]
        );
        // A broken field is not ours: the letter stays a local, identity-less mark.
        for broken in [&b"7"[..], b"7.1", b"7.9.", b".9.1", b"x.9.1", b"7.9.1.2"] {
            let mut payload = b"\x1b]133;A;bt_remote=".to_vec();
            payload.extend_from_slice(broken);
            payload.push(0x07);
            assert!(events(&payload).is_empty(), "{broken:?}");
            assert_eq!(
                marks(&payload),
                vec![Mark::PromptStart {
                    id: None,
                    click_events: false
                }]
            );
        }
    }

    /// The local ssh command `P = 1` running under a remote session.
    fn ssh_log() -> ShellLog {
        let mut log = running_log();
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log
    }

    fn feed(log: &mut ShellLog, bytes: &[u8]) -> ScanOutcome {
        let mut scanner = Scanner::new();
        let mut outcome = ScanOutcome::default();
        scanner.feed(bytes, |event| {
            let one = log.apply_scan_answering(event, 0);
            outcome.title |= one.title;
            outcome.started |= one.started;
            outcome.prompt |= one.prompt;
            outcome.up |= one.up;
            outcome.ended |= one.ended;
            outcome.remote_edge |= one.remote_edge;
            outcome.status |= one.status;
            outcome.mirrored |= one.mirrored;
        });
        outcome
    }

    /// The modes a command leaves on and the shell turns off after it are named in
    /// seven places: this one, the five scripts that print them after `D` and the
    /// reset of a picture. A mode added to one and not to the others is left on
    /// by a command that dies without its exit path, with nothing failing.
    #[test]
    fn what_a_command_leaves_on_is_turned_off_the_same_way_everywhere() {
        let modes = format!("?{LEFT_ON_MODES}l");
        let pop = format!("<{}u", crate::reset::KEYBOARD_STACK_DEPTH);
        for (name, script) in [
            ("zsh", include_str!("../../../assets/shell/zsh/bateri.zsh")),
            (
                "bash",
                include_str!("../../../assets/shell/bash/bateri.bash"),
            ),
            (
                "fish",
                include_str!("../../../assets/shell/fish/vendor_conf.d/bateri.fish"),
            ),
            (
                "remote zsh",
                include_str!("../../../assets/shell/remote/zsh/bateri.zsh"),
            ),
            (
                "remote bash",
                include_str!("../../../assets/shell/remote/bash/bateri.bash"),
            ),
            (
                "remote fish",
                include_str!("../../../assets/shell/remote/fish/vendor_conf.d/bateri.fish"),
            ),
        ] {
            assert!(script.contains(&modes), "{name}: the modes");
            assert!(script.contains(&pop), "{name}: the keyboard stack");
            // The screen, its stack popped first, in the script's own spelling of ESC; and
            // the stop that holds it back. The remote scripts have no live shell in the
            // tests: this is what keeps them in step.
            assert!(
                ["\\e", "\\033"]
                    .iter()
                    .any(|esc| script.contains(&format!("{pop}{esc}[?1049l"))),
                "{name}: the alternate screen, after the stack"
            );
            assert!(
                script.contains("TSTP") || script.contains("stopped"),
                "{name}: the stop"
            );
        }
        let ended = String::from_utf8(first_command_ended(0)).expect("text");
        assert!(ended.contains(&modes) && ended.contains(&pop));
        // The first program's screen goes back before its `D`, as the scripts give it.
        let screen = String::from_utf8(screen_left_by_a_command()).expect("text");
        let (back, end) = (ended.find(&screen), ended.find("\x1b]133;D;"));
        assert!(
            back.is_some() && back < end,
            "the screen before `D`: {ended:?}"
        );
        // The reset of a picture turns each of them off too.
        let reset = String::from_utf8(crate::reset::keeping_history(80)).expect("text");
        for mode in LEFT_ON_MODES.split(';') {
            assert!(reset.contains(&format!("?{mode}l")), "reset: {mode}");
        }
        assert!(reset.contains(&pop));
    }

    #[test]
    fn a_first_program_stands_in_for_the_ssh_the_shell_would_have_run() {
        // The bytes are the wrapper's marks of a command: block 0, `C`, the title pushed.
        assert_eq!(
            marks(&first_command_begun()),
            vec![
                Mark::PromptStart {
                    id: Some(FIRST_BLOCK),
                    click_events: false
                },
                Mark::CommandStart,
            ]
        );
        assert_eq!(
            marks(&first_command_ended(3)),
            vec![Mark::CommandEnd {
                exit: Some(3),
                id: Some(FIRST_BLOCK)
            }]
        );
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let began = feed(&mut log, &first_command_begun());
        assert!(began.started, "`C` is the edge that arms the probe");
        assert!(log.running_command().is_some());
        assert_eq!(log.last_local_block(), Some(FIRST_BLOCK));
        // The probe's answer is taken for the command that runs.
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        // The server's shell is told the block as its parent: its marks are the remote
        // trail of this session and the open command is their parent.
        let under = format!("{FIRST_BLOCK}.9");
        feed(
            &mut log,
            format!("\x1b]133;A;bt_remote={under}.1\x07\x1b]133;C;bt_remote={under}.1\x07")
                .as_bytes(),
        );
        assert_eq!(log.remote_shell_pid(), Some(9));
        assert!(log.running_blocks().remote.is_some());
        assert!(matches!(log.last_block(), Some(BlockKey::Remote { .. })));
        // A foreign shell's bare `A` (fish 4 on the server) does not end the session: the
        // first program's own mark carried our identity.
        feed(&mut log, b"\x1b]133;A\x07");
        assert!(log.context.remote.is_some());
        // The terminal ends: the session goes with the block, as with a typed `ssh`.
        let ended = feed(&mut log, &first_command_ended(0));
        assert!(ended.ended);
        assert_eq!(log.context.remote, None);
        assert_eq!(log.running_command(), None);
        assert_eq!(log.remote_shell_pid(), None);
        // The shell that takes the pane over counts from 1: the ledger goes on, block 0 is
        // finished and block 1 is the open prompt.
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07");
        assert!(matches!(
            log.local.blocks.get(FIRST_BLOCK),
            Some(Outcome::Finished { exit: Some(0), .. })
        ));
        assert!(matches!(
            log.local.blocks.get(1),
            Some(Outcome::Pending { .. })
        ));
        assert_eq!(log.last_local_block(), Some(1));
        assert_eq!(log.running_command(), None);
    }

    #[test]
    fn a_first_program_that_ends_with_255_offers_the_reconnect_like_an_ssh_that_lost_its_line() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, &first_command_begun());
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        feed(&mut log, &first_command_ended(255));
        assert!(log.context.reconnect.is_some());
    }

    #[test]
    fn a_cell_size_question_is_read_across_reads_and_only_that_sequence() {
        let count = |reads: &[&[u8]]| {
            let mut scanner = Scanner::new();
            let mut asked = 0;
            for read in reads {
                scanner.feed(read, |event| {
                    asked += usize::from(matches!(event, ScanEvent::CellSizeQuery));
                });
            }
            asked
        };
        assert_eq!(count(&[b"\x1b[16t"]), 1);
        // The reads may cut it anywhere, and text and other sequences may surround it.
        assert_eq!(count(&[b"ab\x1b[1", b"6", b"t cd"]), 1);
        assert_eq!(count(&[b"\x1b[16t\x1b[14t\x1b[16t"]), 2);
        // Not the question: another number, a private marker, a second
        // parameter, an intermediate byte, another final byte, a number past
        // the bound.
        for other in [
            &b"\x1b[6t"[..],
            b"\x1b[160t",
            b"\x1b[?16t",
            b"\x1b[16;1t",
            b"\x1b[16 t",
            b"\x1b[16h",
            b"\x1b[t",
            b"\x1b[99999999999999999999t",
        ] {
            assert_eq!(count(&[other]), 0, "{other:?}");
        }
    }

    #[test]
    fn program_status_reports_are_read_in_stream_order_and_across_reads() {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        let mut take = |event: ScanEvent<'_>| {
            seen.push(match event {
                ScanEvent::StatusQuery => "query".to_owned(),
                ScanEvent::Status(report) => format!("{report:?}"),
                ScanEvent::Mark(mark) => format!("{mark:?}"),
                _ => "other".to_owned(),
            });
        };
        // A report split over two reads, a query after it, a report that is not
        // one (an unknown state) and a mark that must still be seen after it.
        scanner.feed(b"\x1b]7501;state=wor", &mut take);
        scanner.feed(
            b"king:id=build\x1b\\\x1b]7501;?\x07\x1b]7501;state=sleeping\x07\x1b]133;B\x07",
            &mut take,
        );
        assert_eq!(
            seen,
            [
                "Set(Set { id: \"build\", state: Working, kind: None, progress: None, app: None, title: None, msg: None })",
                "query",
                "PromptEnd"
            ]
        );
    }

    #[test]
    fn an_oversized_program_status_report_is_dropped_and_the_next_sequence_is_seen() {
        let mut scanner = Scanner::new();
        let mut seen = 0;
        let mut marks = 0;
        let mut stream = b"\x1b]7501;state=idle:msg=".to_vec();
        stream.extend(std::iter::repeat_n(b'A', STATUS_PAYLOAD_LIMIT));
        stream.extend_from_slice(b"\x07\x1b]133;B\x07");
        scanner.feed(&stream, |event| match event {
            ScanEvent::Mark(_) => marks += 1,
            _ => seen += 1,
        });
        assert_eq!((seen, marks), (0, 1));
    }

    #[test]
    fn program_status_moves_the_ledger_and_a_prompt_ends_it() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let outcome = feed(&mut log, b"\x1b]7501;state=working\x07");
        assert!(outcome.status);
        assert!(log.program.activity(Instant::now()).is_some());
        let outcome = feed(&mut log, b"\x1b]7501;state=working\x07");
        assert!(
            outcome.status,
            "a repeat is still a report the tab may redraw for"
        );
        let outcome = feed(&mut log, b"\x1b]133;A;bt_block=1\x07");
        assert!(outcome.status, "the prompt ended it");
        assert!(log.program.activity(Instant::now()).is_none());
        let outcome = feed(&mut log, b"\x1b]133;A;bt_block=2\x07");
        assert!(!outcome.status, "nothing was left to end");
    }

    #[test]
    fn the_programs_name_is_kept_until_its_record_goes() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]7501;state=working:app=claude-code\x07");
        assert_eq!(log.program.app(), Some("claude-code"));
        feed(&mut log, b"\x1b]7501;state=working:progress=5\x07");
        assert_eq!(log.program.app(), Some("claude-code"), "a repeat keeps it");
        // A report the protocol drops whole does not rename the program.
        feed(&mut log, b"\x1b]7501;state=working:app=bad name\x07");
        assert_eq!(log.program.app(), Some("claude-code"));
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07");
        assert_eq!(log.program.app(), None, "the prompt ended the program");
    }

    #[test]
    fn a_progress_bar_turns_the_ring_and_a_program_report_takes_over() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        let outcome = feed(&mut log, b"\x1b]9;4;1;40\x07");
        assert!(outcome.status);
        assert!(
            log.program
                .activity(Instant::now())
                .is_some_and(|a| a.working.is_some())
        );
        let outcome = feed(&mut log, b"\x1b]9;4;0\x07");
        assert!(outcome.status);
        assert!(log.program.activity(Instant::now()).is_none());
        // iTerm2's notification on the same number is not ours, long or short.
        let long = format!("\x1b]9;{}\x07", "x".repeat(PROGRESS_PAYLOAD_LIMIT * 4));
        assert!(!feed(&mut log, long.as_bytes()).status);
        assert!(!feed(&mut log, b"\x1b]9;build done\x07").status);
        feed(&mut log, b"\x1b]7501;state=idle\x07");
        assert!(
            !feed(&mut log, b"\x1b]9;4;1;5\x07").status,
            "the program speaks for itself"
        );
    }

    #[test]
    fn program_status_is_not_gated_by_a_remote_session() {
        let mut log = ssh_log();
        let outcome = feed(&mut log, b"\x1b]7501;state=blocked:kind=question\x07");
        assert!(outcome.status);
        assert!(
            log.program
                .activity(Instant::now())
                .is_some_and(|a| a.blocked)
        );
        // The remote shell's own prompt ends it too.
        let outcome = feed(&mut log, b"\x1b]133;A;bt_remote=1.9.2\x07");
        assert!(outcome.status);
        assert!(log.program.activity(Instant::now()).is_none());
    }

    #[test]
    fn remote_marks_touch_nothing_local() {
        let mut log = ssh_log();
        log.end_since = Some(Instant::now());
        let since = log.local.running_since;
        let ssh = log.local.blocks.last();
        assert!(matches!(ssh, Some((1, Outcome::Pending { .. }))));
        let (command, open, ours) = (log.command, log.command_open, log.ours);
        let outcome = feed(
            &mut log,
            b"\x1b]133;D;0;bt_remote=1.9.1\x07\x1b]133;A;bt_remote=1.9.2\x07\
              \x1b]133;B;bt_remote=1.9.2\x07\x1b]133;C;bt_remote=1.9.2\x07",
        );
        assert_eq!(
            outcome,
            ScanOutcome {
                remote_edge: true,
                ..ScanOutcome::default()
            },
            "no title, no command start, no prompt (⌘T's first input), no local end: \
             only the remote edge"
        );
        assert_eq!(log.context.remote_host(), Some("prod"), "the session stays");
        assert_eq!(
            log.local.state.map(|state| state.phase),
            Some(ShellPhase::Running)
        );
        assert_eq!(log.local.running_since, since, "the local clock stays");
        assert_eq!(
            (log.command, log.command_open, log.ours),
            (command, open, ours)
        );
        assert!(log.end_since.is_some(), "a held line-finish is not ended");
        assert_eq!(log.local.blocks.last(), ssh, "nor the local block's start");
        assert_eq!(
            log.running_blocks(),
            RunningBlocks {
                local: Some(1),
                remote: Some((shell(1), 2)),
            }
        );
    }

    /// A server pane's log with our remote shell at its prompt: block 1's `A` and
    /// `B`, the session running behind a local `ssh` command.
    fn server_log() -> ShellLog {
        let mut log = ssh_log();
        log.context.server = true;
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;B;bt_remote=1.9.1\x07",
        );
        log
    }

    fn remote_phase(log: &ShellLog) -> Option<ShellPhase> {
        log.remote.state.map(|state| state.phase)
    }

    /// **The remote dock's wire form**: the identity first, then the local form
    /// byte for byte — an identified event is its own arm, the local form's
    /// parser is the one that reads the rest, and an overflow knows whose it is.
    #[test]
    fn a_remote_dock_payload_is_the_local_one_behind_its_identity() {
        let local = dock_update(2, "$ ", "ls -la", "", &["0 2 fg=green"]);
        let wanted = dock_line(&local);
        for (event, snapshot) in [
            (local.clone(), DockSnapshot::Update(wanted)),
            (b"\x1b]8133;e\x07".to_vec(), DockSnapshot::End),
            (b"\x1b]8133;w\x07".to_vec(), DockSnapshot::Editable),
            (b"\x1b]8133;g\x07".to_vec(), DockSnapshot::Grid),
            (
                b"\x1b]8133;o\x07".to_vec(),
                DockSnapshot::Unavailable(DockFault::Overflow),
            ),
        ] {
            assert_eq!(
                remote_dock_events(&remote_dock(7, 3, &event)),
                vec![(RemoteShell { parent: 7, pid: 9 }, snapshot)]
            );
            // Not the local arm's, so the arm that drops a remote session's
            // foreign mirror never sees it.
            assert!(dock_events(&remote_dock(7, 3, &event)).is_empty());
        }
        // Split at every byte.
        let sequence = remote_dock(7, 3, &local);
        for at in 0..=sequence.len() {
            let (head, tail) = sequence.split_at(at);
            let mut scanner = Scanner::new();
            let mut seen = 0;
            for chunk in [head, tail] {
                scanner.feed(chunk, |event| {
                    seen += usize::from(matches!(event, ScanEvent::RemoteDock { .. }));
                });
            }
            assert_eq!(seen, 1, "split at {at}");
        }
        // An identity that does not parse is nobody's: the local arm reads the whole
        // payload and finds an operation it does not know.
        for bad in [
            &b"\x1b]8133;bt_remote=7.9;u;0;;;;\x07"[..],
            &b"\x1b]8133;bt_remote=x.9.1;e\x07"[..],
            &b"\x1b]8133;bt_remote=7.9.1.2;e\x07"[..],
        ] {
            assert!(remote_dock_events(bad).is_empty());
            assert_eq!(
                dock_events(bad),
                vec![DockSnapshot::Unavailable(DockFault::Malformed)]
            );
        }
    }

    #[test]
    fn a_remote_dock_payload_overflows_where_the_local_one_does_and_says_whose_it_is() {
        // `u;0;;` and then the line: the payload is `5 + len` bytes.
        let sequence = |prefix: &[u8], len: usize| {
            let mut out = b"\x1b]8133;".to_vec();
            out.extend_from_slice(prefix);
            out.extend_from_slice(b"u;0;;");
            out.extend(std::iter::repeat_n(b'A', len));
            out.push(0x07);
            out
        };
        let overflow = || DockSnapshot::Unavailable(DockFault::Overflow);
        let fits = DOCK_PAYLOAD_LIMIT - 5;
        for prefix in [
            &b"bt_remote=7.9.1;"[..],
            &b"bt_remote=4294967295.4294967295.4294967295;"[..],
        ] {
            // The line that just fits locally fits behind the identity, and one byte more
            // overflows both, the remote one as the remote shell's.
            let events = remote_dock_events(&sequence(prefix, fits));
            assert!(
                !events.iter().any(|(_, event)| *event == overflow()),
                "{events:?}"
            );
            assert_eq!(
                remote_dock_events(&sequence(prefix, fits + 1)),
                vec![(
                    RemoteShell {
                        parent: if prefix.len() == 16 { 7 } else { u32::MAX },
                        pid: if prefix.len() == 16 { 9 } else { u32::MAX },
                    },
                    overflow()
                )]
            );
        }
        assert!(!dock_events(&sequence(b"", fits)).contains(&overflow()));
        assert_eq!(dock_events(&sequence(b"", fits + 1)), vec![overflow()]);
    }

    /// **Our remote shell's dock event takes the dock** while the shell is at its
    /// prompt on a server's terminal: the row, the suppression and the caret are the
    /// remote shell's, with its block's key.
    #[test]
    fn our_remote_shells_dock_events_take_the_dock_at_its_prompt() {
        let mut log = server_log();
        assert!(!log.remote_dock_on(), "no event, no dock");
        assert!(log.suppressed_input().is_none());
        assert_eq!(log.caret(Instant::now()).home, CaretHome::Grid);

        let outcome = feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        assert!(outcome.mirrored, "the row appears with the first event");
        assert!(log.remote_dock_on() && log.dock_editable);
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(2, "$ ", "ls", "", &[])),
        );
        assert_eq!(log.dock.buffer, "ls");
        let input = log.suppressed_input().expect("the remote prompt is open");
        assert_eq!(
            (input.block, input.remote, input.grid),
            (1, Some(shell(1)), false)
        );
        assert_eq!(
            input.key(),
            BlockKey::Remote {
                shell: shell(1),
                id: 1
            }
        );
        assert_eq!(
            log.input_state().map(|state| state.phase),
            Some(ShellPhase::Input)
        );
        assert_eq!(log.caret(Instant::now()).home, CaretHome::Dock);
        // The local shell is behind ssh and its trail is untouched.
        assert_eq!(
            log.local.state.map(|state| state.phase),
            Some(ShellPhase::Running)
        );

        // ⏎: held, as the local one is, and the remote `C` ends the hold.
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;e\x07"));
        assert!(log.end_since.is_some(), "the accepted line is held");
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        assert!(log.end_since.is_none());
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert!(log.dock.buffer.is_empty());
        assert!(log.suppressed_input().is_none());
    }

    /// **The server's first prompt can beat the gate.** The probe that finds the
    /// `ssh` in the foreground retries on the next output when it cannot decide, and the
    /// pane learns it shows a server's terminal a turn after that: a fast login
    /// prints the remote shell's first prompt — marks, `g`, `w`, the mirror — before
    /// `server` is set. Those identified events are the shell's own, only early: they are
    /// held and taken the moment the gate opens, so the first prompt after `ssh rasp`
    /// has the dock like every later one.
    #[test]
    fn a_dock_event_that_beats_the_gate_is_taken_when_it_opens() {
        // The order of the real path: the output first, then the probe's answer
        // (`set_remote`, which must not forget what was held) and the registry's.
        let mut log = running_log();
        assert!(!log.context.server);
        feed(
            &mut log,
            b"\x1b]133;A;click_events=1;bt_remote=1.9.1\x07\x1b]133;B;bt_remote=1.9.1\x07",
        );
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;g\x07"));
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(2, "$ ", "ls", "", &[])),
        );
        assert!(!log.remote_dock_on(), "the gate is shut: nothing shown yet");
        assert!(log.dock.buffer.is_empty());

        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(
            !log.remote_dock_on(),
            "a host alone is not a server's terminal"
        );
        assert!(log.set_server(true));
        assert!(log.remote_dock_on());
        assert_eq!(log.dock.buffer, "ls", "the held mirror is the dock's");
        assert!(log.dock_editable && log.dock_grid && log.click_events);
        assert_eq!(
            log.suppressed_input().map(|input| input.block),
            Some(1),
            "and the grid's copy of the line is suppressed from the first prompt"
        );
        assert!(!log.set_server(true), "the same word changes nothing");
    }

    /// What the shut gate holds is the prompt's, and only while the shell is at
    /// it: ⏎ (`C`), the next prompt, another shell, a foreign identity and a pane
    /// that stops being a server's end it.
    #[test]
    fn what_the_shut_gate_holds_is_one_prompts_and_nothing_else() {
        let line = dock_update(2, "$ ", "ls", "", &[]);
        let early = |tail: &[u8]| {
            let mut log = ssh_log();
            feed(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07");
            feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
            feed(&mut log, &remote_dock(1, 1, &line));
            feed(&mut log, tail);
            log
        };
        let opened = |mut log: ShellLog| {
            assert!(log.set_server(true));
            log
        };
        // The held prompt itself.
        let log = opened(early(b""));
        assert!(log.remote_dock_on() && log.dock_editable);
        assert_eq!(log.dock.buffer, "ls");

        // ⏎ ran the line before the gate opened: the prompt is over.
        let log = opened(early(b"\x1b]133;C;bt_remote=1.9.1\x07"));
        assert!(!log.remote_dock && !log.dock_editable && log.dock.buffer.is_empty());

        // The next prompt forgets the last one's words.
        let log = opened(early(
            b"\x1b]133;D;0;bt_remote=1.9.1\x07\x1b]133;A;bt_remote=1.9.2\x07",
        ));
        assert!(!log.remote_dock && !log.dock_editable && log.dock.buffer.is_empty());

        // Another shell on the server is not the one that spoke.
        let log = opened(early(b"\x1b]133;A;bt_remote=2.9.1\x07"));
        assert!(!log.remote_dock && !log.dock_editable && log.dock.buffer.is_empty());

        // A foreign identity is not held in the first place.
        let mut log = ssh_log();
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07");
        feed(&mut log, &remote_dock(2, 1, &line));
        feed(&mut log, &line);
        let log = opened(log);
        assert!(!log.remote_dock && log.dock.buffer.is_empty());

        // The session's edges (the local `D`, another host) drop what it held.
        let mut log = early(b"");
        assert!(!log.set_server(false), "it never was on");
        log.leave_remote_dock();
        assert!(log.held_dock.events.is_empty() && !log.held_dock.click_events);
        assert!(!opened(log).remote_dock);
    }

    /// The queue is bounded: redraws collapse into the last mirror and the oldest
    /// event goes at the limit, so a server that never gets its gate opened (a plain
    /// ssh printing an identity it learned) cannot make the log grow.
    #[test]
    fn the_held_events_are_bounded() {
        let mut log = ssh_log();
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07");
        for key in 0..100 {
            let typed = "x".repeat(key + 1);
            feed(
                &mut log,
                &remote_dock(1, 1, &dock_update(key + 1, "$ ", &typed, "", &[])),
            );
        }
        assert_eq!(log.held_dock.events.len(), 1, "redraws are one line");
        for _ in 0..100 {
            feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;e\x07"));
            feed(
                &mut log,
                &remote_dock(1, 1, &dock_update(1, "$ ", "x", "", &[])),
            );
        }
        assert!(log.held_dock.events.len() <= HeldDock::LIMIT);
        assert!(log.set_server(true));
        assert_eq!(log.dock.buffer, "x", "the last mirror wins");
    }

    #[test]
    fn a_dock_event_that_is_not_our_remote_shells_leaves_the_dock_alone() {
        let line = dock_update(2, "$ ", "rm", "", &[]);
        let untouched = |log: &ShellLog, why: &str| {
            assert!(!log.remote_dock, "{why}");
            assert!(log.dock.buffer.is_empty() && !log.dock_editable, "{why}");
            assert_eq!(log.dock.status, DockStatus::Idle, "{why}");
        };
        let mut log = server_log();
        feed(&mut log, &remote_dock(2, 1, &line));
        feed(&mut log, &remote_dock(2, 1, b"\x1b]8133;w\x07"));
        untouched(&log, "another shell's identity");

        let mut log = server_log();
        feed(&mut log, &line);
        feed(&mut log, b"\x1b]8133;w\x07");
        untouched(&log, "no identity: the foreign mirror");

        let mut log = server_log();
        log.context.server = false;
        feed(&mut log, &remote_dock(1, 1, &line));
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        untouched(&log, "a plain ssh has no remote shell of ours behind it");

        let mut log = ssh_log();
        log.context.server = true;
        feed(&mut log, &remote_dock(1, 1, &line));
        untouched(&log, "the shell has not spoken: its identity is unknown");

        let mut log = server_log();
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        feed(&mut log, &remote_dock(1, 1, &line));
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        untouched(&log, "a command is running on the server");

        // The branch is the local context line's and a server's is not taken; it
        // does not take the dock either.
        let mut log = server_log();
        log.context.branch = "main".into();
        let branch = format!("\x1b]8133;b;{}\x07", b64(b"remote"));
        feed(&mut log, &remote_dock(1, 1, branch.as_bytes()));
        assert_eq!(log.context.branch, "main");
        untouched(&log, "a branch");
    }

    /// `8134;{body}`, whole.
    fn completion(body: &str) -> Vec<u8> {
        format!("\x1b]8134;{body}\x07").into_bytes()
    }

    const ASKED: &str = "q;1;0;s;s;0;dd;1,2;-,-;src/;site/;;";

    fn asked(log: &ShellLog) -> Option<u32> {
        log.completion.as_ref().map(|request| request.asked.id)
    }

    /// The answer to a request is written to whoever reads the terminal, so only a
    /// shell at its prompt has one taken: not a file that is `cat`ed, not a program
    /// behind an ssh, not a shell that is not the server's own.
    #[test]
    fn a_completion_request_is_taken_from_a_shell_at_its_prompt_only() {
        let mut log = ShellLog::new(100);
        feed(&mut log, &completion(ASKED));
        assert_eq!(asked(&log), None, "a shell that printed no mark");
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07");
        feed(&mut log, &completion(ASKED));
        assert_eq!(asked(&log), Some(1));
        feed(&mut log, b"\x1b]133;C\x07");
        assert_eq!(asked(&log), None, "the line was run: nobody waits");
        feed(&mut log, &completion(ASKED));
        assert_eq!(asked(&log), None, "a command's output");

        let mine = completion(&format!("bt_remote=1.9.1;{ASKED}"));
        let mut log = server_log();
        feed(&mut log, &completion(ASKED));
        assert_eq!(asked(&log), None, "no identity, over ssh");
        feed(&mut log, &completion(&format!("bt_remote=2.9.1;{ASKED}")));
        assert_eq!(asked(&log), None, "another shell's identity");
        feed(&mut log, &mine);
        assert_eq!(asked(&log), Some(1));
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        assert_eq!(asked(&log), None);
        feed(&mut log, &mine);
        assert_eq!(asked(&log), None, "a command runs on the server");
    }

    #[test]
    fn a_completion_request_lasts_until_the_shell_stops_waiting() {
        let mut log = ShellLog::new(100);
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07");
        let mut scanner = Scanner::new();
        let mut says = |log: &mut ShellLog, bytes: &[u8]| {
            let mut told = false;
            scanner.feed(bytes, |event| {
                told |= log.apply_scan_answering(event, 0).completion;
            });
            told
        };
        assert!(says(&mut log, &completion(ASKED)));
        assert!(
            !says(&mut log, &completion("f;9;0;x;;0;d;1;-;xx/;")),
            "of another request"
        );
        assert!(!says(&mut log, &completion("x;9")));
        assert!(says(&mut log, &completion("f;1;0;x;;0;d;1;-;xx/;")));
        let request = log.completion.as_ref().expect("the request waits on");
        assert_eq!(request.asked.items.len(), 2);
        assert_eq!(request.found.as_ref().map(|found| &*found.typed), Some("x"));
        assert!(
            !says(&mut log, &dock_update(1, "", "s", "", &[])),
            "a mirror is not an end"
        );
        assert!(
            !says(&mut log, b"\r\x1b[J\x1b]133;B\x07"),
            "nor is the prompt zsh draws again in a terminal of another size"
        );
        assert!(
            !says(&mut log, b"\x1b]133;A;click_events=1\x07"),
            "nor the mark fish 4 draws its prompt again with"
        );
        assert!(log.completion.is_some());
        assert!(says(&mut log, &completion("x;1")));
        assert!(log.completion.is_none());

        // A line that ends, and a prompt that is drawn again, without a word of it.
        for over in [&b"\x1b]8133;e\x07"[..], b"\x1b]133;A;bt_block=2\x07"] {
            says(&mut log, &completion(ASKED));
            assert!(says(&mut log, over));
            assert!(log.completion.is_none());
        }
        // The past of a terminal shown again: whoever asked gave up long ago.
        Scanner::new().feed(&completion(ASKED), |event| {
            assert!(!log.apply_past_scan(event, 0).completion);
        });
        assert!(log.completion.is_none());
    }

    #[test]
    fn a_completion_payload_past_its_bound_is_dropped_and_leaves_no_buffer() {
        let mut scanner = Scanner::new();
        let mut stream = b"\x1b]8134;q;1;0;".to_vec();
        stream.extend(std::iter::repeat_n(b'x', COMPLETE_PAYLOAD_LIMIT));
        stream.extend_from_slice(b"\x07");
        stream.extend_from_slice(&completion(ASKED));
        let mut seen = 0;
        scanner.feed(&stream, |event| {
            seen += 1;
            let ScanEvent::Complete { shell: None, event } = event else {
                panic!("not a request");
            };
            assert!(matches!(event, CompletionEvent::Asked(all) if all.items.len() == 2));
        });
        assert_eq!(seen, 1, "the one after it is still read");
        assert_eq!(scanner.complete.capacity(), 0);
    }

    /// A nested ssh is the remote shell's command (`Running` on its trail): the
    /// dock's input closes by itself and opens again at the prompt that follows.
    #[test]
    fn the_remote_dock_closes_under_a_running_command_and_opens_at_the_next_prompt() {
        let mut log = server_log();
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(3, "$ ", "ssh x", "", &[])),
        );
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;e\x07"));
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        assert_eq!(remote_phase(&log), Some(ShellPhase::Running));
        // The inner machine's mirror (an old bateri's integration) arrives under the
        // same identity: the shell is running a command, so it is not taken.
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(1, "$ ", "inner", "", &[])),
        );
        assert!(log.dock.buffer.is_empty());
        assert!(log.remote_dock, "the session's dock mode stays");
        assert!(log.suppressed_input().is_none());

        feed(
            &mut log,
            b"\x1b]133;D;0;bt_remote=1.9.1\x07\x1b]133;A;bt_remote=1.9.2\x07\
              \x1b]133;B;bt_remote=1.9.2\x07",
        );
        feed(&mut log, &remote_dock(1, 2, b"\x1b]8133;w\x07"));
        feed(
            &mut log,
            &remote_dock(1, 2, &dock_update(2, "$ ", "pwd", "", &[])),
        );
        assert_eq!(log.dock.buffer, "pwd");
        assert_eq!(log.suppressed_input().map(|input| input.block), Some(2));
    }

    #[test]
    fn the_session_s_edges_reset_the_dock() {
        // Our local `D` ends the session.
        let mut log = server_log();
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(2, "$ ", "ls", "", &[])),
        );
        feed(&mut log, b"\x1b]133;D;255;bt_block=1\x07");
        assert!(!log.remote_dock && !log.remote_dock_on());
        assert!(log.dock.buffer.is_empty() && !log.dock_editable);
        assert_eq!(log.dock.status, DockStatus::Idle);
        assert!(log.context.remote.is_none());

        // The probe says the host is another one.
        let mut log = server_log();
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        assert!(log.set_remote(Some(&RemoteTarget::ssh("stage"))));
        assert!(!log.remote_dock && !log.dock_editable);

        // The pane stops showing a server's terminal.
        let mut log = server_log();
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        log.context.server = false;
        assert!(!log.remote_dock_on(), "the row goes with the flag");

        // Another shell on the server starts its own prompt: the dock is not its until
        // it says so.
        let mut log = server_log();
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        feed(
            &mut log,
            &remote_dock(1, 1, &dock_update(2, "$ ", "ls", "", &[])),
        );
        feed(&mut log, b"\x1b]133;A;bt_remote=2.9.1\x07");
        assert!(!log.remote_dock && !log.remote_dock_on());
        assert!(log.dock.buffer.is_empty() && !log.dock_editable);
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;w\x07"));
        assert!(!log.dock_editable, "the first shell is not the trail's now");
        feed(&mut log, b"\x1b]133;B;bt_remote=2.9.1\x07");
        feed(&mut log, &remote_dock(2, 1, b"\x1b]8133;w\x07"));
        assert!(
            log.dock_editable && log.remote_dock,
            "the new shell takes it"
        );
    }

    /// The local prompt's leftovers are not the remote shell's: the first event
    /// resets them, and each remote `A` clears the prompt's capabilities as the
    /// local `A` does.
    #[test]
    fn the_remote_shell_does_not_inherit_the_local_prompts_capabilities() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.apply(Mark::PromptStart {
            id: Some(1),
            click_events: false,
        });
        log.apply_scan(ScanEvent::Dock(DockEvent::Editable));
        log.apply(Mark::PromptEnd);
        log.apply(Mark::CommandStart);
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        log.context.server = true;
        assert!(log.dock_editable, "the local zsh's word is still set");
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;B;bt_remote=1.9.1\x07",
        );
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;g\x07"));
        assert!(!log.dock_editable && log.dock_grid);
        // The next remote prompt forgets the grid word until it says it again.
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.2\x07");
        assert!(!log.dock_grid && log.remote_dock);
    }

    /// bash and fish: the line is read from the grid and a click reaches the
    /// remote shell — the key is the remote block's, not a local block with the
    /// same number.
    #[test]
    fn a_remote_grid_line_is_published_and_clicked_under_the_remote_blocks_key() {
        let mut log = ssh_log();
        log.context.server = true;
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;A;click_events=1;bt_remote=1.9.1\x07",
        );
        assert!(log.click_events);
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;g\x07"));
        feed(&mut log, b"\x1b]133;B;bt_remote=1.9.1\x07");
        let key = BlockKey::Remote {
            shell: shell(1),
            id: 1,
        };
        assert!(
            !log.publish_grid(&typed("ab"), &cells_of_ab(), 1, 1),
            "a local key"
        );
        assert!(log.publish_grid(&typed("ab"), &cells_of_ab(), key, 1));
        let input = log.suppressed_input().expect("the line is suppressed");
        assert!(input.grid && input.key() == key);
        assert!(log.grid_open());
        let point = DockPoint {
            index: 0,
            half: CellHalf::Left,
        };
        log.dock_selection = Some(DockSelection::new(
            SelectKind::Simple,
            point,
            point,
            &log.dock.buffer,
            false,
        ));
        assert_eq!(log.grid_click(), Some(cells_of_ab()[0]));
        // The remote `e`, `C` and the next prompt close it like the local ones.
        feed(&mut log, &remote_dock(1, 1, b"\x1b]8133;e\x07"));
        assert_eq!(log.grid_click(), None);
        assert!(!log.publish_grid(&typed("abc"), &cells_of_ab(), key, 2));
        // A server pane without the dock's gate reads nothing.
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;click_events=1;bt_remote=1.9.1\x07\x1b]133;B;bt_remote=1.9.1\x07",
        );
        assert!(
            !log.click_events,
            "not a server pane: the announcement is not taken"
        );
        assert!(!log.grid_open());
    }

    /// A remote command's `C` and `D` are its two edges; a second `C`, an
    /// `A` and a `B` are not, and no local mark ever is.
    #[test]
    fn a_remote_command_reports_its_two_edges_once() {
        let mut log = ssh_log();
        let edge = |log: &mut ShellLog, bytes: &[u8]| feed(log, bytes).remote_edge;
        assert!(!edge(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07"));
        assert!(!edge(&mut log, b"\x1b]133;B;bt_remote=1.9.1\x07"));
        assert!(edge(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07"), "C");
        assert!(
            !edge(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07"),
            "a second C is not a transition"
        );
        assert!(edge(&mut log, b"\x1b]133;D;0;bt_remote=1.9.1\x07"), "D");
        assert!(!edge(&mut log, b"\x1b]133;A;bt_remote=1.9.2\x07"));
        // The local marks keep their own notifications and never this one.
        let mut local = ShellLog::new(BLOCK_LOG_FLOOR);
        let outcome = feed(
            &mut local,
            b"\x1b]133;A;bt_block=1\x07\x1b]133;C\x07\x1b]133;D;0;bt_block=1\x07",
        );
        assert!(outcome.started && outcome.ended && outcome.prompt);
        assert!(!outcome.remote_edge);
    }

    /// What says a program is over, for the view protocol: the local `D` (an
    /// `ssh` is a local command, so its own `D` counts) and our remote shell's
    /// `D` — and no start, no prompt mark.
    #[test]
    fn the_ends_of_commands_are_told_apart_from_their_other_edges() {
        let ended = |log: &mut ShellLog, bytes: &[u8]| {
            let mut scanner = Scanner::new();
            let (mut local, mut remote) = (false, false);
            scanner.feed(bytes, |event| {
                let outcome = log.apply_scan_answering(event, 0);
                local |= outcome.ended;
                remote |= outcome.remote_ended;
            });
            (local, remote)
        };
        let mut log = ssh_log();
        for mark in [
            &b"\x1b]133;A;bt_remote=1.9.1\x07"[..],
            b"\x1b]133;B;bt_remote=1.9.1\x07",
            b"\x1b]133;C;bt_remote=1.9.1\x07",
        ] {
            assert_eq!(ended(&mut log, mark), (false, false), "{mark:?}");
        }
        assert_eq!(
            ended(&mut log, b"\x1b]133;D;0;bt_remote=1.9.1\x07"),
            (false, true),
            "our remote shell's D"
        );
        let mut local = ShellLog::new(BLOCK_LOG_FLOOR);
        assert_eq!(ended(&mut local, b"\x1b]133;C\x07"), (false, false));
        assert_eq!(
            ended(&mut local, b"\x1b]133;D;0;bt_block=1\x07"),
            (true, false),
            "the local D"
        );
    }

    /// What the stream writes is no observation (specification §10.3, §14): the end of a remote
    /// command is said to the view's conversation (`remote_ended`) in a pane that has a remote
    /// session, whatever shell and block the mark names, and ends nothing alone — the conversation
    /// hears it as half of an end. A guessed mark of another shell moves the trail; it must not hide
    /// the real shell's end behind it. The mark still reaches the blocks and the record as it did.
    #[test]
    fn a_remote_end_is_said_in_a_pane_with_a_remote_session_whatever_shell_and_block_it_names() {
        let heard = |log: &mut ShellLog, bytes: &[u8]| {
            let mut scanner = Scanner::new();
            let mut heard = false;
            scanner.feed(bytes, |event| {
                heard |= log.apply_scan_answering(event, 0).remote_ended;
            });
            heard
        };
        // A pane with no remote session has no program on another machine to end.
        let mut local = running_log();
        assert!(!heard(
            &mut local,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07"
        ));
        assert!(
            !heard(&mut local, b"\x1b]133;D;0;bt_remote=1.9.1\x07"),
            "a local session has no remote shell"
        );

        // A session with a remote shell: its `A`, `B` and `C` say nothing of an end, every `D` does.
        let mut log = ssh_log();
        for mark in [
            &b"\x1b]133;A;bt_remote=1.9.1\x07"[..],
            b"\x1b]133;B;bt_remote=1.9.1\x07",
            b"\x1b]133;C;bt_remote=1.9.1\x07",
        ] {
            assert!(!heard(&mut log, mark), "{mark:?}");
        }
        for (mark, why) in [
            (&b"\x1b]133;D;0;bt_remote=1.9.1\x07"[..], "the shell's own"),
            (b"\x1b]133;D;0;bt_remote=1.9.2\x07", "another block"),
            (b"\x1b]133;D;0;bt_remote=1.8.1\x07", "another shell"),
            (b"\x1b]133;D;0;bt_remote=2.9.1\x07", "another parent"),
        ] {
            assert!(heard(&mut log, mark), "{why}");
        }
        // A mark of another shell moved the trail to it: the real shell's end is heard all the same.
        let mut log = ssh_log();
        assert!(!heard(&mut log, b"\x1b]133;A;bt_remote=1.9.9\x07"));
        assert!(
            heard(&mut log, b"\x1b]133;D;139;bt_remote=1.9.1\x07"),
            "the shell that was moved away from"
        );
    }

    /// A prompt is being edited between its end (`B`) and the command's start
    /// (`C`); in a remote session it is the remote shell's prompt that counts.
    #[test]
    fn a_prompt_is_edited_between_its_end_and_the_commands_start() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert!(!log.prompt_editing(), "no marks, no prompt");
        let steps: [(&[u8], bool); 5] = [
            (b"\x1b]133;A;bt_block=1\x07", false),
            (b"\x1b]133;B\x07", true),
            (b"\x1b]133;C\x07", false),
            (b"\x1b]133;D;0;bt_block=1\x07", false),
            (b"\x1b]133;B\x07", true),
        ];
        for (bytes, editing) in steps {
            feed(&mut log, bytes);
            assert_eq!(log.prompt_editing(), editing, "{bytes:?}");
        }

        // `ssh` runs locally and the local shell is not at a prompt: the remote
        // shell's own marks say.
        let mut log = ssh_log();
        assert!(log.in_remote_session());
        assert!(!log.prompt_editing(), "the remote shell has not spoken");
        feed(&mut log, b"\x1b]133;B;bt_remote=1.9.1\x07");
        assert!(log.prompt_editing());
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        assert!(!log.prompt_editing());
        assert!(!ShellLog::new(BLOCK_LOG_FLOOR).in_remote_session());
    }

    /// Our shell on the server went at its prompt with no word (its terminal was ended, bateri
    /// taken off the server), its `ssh` ended, and the next `ssh` in the pane is a plain one to
    /// the same server, whose shell prints no marks. The old prompt is not where that `ssh` is:
    /// read as the prompt, it ignored the `hello` of every program started there, and they
    /// opened with no view.
    #[test]
    fn a_server_shell_that_went_at_its_prompt_is_not_the_prompt_of_the_next_ssh() {
        let mut log = ssh_log();
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07");
        feed(&mut log, b"\x1b]133;B;bt_remote=1.9.1\x07");
        assert!(log.prompt_editing() && log.at_prompt());
        // The `ssh` ends, and the next one starts.
        feed(&mut log, b"\x1b]133;D;1;bt_block=1\x07");
        feed(
            &mut log,
            b"\x1b]133;A;bt_block=2\x07\x1b]133;B\x07\x1b]133;C\x07",
        );
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert!(
            !log.prompt_editing(),
            "the shell that went is not this ssh's"
        );
        assert!(!log.at_prompt(), "nor are its keys the prompt's");
        // Our shell on the server speaks under this `ssh`: its prompt counts.
        feed(&mut log, b"\x1b]133;B;bt_remote=2.7.1\x07");
        assert!(log.prompt_editing() && log.at_prompt());
    }

    /// The other side of the rule above: a server's shell that is in front is the pane's present
    /// whatever block its pane runs under. A pane that shows a server's terminal again (bateri
    /// started after the Mac's, its own terminals gone) runs it as its first program (block 0),
    /// and the shell there was born under the `ssh` of another pane (`P` 5). Its prompt is a
    /// prompt, nothing of the pane's own (a program noted in front) moves it off it, and the
    /// command it runs is the running block, with its counter.
    #[test]
    fn a_server_shell_shown_again_by_a_new_pane_is_the_panes_present() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, &first_command_begun());
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        feed(&mut log, b"\x1b]133;A;bt_remote=5.9.4\x07");
        feed(&mut log, b"\x1b]133;B;bt_remote=5.9.4\x07");
        assert!(log.prompt_editing() && log.at_prompt());
        assert!(
            !log.program_in_front(None),
            "a remote session is no program here"
        );
        assert!(
            log.prompt_editing() && log.at_prompt(),
            "the server's prompt still stands"
        );
        feed(&mut log, b"\x1b]133;C;bt_remote=5.9.4\x07");
        assert!(!log.prompt_editing());
        assert!(
            log.running_blocks().remote.is_some(),
            "the server's command runs, and counts"
        );
    }

    /// A program hands the pane to a shell of its own for a while (an editor's
    /// "drop to a shell"), and that shell prints identity-less marks — the iTerm2
    /// integration its rc file loads, or fish 4's own. Its prompt is not ours: our
    /// command is open until our `D`, and the program the shell gives the pane back
    /// to is the one writing, however the inner shell ended (`exit`, or ⌃D, which
    /// prints no mark).
    #[test]
    fn a_shell_a_program_starts_does_not_make_its_prompt_ours() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07\x1b]133;B\x07");
        assert!(log.prompt_editing());
        feed(&mut log, b"\x1b]133;C\x07");
        assert!(!log.prompt_editing(), "our command runs");
        // The inner shell's first prompt, before anything marks the program as
        // reading the keyboard: the marks get through and move the phase.
        feed(&mut log, b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07");
        assert!(log.running_command().is_some(), "our command is still open");
        assert!(
            !log.prompt_editing(),
            "the inner shell's prompt is not ours"
        );
        // Our own prompt is again.
        feed(
            &mut log,
            b"\x1b]133;D;0;bt_block=1\x07\x1b]133;A;bt_block=2\x07\x1b]133;B\x07",
        );
        assert!(log.prompt_editing());
    }

    /// The ended commands' tallies: our identified `D` and our remote
    /// shell's, by code; an identity-less `D` (iTerm2's, before ours) and a
    /// code that could not be read count in neither.
    #[test]
    fn ended_commands_are_counted_by_their_code() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(
            &mut log,
            b"\x1b]133;A;bt_block=1\x07\x1b]133;C\x07\x1b]133;D;0\x07\
              \x1b]133;D;0;bt_block=1\x07\
              \x1b]133;A;bt_block=2\x07\x1b]133;C\x07\x1b]133;D;2;bt_block=2\x07\
              \x1b]133;A;bt_block=3\x07\x1b]133;C\x07\x1b]133;D;bt_block=3\x07",
        );
        assert_eq!(log.ends, Ends { ok: 1, failed: 1 });
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07\
              \x1b]133;D;130;bt_remote=1.9.1\x07",
        );
        assert_eq!(log.ends, Ends { ok: 0, failed: 1 }, "the remote one");
    }

    /// A command read one by one ([`crate::commands::command_state`]): a prompt, then running
    /// from its `C`, then ended with its code and duration — and still readable by its identity
    /// once a newer prompt has taken its place. Our remote shell's are told apart.
    #[test]
    fn a_command_is_a_prompt_then_runs_then_ends_with_its_code() {
        use crate::commands::{CommandPhase, command_state};
        let newest = |log: &ShellLog| {
            command_state(log, log.last_block().expect("a block")).expect("in the ledger")
        };
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut log, b"\x1b]133;A;bt_block=1\x07");
        assert_eq!(newest(&log).phase, CommandPhase::Prompt);
        feed(&mut log, b"\x1b]133;C\x07");
        let running = newest(&log);
        assert_eq!(
            (running.phase, running.remote),
            (CommandPhase::Running, false)
        );
        assert!(running.started.is_some(), "its start is stamped");
        feed(&mut log, b"\x1b]133;D;2;bt_block=1\x07");
        let done = newest(&log);
        assert_eq!(
            (done.phase, done.exit, done.id),
            (CommandPhase::Finished, Some(2), running.id)
        );
        assert!(done.elapsed.is_some());
        feed(&mut log, b"\x1b]133;A;bt_block=2\x07");
        assert_ne!(newest(&log).id, done.id);
        assert_eq!(
            command_state(&log, done.id.0).map(|state| state.exit),
            Some(Some(2)),
            "read again by its identity"
        );

        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07",
        );
        let remote = newest(&log);
        assert_eq!((remote.phase, remote.remote), (CommandPhase::Running, true));
    }

    /// The tab's "running": the local phase; in a remote session our remote
    /// shell's command alone — a plain ssh runs nothing — and only while its
    /// `ssh` block is the open command.
    #[test]
    fn running_is_the_local_phase_or_the_remote_shells_command() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert_eq!(log.running_for(), None, "no integration");
        let local = running_log();
        assert!(local.running_for().is_some(), "local C");

        // A plain ssh: the local `ssh` runs, the session is remote, nothing of
        // ours on the far end.
        log = ssh_log();
        assert_eq!(log.running_for(), None, "a plain ssh is a session");
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07",
        );
        assert!(log.running_for().is_some(), "the remote command runs");
        feed(&mut log, b"\x1b]133;D;0;bt_remote=1.9.1\x07");
        assert_eq!(log.running_for(), None, "and ends");
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.2\x07\x1b]133;C;bt_remote=1.9.2\x07",
        );
        // The connection drops: our `D` closes `ssh` and the remote trail,
        // left without its `D`, runs nothing any more.
        log.apply(Mark::CommandEnd {
            exit: Some(255),
            id: Some(1),
        });
        assert_eq!(log.running_for(), None, "the dropped connection");
    }

    /// The card's block: the remote shell's newest while its `ssh` runs,
    /// the local newest otherwise.
    #[test]
    fn the_newest_block_is_the_remote_ones_while_its_session_runs() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        assert_eq!(log.last_block(), None);
        log = ssh_log();
        assert_eq!(
            log.last_block(),
            Some(BlockKey::Local(1)),
            "no remote mark yet"
        );
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.4\x07\x1b]133;C;bt_remote=1.9.4\x07",
        );
        assert_eq!(
            log.last_block(),
            Some(BlockKey::Remote {
                shell: shell(1),
                id: 4
            })
        );
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.last_block(), Some(BlockKey::Local(1)), "ssh ended");
    }

    /// The server's ports are scanned under our remote shell only while it is the open `ssh`'s:
    /// not before it speaks, not once the `ssh` ended and not under the next one. Whatever block
    /// it was born under: a pane that shows a server's terminal again runs it as block 0.
    #[test]
    fn the_remote_shell_pid_is_known_only_under_its_open_ssh() {
        let mut log = ssh_log();
        assert_eq!(log.remote_shell_pid(), None, "no remote mark yet");
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.4\x07");
        assert_eq!(log.remote_shell_pid(), Some(9));
        let mut shown_again = ShellLog::new(BLOCK_LOG_FLOOR);
        feed(&mut shown_again, &first_command_begun());
        assert!(shown_again.set_remote(Some(&RemoteTarget::ssh("prod"))));
        feed(&mut shown_again, b"\x1b]133;A;bt_remote=7.9.4\x07");
        assert_eq!(
            shown_again.remote_shell_pid(),
            Some(9),
            "a shell born under another pane's block"
        );
        log.apply(Mark::CommandEnd {
            exit: Some(0),
            id: Some(1),
        });
        assert_eq!(log.remote_shell_pid(), None, "ssh ended");
        // The next `ssh` is a plain one: the shell heard under the last is not its.
        feed(
            &mut log,
            b"\x1b]133;A;bt_block=2\x07\x1b]133;B\x07\x1b]133;C\x07",
        );
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        assert_eq!(log.remote_shell_pid(), None, "the next ssh");
    }

    #[test]
    fn remote_blocks_get_stripes_and_counters_of_their_own() {
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07\
              \x1b]133;D;0;bt_remote=1.9.1\x07\x1b]133;A;bt_remote=1.9.2\x07\
              \x1b]133;C;bt_remote=1.9.2\x07\x1b]133;D;1;bt_remote=1.9.2\x07\
              \x1b]133;A;bt_remote=1.9.3\x07\x1b]133;C;bt_remote=1.9.3\x07",
        );
        let running = log.running_blocks();
        let key = |id| BlockKey::Remote {
            shell: shell(1),
            id,
        };
        assert_eq!(log.stripe(key(1), running), Some(Stripe::Success));
        assert_eq!(log.stripe(key(2), running), Some(Stripe::Error));
        assert_eq!(log.stripe(key(3), running), Some(Stripe::Running));
        assert!(log.duration(key(1), running).is_some());
        assert!(log.duration(key(3), running).is_some(), "the remote clock");
        // The local `rblock/1` and `block/1` are two blocks.
        assert_eq!(
            log.stripe(BlockKey::Local(1), running),
            Some(Stripe::Running),
            "the ssh command itself"
        );
    }

    #[test]
    fn a_remote_block_keeps_its_start_too() {
        let mut log = ssh_log();
        feed(&mut log, b"\x1b]133;A;bt_remote=1.9.1\x07");
        assert_eq!(
            log.remote.blocks.get(1),
            Some(Outcome::Pending { started: 0 })
        );
        let before = wall_secs();
        feed(&mut log, b"\x1b]133;C;bt_remote=1.9.1\x07");
        let after = wall_secs();
        let Some(Outcome::Pending { started }) = log.remote.blocks.get(1) else {
            panic!("the remote block is open: {:?}", log.remote.blocks.get(1));
        };
        assert!(
            started != 0 && (before..=after).contains(&started),
            "{before} ≤ {started} ≤ {after}"
        );
        feed(&mut log, b"\x1b]133;D;0;bt_remote=1.9.1\x07");
        assert!(matches!(
            log.remote.blocks.get(1),
            Some(Outcome::Finished { exit: Some(0), started: kept, .. }) if kept == started
        ));
    }

    #[test]
    fn our_local_d_ends_the_remote_clock_and_keeps_the_stripes() {
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07\
              \x1b]133;D;0;bt_remote=1.9.1\x07\x1b]133;A;bt_remote=1.9.2\x07\
              \x1b]133;C;bt_remote=1.9.2\x07",
        );
        // The connection dropped: no remote `D`, ours closes `P`.
        log.apply(our_end(255));
        assert_eq!(log.context.remote, None);
        let running = log.running_blocks();
        assert_eq!(running.remote, None, "no remote block runs any more");
        let key = |id| BlockKey::Remote {
            shell: shell(1),
            id,
        };
        assert_eq!(log.stripe(key(2), running), None, "unknown is not drawn");
        assert_eq!(log.duration(key(2), running), None, "no counter ticks");
        assert_eq!(
            log.stripe(key(1), running),
            Some(Stripe::Success),
            "the history keeps its stripes"
        );
        // The next local prompt does not erase them either.
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        assert_eq!(
            log.stripe(key(1), log.running_blocks()),
            Some(Stripe::Success)
        );
    }

    #[test]
    fn two_ssh_sessions_never_share_a_remote_block() {
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07\
              \x1b]133;D;0;bt_remote=1.9.1\x07",
        );
        log.apply(our_end(0));
        // The second ssh is local block 2; its server counts from 1 again.
        log.apply(Mark::PromptStart {
            id: Some(2),
            click_events: false,
        });
        log.apply(Mark::CommandStart);
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=2.9.1\x07\x1b]133;C;bt_remote=2.9.1\x07\
              \x1b]133;D;1;bt_remote=2.9.1\x07",
        );
        let running = log.running_blocks();
        assert_eq!(
            log.stripe(
                BlockKey::Remote {
                    shell: shell(2),
                    id: 1
                },
                running
            ),
            Some(Stripe::Error)
        );
        assert_eq!(
            log.stripe(
                BlockKey::Remote {
                    shell: shell(1),
                    id: 1
                },
                running
            ),
            None,
            "the old session's row is not painted with the new one's code"
        );
    }

    #[test]
    fn two_shells_under_one_ssh_command_are_two_trails() {
        // `ssh a; ssh b`: one local block, two servers counting from one. The
        // second shell's `rblock/1.9.1` must not reopen the first's `1.8.1`.
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.8.1\x07\x1b]133;C;bt_remote=1.8.1\x07\
              \x1b]133;D;0;bt_remote=1.8.1\x07\x1b]133;A;bt_remote=1.9.1\x07\
              \x1b]133;C;bt_remote=1.9.1\x07\x1b]133;D;1;bt_remote=1.9.1\x07",
        );
        let running = log.running_blocks();
        let first = BlockKey::Remote {
            shell: RemoteShell { parent: 1, pid: 8 },
            id: 1,
        };
        assert_eq!(log.stripe(first, running), None, "not repainted");
        assert_eq!(
            log.stripe(
                BlockKey::Remote {
                    shell: shell(1),
                    id: 1
                },
                running
            ),
            Some(Stripe::Error)
        );
    }

    #[test]
    fn a_remote_trail_runs_only_under_its_open_ssh() {
        // A remote block that ran when its `ssh` ended (the connection dropped, the terminal
        // went) never runs again: not at the local prompt, and not under the next `ssh`, a plain
        // one whose shell prints no marks to move the trail. No accent, no clock.
        let mut log = ssh_log();
        feed(
            &mut log,
            b"\x1b]133;A;bt_remote=1.9.1\x07\x1b]133;C;bt_remote=1.9.1\x07",
        );
        assert!(log.running_blocks().remote.is_some());
        let key = BlockKey::Remote {
            shell: shell(1),
            id: 1,
        };
        let stale = |log: &ShellLog, when: &str| {
            let running = log.running_blocks();
            assert_eq!(running.remote, None, "{when}");
            assert_eq!(log.stripe(key, running), None, "{when}");
            assert_eq!(log.duration(key, running), None, "{when}");
        };
        feed(&mut log, b"\x1b]133;D;255;bt_block=1\x07");
        stale(&log, "the ssh ended");
        feed(
            &mut log,
            b"\x1b]133;A;bt_block=2\x07\x1b]133;B\x07\x1b]133;C\x07",
        );
        assert!(log.set_remote(Some(&RemoteTarget::ssh("prod"))));
        stale(&log, "the next ssh");
    }

    #[test]
    fn the_remote_trail_follows_the_scrollback() {
        let mut log = ShellLog::new(BLOCK_LOG_FLOOR);
        log.set_scrollback(BLOCK_LOG_FLOOR * 2);
        assert_eq!(log.remote.blocks.capacity, BLOCK_LOG_FLOOR * 2);
    }

    // ─── the handover's state blob ──────────────────────────────────────

    /// **Wire (a), the shell → the terminal**: after an update
    /// the carried shell keeps running the **previous** version's script, so
    /// this bateri must read what that script printed. The stream below is
    /// frozen as the scripts in `assets/shell/` print it today — the local
    /// zsh's prompt, mirror, branch, capability, command and directory and
    /// the remote scripts' marks, bootstrap proof and fault. **The rule:**
    /// when a format changes, this fixture stays (it is the version before)
    /// and a new one is added next to it; it goes two versions later.
    #[test]
    fn the_previous_scripts_stream_still_reads() {
        let stream: &[u8] = b"\x1b]133;A;bt_block=5\x07\
            \x1b]8;;bateri://block/5\x07  \x1b]133;B\x07\
            \x1b]7;file:///Users/me/a%20b\x07\
            \x1b]8133;b;ZmVhdHVyZS94\x07\
            \x1b]8133;w\x07\
            \x1b]8133;u;6;;bHMgLWxh;;MCAyIGZnPWdyZWVu;bWFpbg==;ZWNobyBhCg==\x07\
            \x1b]8133;e\x07\
            \x1b]8;;\x07\x1b]133;C\x07\
            \x1b]8133;i;up;0123456789abcdef\x07\
            \x1b]133;A;bt_remote=5.4242.1\x07\x1b]8;;bateri://rblock/5.4242.1\x07\
            \x1b]8;;\x07\x1b]133;C;bt_remote=5.4242.1\x07\
            \x1b]133;D;3;bt_remote=5.4242.1\x07\
            \x1b]8133;f;shell\x07\
            \x1b]133;D;0;bt_block=5\x07";
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();
        scanner.feed(stream, |event| {
            seen.push(match event {
                ScanEvent::Mark(mark) => format!("mark {mark:?}"),
                ScanEvent::RemoteMark(remote) => format!(
                    "remote {}.{}.{} {:?}",
                    remote.shell.parent, remote.shell.pid, remote.id, remote.mark
                ),
                ScanEvent::Cwd { path, local } => format!("cwd {path} {local}"),
                ScanEvent::Dock(DockEvent::Update(state)) => {
                    assert_eq!(state.status, DockStatus::Live);
                    assert_eq!(
                        (
                            state.buffer.as_str(),
                            state.prebuffer.as_str(),
                            state.cursor
                        ),
                        ("ls -la", "echo a\n", 6)
                    );
                    assert!(state.insert_keymap, "`main` is an insert keymap");
                    let highlight = state.highlights.first().expect("a highlight");
                    assert_eq!((highlight.start, highlight.end), (0, 2));
                    assert!(highlight.style.fg.is_some());
                    "mirror".to_owned()
                }
                ScanEvent::Dock(DockEvent::End) => "end".to_owned(),
                ScanEvent::Dock(DockEvent::Branch { branch, .. }) => format!("branch {branch}"),
                ScanEvent::Dock(DockEvent::Editable) => "editable".to_owned(),
                ScanEvent::Dock(DockEvent::Grid) => "grid".to_owned(),
                ScanEvent::Dock(DockEvent::Unavailable(fault)) => format!("fault {fault:?}"),
                // The previous scripts print no identity on a dock event.
                ScanEvent::RemoteDock { .. } => "remote dock".to_owned(),
                ScanEvent::PasteOn => "paste".to_owned(),
                ScanEvent::RemoteSetup(fault) => format!("setup {}", fault.code()),
                ScanEvent::RemoteUp(nonce) => format!("up {nonce}"),
                ScanEvent::StatusQuery => "status?".to_owned(),
                ScanEvent::CellSizeQuery => "cell size?".to_owned(),
                ScanEvent::Status(report) => format!("status {report:?}"),
                ScanEvent::Progress(report) => format!("progress {report:?}"),
                ScanEvent::Notify(note) => format!("notify {note:?}"),
                ScanEvent::Complete { event, .. } => format!("complete {event:?}"),
            });
        });
        assert_eq!(
            seen,
            [
                "mark PromptStart { id: Some(5), click_events: false }",
                "mark PromptEnd",
                "cwd /Users/me/a b true",
                "branch feature/x",
                "editable",
                "mirror",
                "end",
                "mark CommandStart",
                "up 0123456789abcdef",
                "remote 5.4242.1 PromptStart { id: None, click_events: false }",
                "remote 5.4242.1 CommandStart",
                "remote 5.4242.1 CommandEnd { exit: Some(3), id: None }",
                "setup shell",
                "mark CommandEnd { exit: Some(0), id: Some(5) }",
            ]
        );
        // The anchors the prompt cells carry (read by the session's loops).
        assert_eq!(
            crate::session::block_key_for_tests("bateri://block/5"),
            Some((None, 5))
        );
        assert_eq!(
            crate::session::block_key_for_tests("bateri://rblock/5.4242.1"),
            Some((Some((5, 4242)), 1))
        );
    }
}
