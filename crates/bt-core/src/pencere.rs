//! A pane's desk for the view protocol: where a program that writes pencere
//! frames into its pane is heard and answered, and where the shell takes what
//! the conversation asks of the window.
//!
//! The rules of the protocol are the `pencere` crate's and are written once
//! there: who may open a view, which `open` is refused and why, which files of
//! a bundle are missing, what the view is told, what ends it. The crate does
//! no I/O and has no clock; this module is what a terminal supplies to it for
//! one pane — the stream, the source of unpredictable bytes, the store of
//! verified files, what can be seen of the pane, the theme — and where the
//! crate's answers go: bytes into the pane's input, everything else to the
//! shell, which owns the web view, the question to the person and the timers.
//!
//! **Why it is in the stream.** The program's `hello` is answered before the
//! reply to the `CSI c` its SDK writes right behind it (§5.2): that order is
//! only there if the `welcome` is written while the parser is still between the
//! two, which is the parser's thread and no other. A shell that read the
//! output later would reach the `CSI c` reply first. So a frame is taken in the
//! same place a kitty graphics command is: the parser hands the body of an
//! `ESC _ … ESC \` over, [`crate::graphics::Commands`] puts the frame together
//! (a message is several frames), and the message that ends is **parked** here
//! while the parser halts behind it.
//!
//! **Why it is outside the lock.** Under the `Term` lock only frames are put
//! together, each at most 4 KiB. What a message makes the crate do is not
//! cheap: a bundle's file is up to 8 MiB of base64 whose SHA-256 is checked,
//! and a manifest's JSON is read. The reader lets go of the lock and the lease
//! a frame waits for ([`Desk::settle`], from `settle_halt`), the crate takes
//! the message, and the bytes it writes go to the pane's input in the order
//! the crate made them; then the parser goes on. The lock order is `term` →
//! the desk's slots, a **leaf** that holds a push or a take and nothing else, so
//! the reverse order exists nowhere (what is observed of the pane — the shell's
//! log, the master's modes — is read before the conversation is locked, and the
//! wake is called after both are released).
//!
//! **What does not come in.** A stream with no desk (a replay into a bare `Term`, a
//! session opened without [`ViewOptions`]) skips the frames: the bytes are still the
//! parser's and the screen is the same, but nothing is heard or written — a replay must not
//! answer twice. The past of a terminal shown again ([`crate::Silence`]) is heard without
//! being answered, and the program is offered a restart instead (§10.7), which is what the
//! stream the old process had cannot give.
//!
//! **A known limit.** The scanner (OSC 133) has read the whole of a read by the
//! time the parser reaches a frame in it, so a command's end and a frame written
//! just before it can be seen in the opposite order. What the crate checks when it
//! hears a `hello` (the prompt is not being edited, the shell is not in the
//! foreground of the tty, the tty is raw) is read when the frame is heard, which
//! is what keeps a stale `hello` from being answered into the shell's input.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::mem;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ::pencere_host::frame::Message;
use ::pencere_host::session::{Config, Observed, Session as Conversation};
use ::pencere_host::theme::{Rgb, Theme as ViewTheme};
use ::pencere_host::token::Entropy;

pub use ::pencere_host::apps;
pub use ::pencere_host::bundle::{Digest, Store, Verified};
pub use ::pencere_host::carry;
pub use ::pencere_host::icon;
pub use ::pencere_host::message::{Here, HostInfo, Left, Listed, SUPPORTED_VERSIONS};
pub use ::pencere_host::sandbox::{
    Consent, Declared, Directive, Domain, Grant, Locality, Permission,
};
pub use ::pencere_host::session::{
    ATTACHED_SCHEME, Action, AttachedFiles, Dropped, Ended, Ending, Entry, EntryError, FetchError,
    FileError, FileGrant, FolderPage, MAX_BACKLOG, MAX_FILE_PIECE, MAX_OPEN_PLACES,
    MAX_OPEN_TRANSFERS, MAX_PENDING_MAKES, MAX_VIEW_MESSAGE, Offer, ReadError, Size, StageDir,
    StageError, State, ViewId, ViewKind, ViewStart, WEB_BRIDGE_VERSION, has_files,
};
pub use ::pencere_host::take::{Kind as TakeKind, Take};

use crate::color::{Theme, srgb_bytes};
use crate::flow::Flow;
use crate::session::{ChildPid, PtyOps};
use crate::shell::ShellLog;
use crate::wake::Wake;

/// What the pane does to throw away what its program left unread in the tty: from the master where
/// the system lets the master do it, by the terminal's owner where the pane has none
/// ([`pane_discard`]).
///
/// **Where the program ran is read when its view opens and kept**: by the time the discard
/// comes the shell has often said the command ended (`D` clears the remote session before the
/// view hears of it), and a program that ran on a server would be taken for one that ran here.
pub(crate) struct Discard {
    /// Whether the program of the pane runs on another machine, as the pane knows it now.
    elsewhere: Box<dyn Fn() -> bool + Send + Sync>,
    /// Throws the input away; `remote` is where the program ran.
    throw: Box<dyn Fn(bool) + Send + Sync>,
}

impl Discard {
    pub(crate) fn new(
        elsewhere: impl Fn() -> bool + Send + Sync + 'static,
        throw: impl Fn(bool) + Send + Sync + 'static,
    ) -> Self {
        Self {
            elsewhere: Box::new(elsewhere),
            throw: Box::new(throw),
        }
    }

    /// A discard of a pane whose program is always here and has nothing to throw away.
    #[cfg(test)]
    pub(crate) fn nothing() -> Self {
        Self::new(|| false, |_| {})
    }
}

/// What a pane asks of whoever keeps the server terminal it shows, to drop the input that
/// terminal's program has not read ([`ViewOptions::drop_shown`]). Called from the thread that
/// writes the pane's input, never blocks, and may be called when the pane shows no terminal a
/// server keeps (the owner then does nothing).
#[derive(Clone)]
pub struct DropShown(Arc<dyn Fn() + Send + Sync>);

impl DropShown {
    /// A request that calls `ask`.
    pub fn new(ask: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(ask))
    }

    fn ask(&self) {
        (self.0)();
    }
}

impl fmt::Debug for DropShown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DropShown(..)")
    }
}

/// The system's monospaced font list, as a CSS `font-family`: what a view is
/// given when nothing else is, and what every stack ends with ([`font_stack`]).
pub const DEFAULT_FONT_MONO: &str = "\"SF Mono\", Menlo, monospace";

/// The version of the Lua API a `lua` view is written against, the only one the application
/// opens: the prelude's `pencere.version`. A `lua` view has files beside the bundle
/// (`pencere.files`, specification §8.8 to §8.10): it is given the pictures its program attaches
/// and the files the person gives it.
pub const LUA_VERSION: &str = "0.1";

/// The kinds of view the application opens, each with the versions of its interface the
/// application speaks: what a pane lists in its session's `Config::views` and what `[apps]`
/// selects a release by (`apps::Manifest::select`). One list for both, so a program the app
/// takes in is one a pane opens.
pub fn offered_views() -> Vec<Offer> {
    vec![
        Offer::new(ViewKind::Lua, &[LUA_VERSION]),
        Offer::new(ViewKind::Web, &[WEB_BRIDGE_VERSION]),
    ]
}

/// The bytes the in-memory shelf keeps before the oldest go. A view's bundle is
/// at most 64 MiB (the protocol's limit), so one bundle always fits; the number is a
/// policy, not a measurement, for a pane opened with no store of its own.
const MEMORY_LIMIT: usize = 128 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The family a view shows: the one the person set (`[font] family`), or, when they set
/// none (or reset it to nothing), `app_default` — the family the app opens for its own grid
/// in that case, which is there only where the app's fonts are (`bt_gpu::app_default_family`;
/// `None` anywhere else). The grid and the view ask the same source, so a program's page is
/// not set in another font than the terminal around it. The value comes from the shell so
/// that this crate stays platformless and holds no family name of its own.
pub fn active_family<'a>(family: Option<&'a str>, app_default: Option<&'a str>) -> Option<&'a str> {
    family
        .filter(|name| !name.trim().is_empty())
        .or(app_default)
}

/// The font list a view gets for the family the person set and the app's default, in the
/// order the grid tries them: the family the person set, then the app's default (the grid
/// opens it when that family is not on this Mac, so the page falls to the same font), then
/// the system's. Each name loses the characters that would end its quotes; a name with
/// nothing left, or the default when it is the family again, is left out. No family and no
/// default is just the system's.
pub fn font_stack(family: Option<&str>, app_default: Option<&str>) -> String {
    let mut names: Vec<String> = Vec::new();
    for name in [family, app_default].into_iter().flatten() {
        let name: String = name
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '"' | '\'' | '\\' | ','))
            .collect();
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|kept| same_name(kept, name)) {
            names.push(name.to_owned());
        }
    }
    let mut stack: String = names.iter().map(|name| format!("\"{name}\", ")).collect();
    stack.push_str(DEFAULT_FONT_MONO);
    stack
}

/// Whether two family names are the same family: the font system matches them without
/// regard to case, so the page's list does too.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The time as the desk of a pane reads it: only for the moment the person asked the program to
/// quit ([`QUIT_WINDOW`]). The system's, unless a test lends its own.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl Clock {
    /// The system's clock.
    pub fn system() -> Self {
        Self(Arc::new(Instant::now))
    }

    /// A clock that tells the time `now` does.
    pub fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    fn now(&self) -> Instant {
        (self.0)()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Clock")
    }
}

/// What a pane is opened with to host views ([`crate::SessionOptions::views`]).
/// A pane opened without it hears no frame and answers none: its program falls
/// back to what it does when nothing answers.
#[derive(Clone, Debug)]
pub struct ViewOptions {
    /// The application's name and version: in the `welcome`.
    pub host: HostInfo,
    /// Where verified bundle files are kept, by digest.
    pub store: Shelf,
    /// The font list the view is given ([`font_stack`]).
    pub font_mono: String,
    /// The person's language and region (BCP 47), when known.
    pub locale: Option<String>,
    /// The person's time zone (IANA), when known.
    pub time_zone: Option<String>,
    /// Whether the person asked for less motion (the resolved setting), as a page is told.
    pub reduce_motion: bool,
    /// The pane's content area as the application knows it, in CSS pixels, which are
    /// points — the unit a view is told its container in. This crate has no scale to
    /// turn the grid's device pixels into them, so the application says; a pane it does
    /// not know the area of yet is `0 × 0`, and the view is told the real one
    /// ([`crate::Session::set_view_size`]) before it starts.
    pub size: Size,
    /// How to find the group the pane's shell leads ([`ShellGroup`]); `None` for a pane
    /// whose child is the shell itself, and [`ShellGroup::no_shell`] for one whose child is a
    /// program started in a shell's place.
    pub shell_group: Option<ShellGroup>,
    /// The most bytes a view that is a Lua script may be, when the application shows such views
    /// (it runs them in a sandbox of its own and draws them): the pane then offers the kind `lua`
    /// as well as `web` in its `welcome`. `None` for one that does not, whose panes leave it out
    /// of it and refuse such an `open`.
    pub native_entry_limit: Option<u64>,
    /// How the pane asks the keeper of the server terminal it shows to drop what that
    /// terminal's program has not read, when the program of a view ended on that server and the
    /// pane holds a terminal of its own that carries the bytes (a pane whose child is the pipe to
    /// the terminal). A pane that has no terminal of its own asks its owner through the stream
    /// ([`crate::PtyOps::drop_input`]); `None` for an application with no keeper.
    pub drop_shown: Option<DropShown>,
    /// The folder the pane's host keeps on the machine the program runs on, for the bytes of a
    /// file to cross through, when it is born (specification §8.11): the `welcome`s list `stage`
    /// and say where. A pane's program may move to another machine, and then the folder with it
    /// ([`crate::Session::offer_stage`]).
    pub stage: Option<StageDir>,
    /// The time the desk reads when the person asks the program to quit ([`Clock`]).
    pub clock: Clock,
}

impl ViewOptions {
    /// Options for an application named `name`, with an in-memory shelf and the
    /// system's font; the application sets the rest.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            host: HostInfo {
                name: name.into(),
                version: version.into(),
            },
            store: Shelf::in_memory(),
            font_mono: font_stack(None, None),
            locale: None,
            time_zone: None,
            reduce_motion: false,
            size: Size {
                width: 0,
                height: 0,
            },
            shell_group: None,
            native_entry_limit: None,
            drop_shown: None,
            stage: None,
            clock: Clock::system(),
        }
    }
}

/// How a pane finds the process group its shell leads, from the pid of the pane's child.
///
/// The child is the shell where the platform starts it directly. On macOS it is `login(1)`,
/// which forks the shell, so the group the terminal's foreground is compared with is a
/// child's, and finding it takes the process table, which this crate does not read: the
/// application hands the question down. `None` is "not known (yet)": `login` has not forked,
/// or the table could not be read.
#[derive(Clone)]
pub struct ShellGroup(Arc<dyn Fn(u32) -> Option<u32> + Send + Sync>);

impl ShellGroup {
    /// A finder: `find(child)` is the group the shell of the pane whose child is `child` leads.
    pub fn new(find: impl Fn(u32) -> Option<u32> + Send + Sync + 'static) -> Self {
        Self(Arc::new(find))
    }

    /// The finder of a pane that has no shell: its child is a program started in a shell's
    /// place, and the pane ends with it. That program leads the tty's foreground group itself,
    /// as a shell at its prompt does, so a pane that took its child for the shell would see "the
    /// shell in front" for as long as the program runs and never answer its `hello`. Here no
    /// group is found, ever: whether a shell is in front stays unknown, which stops nothing,
    /// and what tells the program from a tty that only echoes is the tty's modes, as in every
    /// pane.
    pub fn no_shell() -> Self {
        Self(Arc::new(|_| None))
    }
}

impl fmt::Debug for ShellGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShellGroup(..)")
    }
}

/// The group a pane's shell leads, found when first asked and kept: the shell is forked once
/// and keeps its group, and the process table is not asked on every frame.
struct Shell {
    find: Option<ShellGroup>,
    child: ChildPid,
    /// `0` for not found yet: no process group has that id.
    found: AtomicU32,
}

impl Shell {
    fn new(find: Option<ShellGroup>, child: ChildPid) -> Self {
        Self {
            find,
            child,
            found: AtomicU32::new(0),
        }
    }

    /// The group, or `None` when it cannot be told yet — which makes the check of the
    /// foreground unknown ([`observed`]), not failed.
    fn group(&self) -> Option<u32> {
        // A terminal that is still being started has no child to ask about yet.
        let child = self.child.get()?;
        let Some(find) = &self.find else {
            // The child is the shell, and a shell is the leader of its own group.
            return Some(child);
        };
        match self.found.load(Ordering::Acquire) {
            0 => {
                let group = (find.0)(child).filter(|group| *group > 0)?;
                self.found.store(group, Ordering::Release);
                Some(group)
            }
            group => Some(group),
        }
    }
}

/// A store that locks for itself: panes call it at once, and what takes a while in it — a
/// file written, read and checked — does not make a call for another file wait.
pub trait Shared: Send + Sync {
    /// Whether the store holds the file with this digest.
    fn contains(&self, digest: &Digest) -> bool;
    /// Keeps a verified file.
    fn insert(&self, file: Verified);
    /// The file with this digest.
    fn get(&self, digest: &Digest) -> Option<Arc<[u8]>>;
}

/// A [`Store`] that needs `&mut` made [`Shared`] by one lock around each call: for the
/// stores that are memory only and fast.
struct Locked<S>(Mutex<S>);

impl<S: Store + Send> Shared for Locked<S> {
    fn contains(&self, digest: &Digest) -> bool {
        lock(&self.0).contains(digest)
    }

    fn insert(&self, file: Verified) {
        lock(&self.0).insert(file);
    }

    fn get(&self, digest: &Digest) -> Option<Arc<[u8]>> {
        lock(&self.0).get(digest)
    }
}

/// A store of bundle files that panes share: the one the application opened
/// (on disk, with its own policy for how much it keeps) or an in-memory one.
/// Clones are the same store.
///
/// **No lock of its own** for a store that locks for itself ([`Shelf::shared`]): a
/// pane's `get`, which the web view waits for, is not held up by another's
/// `insert`, which writes up to 8 MiB. A store that needs `&mut` ([`Shelf::new`])
/// gets one lock for all the panes, held for a call. Every call runs off the main
/// thread (the reader's, or the file queue's).
#[derive(Clone)]
pub struct Shelf(Arc<dyn Shared>);

impl Shelf {
    /// A shelf over `store`, one lock around every call.
    pub fn new(store: impl Store + Send + 'static) -> Self {
        Self(Arc::new(Locked(Mutex::new(store))))
    }

    /// A shelf over a store that does its own locking.
    pub fn shared(store: impl Shared + 'static) -> Self {
        Self(Arc::new(store))
    }

    /// A shelf in memory, bounded by [`MEMORY_LIMIT`]: the oldest file goes
    /// first. For a pane opened with no store of its own, and for tests.
    pub fn in_memory() -> Self {
        Self::new(Bounded::new(MEMORY_LIMIT))
    }
}

impl Store for Shelf {
    fn contains(&self, digest: &Digest) -> bool {
        self.0.contains(digest)
    }

    fn insert(&mut self, file: Verified) {
        self.0.insert(file);
    }

    fn get(&self, digest: &Digest) -> Option<Arc<[u8]>> {
        self.0.get(digest)
    }
}

impl fmt::Debug for Shelf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Shelf(..)")
    }
}

/// The in-memory store: files by digest, the oldest dropped when `limit` bytes
/// are passed (a store may drop an entry at any time, §8.5).
struct Bounded {
    files: HashMap<Digest, Arc<[u8]>>,
    order: VecDeque<Digest>,
    total: usize,
    limit: usize,
}

impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            files: HashMap::new(),
            order: VecDeque::new(),
            total: 0,
            limit,
        }
    }
}

impl Store for Bounded {
    fn contains(&self, digest: &Digest) -> bool {
        self.files.contains_key(digest)
    }

    fn insert(&mut self, file: Verified) {
        let (digest, bytes) = file.into_parts();
        if self.files.contains_key(&digest) {
            return;
        }
        self.total += bytes.len();
        self.files.insert(digest, bytes.into());
        self.order.push_back(digest);
        // The file just kept is the last to go: a store that dropped it would
        // make the open it is for ask again, forever.
        while self.total > self.limit && self.order.len() > 1 {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(gone) = self.files.remove(&oldest) {
                self.total -= gone.len();
            }
        }
    }

    fn get(&self, digest: &Digest) -> Option<Arc<[u8]>> {
        self.files.get(digest).cloned()
    }
}

/// The source of the token's bytes: the operating system's, `getentropy`. The
/// token is the only thing between a stream anyone can write to and a view that
/// runs code on the person's machine, so there is no weaker fallback: if the
/// call fails the desk **opens no view** (`failed` is read after every message,
/// and opens are refused with `policy`), rather than issue a token that can
/// be guessed.
pub(crate) struct SystemEntropy {
    failed: Arc<AtomicBool>,
}

impl Entropy for SystemEntropy {
    fn token_bytes(&mut self) -> [u8; 16] {
        system_random().unwrap_or_else(|| {
            self.failed.store(true, Ordering::Release);
            [0u8; 16]
        })
    }
}

/// Sixteen unpredictable bytes from the operating system (`getentropy`); `None` if the call
/// fails. **The one place the application asks for them**: the token of an `open` and the
/// random name of a view's origin both come from here, so a source that cannot be trusted
/// is one fix and there is no second `unsafe` call to keep in step with it.
pub fn system_random() -> Option<[u8; 16]> {
    let mut bytes = [0u8; 16];
    // SAFETY: the pointer is valid for `bytes.len()` writes, and `getentropy`
    // takes up to 256 bytes at a time.
    let done = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } == 0;
    done.then_some(bytes)
}

/// The crate's conversation, as a pane has it.
pub(crate) type Conversing = Conversation<Shelf, SystemEntropy>;

/// What the pane is seen as, asked when a frame is heard
/// ([`pane_observer`]).
pub(crate) type Observer = Box<dyn Fn() -> Observed + Send + Sync>;

/// Whether the pane's shell holds the tty, asked when a shell integration mark says the command
/// finished ([`pane_foreground`]): `Some(false)` is a program in front.
pub(crate) type Foreground = Box<dyn Fn() -> Option<bool> + Send + Sync>;

/// The tty's two readings the hardening checks of the protocol use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tty {
    /// The tty's foreground process group, if the call gave one.
    foreground: Option<u32>,
    /// `ICANON` or `ECHO` is on: the state a program must have left (§4.9).
    canonical_or_echo: bool,
}

/// Reads the pane's tty from the master's copy: on macOS and Linux the master's
/// `tcgetattr` answers with the slave's flags — the program's — and
/// `tcgetpgrp` with the foreground group. `None` if the modes cannot be read.
fn read_tty(master: BorrowedFd<'_>) -> Option<Tty> {
    // SAFETY: an all-zero `termios` is a valid value of a plain C struct; the
    // call only writes it.
    let mut modes: libc::termios = unsafe { mem::zeroed() };
    // SAFETY: `master` is open for the call's duration and `modes` is a valid
    // out pointer.
    if unsafe { libc::tcgetattr(master.as_raw_fd(), &mut modes) } != 0 {
        return None;
    }
    // SAFETY: as above; the result is checked.
    let group = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    Some(Tty {
        // `-1`: the tty has no foreground group (yet, or any more).
        foreground: u32::try_from(group).ok().filter(|group| *group > 0),
        canonical_or_echo: modes.c_lflag & (libc::ICANON | libc::ECHO) != 0,
    })
}

/// What the protocol needs to know of a pane (§6.2, §6.5), from what was read
/// of it. On a pane in a remote session the tty is `ssh`'s, not the program's:
/// the two checks of the tty are skipped there (`None`), and the shell's own
/// marks stand. `shell` is the group the pane's shell leads, if it can be told:
/// when it cannot, whether the shell is in front is **unknown** (`None`), never
/// "no" — a check that said "no" for a shell that is in front would answer a
/// `hello` into its line editor.
fn observed(editing: bool, remote: bool, tty: Option<Tty>, shell: Option<u32>) -> Observed {
    let local = if remote { None } else { tty };
    Observed {
        prompt_editing: editing,
        // The moment of the frame, which the parser alone knows ([`Desk::park`]).
        alternate_screen: None,
        shell_in_foreground: shell_holds(local, shell),
        tty_canonical_or_echo: local.map(|tty| tty.canonical_or_echo),
    }
}

/// Whether the shell's group is the tty's foreground group; `None` when either cannot be told.
fn shell_holds(tty: Option<Tty>, shell: Option<u32>) -> Option<bool> {
    tty.and_then(|tty| tty.foreground)
        .zip(shell)
        .map(|(group, shell)| group == shell)
}

/// How a pane tells whether its shell holds the tty, for the end of a command the shell says in
/// the stream (specification §10.3: the mark counts when the foreground group is the shell's
/// again, and not while a command still holds the tty). Read as the observer reads the tty — the
/// master's copy, or a stream's owner by the program's pid — but **also in a remote session**:
/// there the group in front is `ssh`'s, and a mark of the local shell that arrives while `ssh` runs
/// is not the shell's. `None` when the group cannot be told, and the mark is then taken as it
/// was.
pub(crate) fn pane_foreground(
    master: Arc<Mutex<Option<File>>>,
    stream: Option<Arc<dyn PtyOps>>,
    child_pid: ChildPid,
    group: Option<ShellGroup>,
) -> Foreground {
    let leads = Shell::new(group, child_pid.clone());
    Box::new(move || {
        let tty = if let Some(ops) = &stream {
            child_pid
                .get()
                .and_then(|pid| ops.tty(pid))
                .map(|reading| Tty {
                    foreground: reading.foreground,
                    canonical_or_echo: reading.modes.canonical || reading.modes.echo,
                })
        } else {
            lock(&master)
                .as_ref()
                .and_then(|file| read_tty(file.as_fd()))
        };
        shell_holds(tty, leads.group())
    })
}

/// The observer of a pane: the shell's log for the prompt and the remote
/// session, the master's copy for the tty (a stream's own reading of it, by the
/// program's pid, where it has no master). Each is read with its own leaf lock
/// and none is held while another is taken. `child_pid` is the pid of the
/// pane's child, which `group` turns into the shell's group where the child is
/// not the shell (`login(1)` on macOS).
pub(crate) fn pane_observer(
    shell: Arc<Mutex<ShellLog>>,
    master: Arc<Mutex<Option<File>>>,
    stream: Option<Arc<dyn PtyOps>>,
    child_pid: ChildPid,
    group: Option<ShellGroup>,
) -> Observer {
    let leads = Shell::new(group, child_pid.clone());
    Box::new(move || {
        let (editing, remote) = {
            let log = lock(&shell);
            (log.prompt_editing(), log.in_remote_session())
        };
        let tty = if remote {
            None
        } else if let Some(ops) = &stream {
            // No master: the terminal is read from the outside, by the program's pid. The
            // frame being heard is the program writing, so the pid is its own.
            child_pid
                .get()
                .and_then(|pid| ops.tty(pid))
                .map(|reading| Tty {
                    foreground: reading.foreground,
                    canonical_or_echo: reading.modes.canonical || reading.modes.echo,
                })
        } else {
            lock(&master)
                .as_ref()
                .and_then(|file| read_tty(file.as_fd()))
        };
        observed(editing, remote, tty, leads.group())
    })
}

/// Throws away what the pane's program left unread in the tty, wherever the system lets it.
///
/// A pane that holds the master does it there (macOS: the master's `TCIFLUSH` is the input
/// queue the program reads; nowhere else is the master's flush the program's input). A pane
/// whose terminal is another process's — a stream of a terminal kablo keeps — holds no master
/// and asks the owner to drop the input of the terminal instead ([`PtyOps::drop_input`]),
/// which also reaches the server's terminal when the program ran on a server the pane shows.
///
/// A program that ran on a server is not in the tty this pane holds: the tty is the pipe's,
/// which passes on what it reads. A pane that holds a master of its own and shows a server's
/// terminal asks the keeper of that terminal to drop it (`drop_shown`), which the keeper does
/// behind what the pipe has passed on; one that cannot ask (a plain `ssh`, a pane with no
/// keeper) leaves it as it is. A tty whose queue none of this reaches is left as it is, and
/// what the module said and was not read stays a bound written down, not a promise.
pub(crate) fn pane_discard(
    shell: Arc<Mutex<ShellLog>>,
    master: Arc<Mutex<Option<File>>>,
    stream: Option<Arc<dyn PtyOps>>,
    drop_shown: Option<DropShown>,
) -> Discard {
    Discard::new(
        move || lock(&shell).in_remote_session(),
        move |remote| {
            if let Some(ops) = &stream {
                ops.drop_input(remote);
                return;
            }
            // A pane in a remote session has `ssh`'s tty: the program is elsewhere.
            if remote {
                if let Some(drop) = &drop_shown {
                    drop.ask();
                }
                return;
            }
            #[cfg(target_os = "macos")]
            if let Some(file) = lock(&master).as_ref() {
                // SAFETY: `tcflush` takes an open descriptor and nothing else; the file is held
                // open for the call by the lock.
                unsafe { libc::tcflush(file.as_raw_fd(), libc::TCIFLUSH) };
            }
            #[cfg(not(target_os = "macos"))]
            let _ = &master;
        },
    )
}

/// The terminal's look as the view is given it: the roles come from the
/// theme's own values and its own rules — the dim role, the accent, the
/// separator's step toward the background — and none is computed again here.
/// `font_mono` is a CSS font list ([`font_stack`]).
pub(crate) fn view_theme(theme: &Theme, font_mono: &str) -> ViewTheme {
    let role = |hex: u32| {
        let [r, g, b] = srgb_bytes(hex);
        Rgb(r, g, b)
    };
    let [r, g, b] = theme.background_srgb();
    let mut view = ViewTheme::new(Rgb(r, g, b), role(theme.foreground), font_mono);
    let [r, g, b] = theme.separator_srgb();
    view.dim = Some(role(theme.dim));
    view.accent = Some(role(theme.accent));
    // The theme has a cursor role of its own; a page told none would be given the accent, the
    // colour of the running command's stripe and not the caret's.
    view.cursor = Some(role(theme.cursor));
    view.border = Some(Rgb(r, g, b));
    view.success = Some(role(theme.success));
    view.error = Some(role(theme.error));
    view.warning = Some(role(theme.warning));
    view.info = Some(role(theme.info));
    // The sixteen colours of the palette and the selection are the theme's own too: a page
    // that draws a syntax or a status in the terminal's colours gets the ones the grid does.
    view.selection = Some(role(theme.selection));
    view.ansi = Some(theme.ansi.map(role));
    view
}

/// Whether the conversation is somewhere the shell must put a deadline on: an
/// `open` that waits for its files or the person. The crate has no clock
/// ([`crate::Session::view_wait_over`] is what the shell calls when the wait it
/// chose runs out), so it is the shell that has to know a wait has begun.
fn waits(state: State) -> bool {
    matches!(state, State::Opening)
}

/// Whether a view is opening or open: the only states a mark of the stream or the person's ⌃C can
/// end it in (an offer has no view to end, and a program that ended has none).
fn lives(state: State) -> bool {
    matches!(state, State::Opening | State::Open)
}

/// The slot a pane's conversation is kept in. See the module's documentation.
///
/// Two leaf locks, so that the heavy work is never in the way of the cheap:
/// `inner` holds the conversation while a message is handled (a file's digest
/// is checked there, and a main-thread call such as a message from the view
/// waits for it), `slots` holds only what is handed from one thread to the
/// other — the parked messages and the shell's actions — and is never held
/// while anything is computed. The order is `inner` → `slots`, and nothing
/// takes `inner` while holding `slots`.
pub(crate) struct Desk {
    inner: Mutex<Inner>,
    slots: Mutex<Slots>,
    /// Told when the shell has something to take ([`Wake::view_changed`]).
    wake: Arc<dyn Wake>,
    observer: Observer,
    /// Whether the shell holds the tty ([`pane_foreground`]).
    foreground: Foreground,
    /// The token's source failed ([`SystemEntropy`]): no view opens.
    entropy_failed: Arc<AtomicBool>,
    /// What passes between the program and the module of its view, and how fast.
    flow: Flow,
    /// Throws away the input the program of the pane left unread.
    discard: Discard,
    /// The program of the view runs on another machine: read when the view opened
    /// ([`Discard`]).
    elsewhere: AtomicBool,
    /// What the running view was opened as, for the pane's name ([`Desk::named`]). A leaf lock:
    /// the name is read for every tab the bar draws, and `inner` can be busy with a file.
    named: Mutex<Option<Named>>,
    /// Whose word the terminal's title is ([`Desk::title_said`]). A leaf lock, as [`Self::named`].
    titled: Mutex<Titled>,
    /// The time ([`QUIT_WINDOW`]).
    clock: Clock,
}

/// Whose word the terminal's title is while a view runs ([`Desk::title_said`]).
#[derive(Debug, Default)]
struct Titled {
    /// The program has set it since it asked for its view.
    said: bool,
    /// The title that stood when it first did: the shell's, which comes back when the program
    /// gives the title back (`CSI 23 t` sends it like any title).
    stood: Option<String>,
}

/// What a running view was opened as ([`Desk::named`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    /// What the program calls itself.
    pub(crate) program: Option<String>,
    /// What it called the view when it opened it.
    pub(crate) title: Option<String>,
}

/// How long after the person asked the program to quit an end mark that the host cannot check
/// counts as the program's answer to it. The person's ⌃C is the one thing a stream cannot make, and
/// a program that survived it (ignored it, or took it for a key) is alive: what it prints after the
/// moment has passed is its own words, and ends nothing.
pub(crate) const QUIT_WINDOW: Duration = Duration::from_secs(5);

/// What has been said of the end of the program of the view, and what the person asked of it. A mark
/// in the stream is as writable as a `bye` without its token (§10.3, §14), so a mark ends no view
/// that the host has no observation of its own to believe it by; it is half of an end, and the
/// person's ⌃C the other half. Kept with the conversation, and forgotten when no view is opening or
/// open (a program that says hello again, a view that ended): what was said of one program is
/// nothing to the next.
#[derive(Default)]
struct Ends {
    /// A local `D` came while a program held the tty (the shell's group was not in front): the
    /// shell's next prompt with the tty back is the program's end. It is no half of an end of the
    /// person's: a program in front, alive, can write it.
    pending: bool,
    /// An end the host could not check: a remote shell's `D`, or a local one of a tty that could
    /// not be read. With the person's ⌃C after it, or within [`QUIT_WINDOW`] before it, the view ends.
    said: bool,
    /// When the person last asked the program to quit and no end had been said.
    quit_asked_at: Option<Instant>,
}

struct Inner {
    conversation: Conversing,
    /// The font list the view is given.
    font_mono: String,
    /// The theme the view was last given.
    theme: Theme,
    /// What was said of the end of the program, and what the person asked ([`Ends`]).
    ends: Ends,
    /// What the program of the view that runs calls itself (`ViewStart::program`), as the
    /// session cleaned it: the name a link is handed to a program by ([`Desk::hosted`]). `None`
    /// while no view runs.
    program: Option<String>,
    /// A view was opening or open when the actions were last taken out ([`lives`]).
    lived: bool,
}

/// The program of the view that runs, as a terminal looks for the one to hand something to
/// ([`Desk::hosted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hosted {
    /// What the program calls itself.
    pub program: Option<String>,
    /// What it said it takes while it runs, each kind once (`takes` of its `open`).
    pub takes: Vec<TakeKind>,
}

struct Slots {
    /// The messages the parser parked, with whether the pane was on the
    /// alternate screen where each one ended. The parser halts behind each, so
    /// there is one at a time.
    parked: VecDeque<(Message, bool)>,
    /// What the shell is to do, in order: everything the conversation asked
    /// that is not bytes for the program.
    views: Vec<Action>,
    /// The conversation is in a state the shell sets a deadline for
    /// ([`waits`]), as the shell was last told: each edge of it is news.
    waiting: bool,
    /// A module that was told its program cannot take more may say again: the shell has not
    /// been through it yet.
    room: bool,
}

impl Desk {
    /// The desk of a pane with `options` (its content area in CSS pixels
    /// among them) and the opening `theme`.
    pub(crate) fn new(
        options: ViewOptions,
        theme: Theme,
        wake: Arc<dyn Wake>,
        observer: Observer,
        foreground: Foreground,
        flow: Flow,
        discard: Discard,
    ) -> Self {
        let failed = Arc::new(AtomicBool::new(false));
        let ViewOptions {
            host,
            store,
            font_mono,
            locale,
            time_zone,
            reduce_motion,
            size,
            // The observer's: how it finds the shell is [`pane_observer`]'s.
            shell_group: _,
            native_entry_limit,
            // The pane's discard: the session gives it to [`pane_discard`].
            drop_shown: _,
            stage,
            clock,
        } = options;
        let mut config = Config::new(host, view_theme(&theme, &font_mono), size);
        // The kinds of view this pane opens, each with the versions of its interface the
        // application speaks: the page of a script, when the application can run one, and the
        // web view. The program's `hello` lists what it can
        // show and the `welcome` keeps what both sides have, in the program's order.
        if let Some(limit) = native_entry_limit {
            config.views = offered_views();
            config.native_entry_limit = limit;
        }
        config.view.locale = locale;
        config.view.time_zone = time_zone;
        config.view.reduce_motion = reduce_motion;
        let entropy = SystemEntropy {
            failed: Arc::clone(&failed),
        };
        let mut conversation = Conversation::new(config, store, entropy);
        conversation.offer_stage(stage);
        // The host can show where a way ends (§4.10), for the browsers of a page: a program that
        // wants one says so, and one that does not is not told.
        conversation.offer_probe(true);
        // A folder an application is promised of a drag out of a view (§8.12): the pane builds the
        // tree the program says, in a hidden folder beside where the application asked for it.
        conversation.offer_folder_write(true);
        // Which programs run on one machine is the programs' to prove (§4.11), and the path of
        // what the person carried from one view to another is asked of the program that has it
        // (§8.13): the terminal decides on both what it does with a drag between two panes.
        conversation.offer_here(true);
        conversation.offer_lend(true);
        // A folder the person gives the view (a drop, a paste) is a handle the program lists a page
        // at a time and opens the files of (§8.14): the pane walks it, never following a link.
        conversation.offer_folder_read(true);
        Self {
            inner: Mutex::new(Inner {
                conversation,
                font_mono,
                theme,
                ends: Ends::default(),
                program: None,
                lived: false,
            }),
            slots: Mutex::new(Slots {
                parked: VecDeque::new(),
                views: Vec::new(),
                waiting: false,
                room: false,
            }),
            wake,
            observer,
            foreground,
            entropy_failed: failed,
            flow,
            discard,
            elsewhere: AtomicBool::new(false),
            named: Mutex::new(None),
            titled: Mutex::new(Titled::default()),
            clock,
        }
    }

    /// Parks a message the parser has just ended, with whether the pane was on
    /// the alternate screen where it ended. Under the `Term` lock: a push
    /// and nothing else.
    pub(crate) fn park(&self, message: Message, alternate: bool) {
        lock(&self.slots).parked.push_back((message, alternate));
    }

    /// Hears what the parser parked, with the lock and the lease let go: the
    /// crate's answer to each, in order, goes to `write` (the pane's input) and
    /// what is for the shell is kept for it.
    pub(crate) fn settle(&self, write: impl Fn(Vec<u8>)) {
        let parked = mem::take(&mut lock(&self.slots).parked);
        if parked.is_empty() {
            return;
        }
        // Read with no slot held ([`pane_observer`]'s leaf locks).
        let seen = (self.observer)();
        let (writes, notify) = {
            let mut inner = lock(&self.inner);
            for (message, alternate) in parked {
                // Before each message, not only after: a `hello` that issued a
                // token from a failed source must not have its `open` heard
                // as if the token were sound, however the messages are batched.
                self.close_if_unsafe(&mut inner);
                inner.conversation.observe(Observed {
                    alternate_screen: Some(alternate),
                    ..seen
                });
                inner.conversation.message(message);
            }
            self.drain(&mut inner)
        };
        // What is heard while the terminal is not there is answered to nobody, and may be from a
        // moment that has passed: a connection that comes back brings the `bye` of a program that
        // is gone by now, whose answer would be typed at the shell in its place.
        let writes = if self.flow.words_held() {
            Vec::new()
        } else {
            writes
        };
        self.deliver(writes, notify, write);
    }

    /// Runs `act` on the conversation, then does what it asked: bytes to
    /// `write`, the rest for the shell.
    pub(crate) fn apply<R>(
        &self,
        write: impl Fn(Vec<u8>),
        act: impl FnOnce(&mut Conversing) -> R,
    ) -> R {
        let (result, writes, notify) = {
            let mut inner = lock(&self.inner);
            let result = act(&mut inner.conversation);
            let (writes, notify) = self.drain(&mut inner);
            (result, writes, notify)
        };
        self.deliver(writes, notify, write);
        result
    }

    /// As [`Self::apply`], for what the view's side can end the view by: the person closing it, the
    /// page's own `close` or its failure, a program that does not read. If the view was open when
    /// the stream said the program's command ended (a mark the host could not check, [`Ends`]), the
    /// program is taken to be gone and the view ends as its end does: the `closed` the conversation
    /// would write is not written (it would be typed at the shell's prompt, or the server's), the
    /// conversation is the program's ended, and what the program left unread is thrown away. The
    /// words of the page before that are not held back for it: the mark may be a lie, and a page
    /// whose program is alive must not freeze on it.
    pub(crate) fn apply_closing<R>(
        &self,
        write: impl Fn(Vec<u8>),
        act: impl FnOnce(&mut Conversing) -> R,
    ) -> R {
        let (result, writes, notify, gone) = {
            let mut inner = lock(&self.inner);
            let said = lives(inner.conversation.state()) && inner.ends.said;
            let result = act(&mut inner.conversation);
            let gone = said && !lives(inner.conversation.state());
            if gone {
                inner.conversation.program_ended();
            }
            let (mut writes, notify) = self.drain(&mut inner);
            if gone {
                writes.clear();
            }
            (result, writes, notify, gone)
        };
        self.deliver(writes, notify, write);
        if gone {
            self.flow.interrupt();
            if self.flow.module_was_written() {
                self.throw_away();
            }
        }
        result
    }

    /// The person closes the view ([`Self::apply_closing`]).
    pub(crate) fn close_view(&self, write: impl Fn(Vec<u8>)) {
        self.apply_closing(write, Conversing::close_view);
    }

    /// Hands the message of a web page to the conversation (the page's bridge, specification
    /// §9.4): one of the six view messages is written to the program as a `msg`, unread, and
    /// one of the host's own — `context`, `close`, `link` — is answered here. Nothing is
    /// waited for after it: a call the program does not answer is the page's to give up.
    ///
    /// **What the page said goes to `module`, the lane the words of a module take; what the
    /// conversation says of its own goes to `keys`.** The page's `msg` is written while the view is
    /// open and nothing else the conversation writes for a page message is: `close` ends the
    /// view and the program is told `closed`, which is the protocol's word and not the page's.
    /// A word of the page after the view has ended would be typed at the shell that reads the tty
    /// next, so it must be refused by the same gate as a module's.
    pub(crate) fn view_message(
        &self,
        text: &str,
        keys: impl Fn(Vec<u8>),
        module: impl Fn(Vec<u8>),
    ) {
        let said = Cell::new(false);
        self.apply_closing(
            |bytes| {
                if said.get() {
                    module(bytes);
                } else {
                    keys(bytes);
                }
            },
            |conversation| {
                conversation.view_message(text);
                said.set(conversation.state() == State::Open);
            },
        );
    }

    /// The `context` a web page is told now, as JSON text, if a page is open
    /// ([`Conversing::page_context`]).
    pub(crate) fn page_context(&self) -> Option<String> {
        lock(&self.inner).conversation.page_context()
    }

    /// What the view that runs was opened as, and whether the terminal's title is the program's own
    /// word of it since. `None` while no view runs.
    pub(crate) fn named(&self) -> Option<(Named, bool)> {
        let named = lock(&self.named).clone()?;
        Some((named, lock(&self.titled).said))
    }

    /// The terminal's title was set, from `before` to `now`; none is one taken back, and so is the
    /// one that stood before the program's first coming again (the title stack gave it back).
    /// Whether that is news of the running view's name even where the title reads as it did: the
    /// program may say the very words the shell had put there. Called under the `Term` lock.
    pub(crate) fn title_said(&self, before: Option<&str>, now: Option<&str>) -> bool {
        let changed = {
            let mut titled = lock(&self.titled);
            let said = match now {
                None => false,
                Some(_) if !titled.said => {
                    titled.stood = before.map(str::to_owned);
                    true
                }
                Some(_) => before == now || titled.stood.as_deref() != now,
            };
            mem::replace(&mut titled.said, said) != said
        };
        changed && lock(&self.named).is_some()
    }

    /// The program of the view that runs and what it takes while it runs; `None` while no view
    /// runs or the program takes nothing (a program that does not say is not sent anything).
    pub(crate) fn hosted(&self) -> Option<Hosted> {
        let inner = lock(&self.inner);
        let takes = inner.conversation.takes();
        (!takes.is_empty()).then(|| Hosted {
            program: inner.program.clone(),
            takes: takes.to_vec(),
        })
    }

    /// Hands the program `take` ([`Conversing::hand_over`]): the bytes go to the program through
    /// `write`, as every message the host sends does. Whether anything was written: `false` for a
    /// program that did not say it takes that kind, and for a view that does not run.
    pub(crate) fn hand_over(&self, take: &Take, write: impl Fn(Vec<u8>)) -> bool {
        let (writes, notify, sent) = {
            let mut inner = lock(&self.inner);
            let sent = inner.conversation.hand_over(take).is_some();
            let (writes, notify) = self.drain(&mut inner);
            (writes, notify, sent)
        };
        self.deliver(writes, notify, write);
        sent
    }

    /// The table of the files the views of the conversation have attached
    /// ([`Conversing::attached_files`]): a clone of the shared table, which takes no more than
    /// the desk's lock and delivers nothing.
    pub(crate) fn attached_files(&self) -> AttachedFiles {
        lock(&self.inner).conversation.attached_files()
    }

    /// The shell page's frame has loaded: the page is told the `context` it starts with
    /// (specification §9.5), the current one, **as one more thing for it to take**, behind
    /// what is already waiting and counted as the rest is — not a call that goes round the
    /// queue, which a message told a moment before could pass.
    pub(crate) fn page_loaded(&self) {
        let Some(text) = self.page_context() else {
            return;
        };
        self.flow.heard(Flow::size(&text));
        let notify = {
            let mut slots = lock(&self.slots);
            let first = slots.views.is_empty();
            slots.views.push(Action::ToView(text));
            first
        };
        if notify {
            self.wake.view_changed();
        }
    }

    /// A message of the script of a Lua view, for the program: written only while
    /// that view is open ([`Conversing::module_message`]), to `module`, the lane the words of a
    /// module take and the same gate as every other word to the program. What the conversation
    /// says of its own goes to `keys`: a message over the size one may have ends the view as a
    /// failure and the program is told `closed`, a word of the protocol and not of the module,
    /// which the lane the module's words take would drop with the view's own. Whether the
    /// message was written.
    pub(crate) fn module_message(
        &self,
        text: &str,
        keys: impl Fn(Vec<u8>),
        module: impl Fn(Vec<u8>),
    ) -> bool {
        self.module_apply(keys, module, |conversation| {
            conversation.module_message(text)
        })
    }

    /// Runs `act` on the conversation as a thing the view's side did, and writes what it says:
    /// the words of the conversation go to `module`, the lane the words of a module take, while
    /// the view is open after `act`, and to `keys` when `act` ended it (the protocol's own words
    /// are not the module's, and the lane the module's words take would drop them with the
    /// view's).
    pub(crate) fn module_apply<R>(
        &self,
        keys: impl Fn(Vec<u8>),
        module: impl Fn(Vec<u8>),
        act: impl FnOnce(&mut Conversing) -> R,
    ) -> R {
        let said = Cell::new(false);
        self.apply_closing(
            |bytes| {
                if said.get() {
                    module(bytes);
                } else {
                    keys(bytes);
                }
            },
            |conversation| {
                let result = act(conversation);
                said.set(conversation.state() == State::Open);
                result
            },
        )
    }

    /// Whether the program of the pane is the one reading the tty: the rule a `hello` is answered
    /// by (§6.2), the other way round. A shell back in front, a tty that echoes, a prompt being
    /// edited: something else reads, and the module's words are not for it.
    fn program_may_read(&self) -> bool {
        let seen = (self.observer)();
        !(seen.prompt_editing
            || seen.shell_in_foreground == Some(true)
            || seen.tty_canonical_or_echo == Some(true))
    }

    /// Asked by the writer before it writes (more of) a frame of the module's: whether the
    /// program is still the reader. If not — the program died with no `bye` and no word from the
    /// shell yet — the module's words are given up for good and what the program left unread is
    /// thrown away, as if its end had been announced. Without this a page that goes on saying
    /// things would feed the shell that took the tty back.
    pub(crate) fn module_may_go(&self) -> bool {
        if self.program_may_read() {
            return true;
        }
        self.flow.interrupt();
        if self.flow.module_was_written() {
            self.throw_away();
        }
        false
    }

    /// Throws away what the program left unread, where it ran.
    fn throw_away(&self) {
        (self.discard.throw)(self.elsewhere.load(Ordering::Acquire));
    }

    /// The shell's own mark says the command finished (§10.3: OSC 133 `D`, local). The mark is as
    /// writable as a `bye` without its token — a file shown with `cat`, a line of a log, the program
    /// itself — so it ends the program only against the host's own observation: when the tty's
    /// foreground group is the shell's again. While a program holds the tty it is not the shell's
    /// end and nothing of the person's can make it one: it is kept only for the shell's next prompt
    /// with the tty ([`Self::prompt_shown`]); program in front or not, ⌃C is the program's. When the
    /// tty cannot be read the mark is only said ([`Self::note_end_said`]).
    /// The blocks, the dock and the record of the session took the mark as they did.
    pub(crate) fn command_ended(&self, write: impl Fn(Vec<u8>)) {
        match (self.foreground)() {
            Some(true) => self.program_ended(write),
            Some(false) => {
                self.judge(|ends, _| {
                    ends.pending = true;
                    false
                });
            }
            None => self.note_end_said(write),
        }
    }

    /// The stream said that the command finished, and the host has no observation of its own to
    /// believe it by (a remote shell has no process group to look at; a tty that cannot be read).
    /// The view does not end for it alone, whatever the mark is like. It ends when the person's ⌃C
    /// came a moment before it ([`QUIT_WINDOW`]: the person asked the program to quit, and the shell
    /// says it did), or after it ([`Self::note_quit_asked`]); otherwise the mark is kept, and the
    /// person's next ⌃C ends it. Or by the program's `bye`, its transport ending or the person
    /// closing it. A program that survived the person's ⌃C and prints a mark later ends nothing.
    pub(crate) fn note_end_said(&self, write: impl Fn(Vec<u8>)) {
        let ended = self.judge(|ends, now| {
            if ends
                .quit_asked_at
                .is_some_and(|at| now.saturating_duration_since(at) <= QUIT_WINDOW)
            {
                return true;
            }
            ends.said = true;
            false
        });
        if ended {
            self.program_ended(write);
        }
    }

    /// The person asked the program to quit: ⌃C, ⌃\ or ⌃Z in the view, or the header's Quit.
    /// With the end of the command said ([`Self::note_end_said`]) the program is gone, and the
    /// view ends without a byte more for it; without, the signal is only the program's to take,
    /// and the moment is kept for the mark the shell says next ([`QUIT_WINDOW`]).
    pub(crate) fn note_quit_asked(&self, write: impl Fn(Vec<u8>)) {
        let ended = self.judge(|ends, now| {
            if ends.said {
                return true;
            }
            ends.quit_asked_at = Some(now);
            false
        });
        if ended {
            self.program_ended(write);
        }
    }

    /// The shell showed its prompt (the local `A` of our shell). With the end of the command said
    /// before it while a program held the tty, and the tty the shell's again, the program is over:
    /// a `precmd` hook that wrote its `D` before the shell had the tty back is not an observation,
    /// and this is. A group that cannot be told, or a program that still holds the tty, ends
    /// nothing.
    pub(crate) fn prompt_shown(&self, write: impl Fn(Vec<u8>)) {
        if !self.judge(|ends, _| ends.pending) {
            return;
        }
        if (self.foreground)() == Some(true) {
            self.program_ended(write);
        }
    }

    /// Runs `decide` on what was said of the end of the program, if a view is opening or open (an
    /// offer has no view to end, and what is said then is nobody's); whether it says the view ends.
    fn judge(&self, decide: impl FnOnce(&mut Ends, Instant) -> bool) -> bool {
        let mut inner = lock(&self.inner);
        if !lives(inner.conversation.state()) {
            return false;
        }
        decide(&mut inner.ends, self.clock.now())
    }

    /// The program ended (§10.3): the command's `D`, or the child's exit.
    ///
    /// The program can no longer be the reader of what the module said: not a byte more of it is
    /// written, the frame under way is given up, and what the module said that the program had
    /// not read — in the tty's queue, where the next reader of the tty would find it — is thrown
    /// away. The caller is the loop that writes, or the main thread (the person's ⌃C that
    /// completes an end, a view that is closed after the end was said): either way the gate a word
    /// of the module passes is shut first ([`Flow::interrupt`]), so nothing of it is written
    /// between the gate and the discard. A frame under way may be half written, and only in the
    /// view that closes: what the program had not read of it is thrown away.
    pub(crate) fn program_ended(&self, write: impl Fn(Vec<u8>)) {
        self.flow.interrupt();
        self.apply(write, Conversing::program_ended);
        if self.flow.module_was_written() {
            self.throw_away();
        }
    }

    /// Starts the view again, with what the pane is seen as now: the crate
    /// offers the program a restart only if the checks of §6.2 pass. `program_in_front`: the
    /// server has just said so, which is newer than the shell's marks. Those may be on their way
    /// through a picture of the screen, whose prompt is over in a moment, and an offer that does
    /// not go out leaves a view torn down with nothing to bring it back.
    pub(crate) fn restart(&self, program_in_front: bool, write: impl Fn(Vec<u8>)) {
        let mut seen = (self.observer)();
        seen.prompt_editing &= !program_in_front;
        self.apply(write, |conversation| {
            conversation.observe(seen);
            conversation.restart();
        });
    }

    /// The terminal's look changed. The font list stays what it was.
    pub(crate) fn set_theme(&self, theme: Theme, write: impl Fn(Vec<u8>)) {
        let (writes, notify) = {
            let mut inner = lock(&self.inner);
            if inner.theme == theme {
                return;
            }
            inner.theme = theme;
            let view = view_theme(&inner.theme, &inner.font_mono);
            inner.conversation.set_theme(view);
            self.drain(&mut inner)
        };
        self.deliver(writes, notify, write);
    }

    /// The font list changed (`[font] family`): the view is told if it runs.
    /// `app_default` is the family the app opens when none is set ([`active_family`]).
    pub(crate) fn set_font(
        &self,
        family: Option<&str>,
        app_default: Option<&str>,
        write: impl Fn(Vec<u8>),
    ) {
        let font_mono = font_stack(family, app_default);
        let (writes, notify) = {
            let mut inner = lock(&self.inner);
            if inner.font_mono == font_mono {
                return;
            }
            inner.font_mono = font_mono;
            let view = view_theme(&inner.theme, &inner.font_mono);
            inner.conversation.set_theme(view);
            self.drain(&mut inner)
        };
        self.deliver(writes, notify, write);
    }

    /// What the shell is to do, in order; empties the slot.
    pub(crate) fn take_views(&self) -> Vec<Action> {
        mem::take(&mut lock(&self.slots).views)
    }

    /// Whether a module that was told its program cannot take more may say again; clears it.
    pub(crate) fn take_room(&self) -> bool {
        mem::take(&mut lock(&self.slots).room)
    }

    /// The writer is asked whether it may hold the words of the view it has just been given:
    /// `waiting` is the bytes of the view's words that wait for the tty, **the ones it is about
    /// to hold included** (specification §4.8). `true`: hold them. `false`: a view whose program
    /// does not read has said more than a pane keeps ([`MAX_BACKLOG`]); the view is closed as a
    /// failure and the program is told `closed`, and the writer holds none of these words and
    /// drops the ones it holds that it has not begun. The end of the view does that — it takes the
    /// module's frames that have not been begun off the writer's queue ([`Flow::end`]) before the
    /// `closed` goes — and the frame under way is finished, so that the program is not left half
    /// a frame; a signal character is what gives that one up, and none is written here.
    ///
    /// **Only the view's words count**: the keys a person types and the host's own frames are
    /// not the view's, and a program that does not read is no reason to close a view because
    /// someone pasted into it.
    ///
    /// **A queue under the bound costs no lock**: this is called from the loop that reads and
    /// writes the PTY, and the conversation's lock is held for as long as a message takes to
    /// handle (a file's digest), which that loop does not wait for.
    pub(crate) fn backlog(&self, waiting: usize, write: impl Fn(Vec<u8>)) -> bool {
        if waiting <= MAX_BACKLOG {
            return true;
        }
        self.apply_closing(write, |conversation| conversation.backlog(waiting))
    }

    /// The program has read enough for a module that was told *full* to say more
    /// ([`Flow::may_say`]): the shell is told, once, like news of anything else for it.
    pub(crate) fn room_returned(&self) {
        // The edge of its own flag, not of the view's slot: a shell that is in the middle of
        // taking the views has passed the place where it asks for room, and a wake that was
        // left out because views were waiting would be a module that is never called.
        let notify = !mem::replace(&mut lock(&self.slots).room, true);
        if notify {
            self.wake.view_changed();
        }
    }

    /// The token's source failed: nothing may open (see [`SystemEntropy`]).
    fn close_if_unsafe(&self, inner: &mut Inner) {
        if self.entropy_failed.load(Ordering::Acquire) {
            inner.conversation.allow_opens(false);
        }
    }

    /// Takes the conversation's actions out: the bytes for the program are
    /// returned, the rest is kept for the shell, and whether the shell has to be
    /// told — only when the slot was empty, so a burst is one news. A wait that
    /// begins or ends is news as well, though nothing is kept for it: an `open`
    /// is answered with bytes only, and the shell is the one with a clock to end
    /// the wait with ([`waits`]) — and to forget it when the conversation left
    /// the state on its own.
    fn drain(&self, inner: &mut Inner) -> (Vec<Vec<u8>>, bool) {
        self.close_if_unsafe(inner);
        let mut writes = Vec::new();
        let mut kept = Vec::new();
        for action in inner.conversation.take_actions() {
            match action {
                Action::Write(bytes) => writes.push(bytes),
                // What a view says is written as the host's own words are: the lane it takes is
                // the caller's (`view_message`, `module_message`), and what a writer holds of it
                // is bounded where it is held (`Desk::backlog`).
                Action::WriteView(bytes) => writes.push(bytes),
                // What the program said for the module is counted from here until the module
                // takes it; a view that starts or ends counts nothing, whatever was.
                Action::ToView(text) => {
                    self.flow.heard(Flow::size(&text));
                    kept.push(Action::ToView(text));
                }
                // A view starts: its module's bytes are written, and nothing counted before is
                // owed. A view ends, whatever ended it: nothing counted is waiting for anyone, and
                // the module's frames that wait are dropped (the one under way is finished).
                Action::StartView(ref start) => {
                    inner.program = start.program.clone();
                    *lock(&self.named) = Some(Named {
                        program: start.program.clone(),
                        title: start.title.clone(),
                    });
                    self.flow.begin();
                    // Where the program is **now**: the discard that follows its end is told
                    // this, whatever the shell has forgotten of the session by then. The shell's
                    // log is a leaf lock.
                    self.elsewhere
                        .store((self.discard.elsewhere)(), Ordering::Release);
                    kept.push(action);
                }
                Action::DestroyView => {
                    self.flow.end();
                    inner.program = None;
                    *lock(&self.named) = None;
                    kept.push(action);
                }
                other => kept.push(other),
            }
        }
        let state = inner.conversation.state();
        // A program that says hello again, a view that ended: what was said of the program before
        // is nothing to the next one. (Not when a view starts: the program that died while its
        // view opened has the person's ⌃C to end the view that does.)
        if !lives(state) {
            inner.ends = Ends::default();
            inner.program = None;
            *lock(&self.named) = None;
        }
        // The reader stands behind the `open` that brought the state here, so a title it has read
        // is from before it (the shell's, that names the command it runs) and one it will read is
        // the program's.
        if lives(state) && !mem::replace(&mut inner.lived, lives(state)) {
            *lock(&self.titled) = Titled::default();
        }
        inner.lived = lives(state);
        let waiting = waits(state);
        let mut slots = lock(&self.slots);
        let moved = waiting != slots.waiting;
        slots.waiting = waiting;
        let notify = slots.views.is_empty() && (!kept.is_empty() || moved);
        slots.views.extend(kept);
        (writes, notify)
    }

    /// Writes the bytes and tells the shell: with no slot held, and the bytes
    /// first, as the crate's order is.
    fn deliver(&self, writes: Vec<Vec<u8>>, notify: bool, write: impl Fn(Vec<u8>)) {
        for bytes in writes {
            write(bytes);
        }
        if notify {
            self.wake.view_changed();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
