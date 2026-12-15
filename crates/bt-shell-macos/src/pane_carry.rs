//! A drag from one pane of the terminal to another that takes files (specification §4.11, §8.13
//! and §12.3), and the files it gives.
//!
//! **Which of two panes' programs run on one machine is proved by the programs**
//! ([`bt_shell_common::native_view::pane_carry`]); the cursor over the target says a move only
//! where they do (and ⌥ is not held), and a copy otherwise. A file whose program lent its path
//! (`lend`: asked of the source for each file, the answers waited for no longer than
//! [`LEND_WAIT`]) is given to the target page with the path, the mark and the token of the
//! source's program, so that the target's program may take it where it is. **Every file has a
//! handle all the same**, and the target reads the bytes by it where it does not take the path:
//! the first read asks the pane that carried the file for it, as an application's ask is answered
//! ([`TerminalPane::deliver_to_pane`]), into a folder of the terminal's own, and **the target reads
//! it as it is written** ([`Stream`]: a read waits for the bytes it asks for, not for the file to
//! be whole, and the end of the file waits for the source to be done). The file is deleted once it
//! was read to its end, or when the target lets go of it (its view ends).
//!
//! The page that took the files **takes the keyboard** as it takes them (the drag kept it in the
//! pane it began in): what the person types next is for the pane the files went to.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bt_core::pencere::{FileError, FileGrant, StageError};
use bt_core::{HostMark, Transfer, TransferTone};
use bt_shell_common::download::keep_both_names;
use bt_shell_common::native_view::pane_carry::{
    LEND_WAIT, Lends, Lent, Machine, TerminalWay, Way, same_machine, terminal_way, way,
};
use bt_shell_common::native_view::{
    Carry, Ending, FileEntry, FileSource, Point as PagePoint, Readable, Settle, Stream, Tree,
    dropped_names,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::NSDragOperation;

use crate::carry::Origin;
use crate::pane::TerminalPane;

/// The media type of a file whose view said none.
const UNKNOWN_TYPE: &str = "application/octet-stream";

/// A drag let go on a pane that takes files, waiting for the programs of the pane it came from to
/// say where the files are.
struct Pending {
    number: u64,
    /// The pane the files go to, and the one they come from (by their ids: a pane that has gone
    /// in the meantime is found no more).
    target: u64,
    source: u64,
    at: PagePoint,
    moving: bool,
    /// What the page is given, in the order of the files that are given; `lends` has a slot for
    /// each.
    entries: Vec<FileEntry>,
    lends: Lends,
    /// The token of the source's program, handed on with every path it lent.
    token: Option<String>,
}

/// Where the bytes of a file given by its handle come from, and where they stand.
struct Fetch {
    source: u64,
    drag: u64,
    index: usize,
    /// A folder, which the program lists and opens the files of as the pane that carried it builds it;
    /// not a file read by position.
    folder: bool,
    state: FetchState,
}

/// What the program of the pane that reads a carried file asked for it, which waits for the file to
/// be whole.
enum Waiting {
    /// `length` bytes from `offset`, answered with [`bt_core::Session::file_read`].
    Read { read: u32, offset: u64, length: u64 },
    /// The bytes from `offset` through the pipe `pipe` of the terminal's folder (§8.11).
    Stage {
        stage: u32,
        offset: u64,
        pipe: String,
    },
}

enum FetchState {
    /// Nobody has read it yet: the pane that carried it has not been asked.
    Idle,
    /// The pane that carried it is writing it, and what is written is read as it comes. A read of
    /// bytes that are not there yet waits in `waiting` and is answered when they are (a transfer
    /// through a pipe waits for them on its own thread).
    Fetching {
        stream: Arc<Stream>,
        /// The place the carrying pane's program writes to, which is given up if the file is let go.
        place: Option<String>,
        waiting: Vec<Waiting>,
    },
    /// The file is whole, in a folder of the terminal's: reads are the file's, and it is kept until
    /// it is read to its end.
    Ready(Arc<Stream>),
    /// The pane that carried the folder builds it, and the program of this pane lists it and opens
    /// the files of it as it is built ([`Tree`]); what is of it is deleted when the program lets go.
    Relaying {
        tree: Arc<Tree>,
        /// The place the carrying pane's program builds it by, which is given up if the folder is let go.
        place: Option<String>,
        /// The pane that carried it still holds its record of the drag for this folder: until the
        /// folder is whole, or has failed.
        held: bool,
    },
    /// It will not come.
    Failed,
}

thread_local! {
    /// The drops that wait for a program's `lend`.
    static DROPS: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
    /// The files given by their handle that the program of another pane carried, by the pane that
    /// reads them and the handle.
    static CARRIED: RefCell<HashMap<(u64, String), Fetch>> = RefCell::new(HashMap::new());
    static NUMBER: Cell<u64> = const { Cell::new(0) };
}

/// The folder of this run's files that cross from one pane to another: the terminal's own, of the
/// person's alone (`0700`), named by the process so that a later run can tell which are dead
/// ([`sweep`]). `None` where it cannot be made.
pub(crate) fn relay_root() -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    sweep();
    let root = std::env::temp_dir().join(format!("bateri-relay-{}", std::process::id()));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .ok()?;
    Some(root)
}

/// The folders of runs that are over: what a run leaves where it ended unasked is thrown away by
/// the next one, at its first.
fn sweep() {
    thread_local!(static SWEPT: Cell<bool> = const { Cell::new(false) });
    if SWEPT.replace(true) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix("bateri-relay-"))
            .and_then(|pid| pid.parse::<i32>().ok())
        else {
            continue;
        };
        // SAFETY: `kill` with signal 0 only asks whether the process exists.
        let alive = pid == std::process::id().cast_signed() || unsafe { libc::kill(pid, 0) } == 0;
        if !alive {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

impl TerminalPane {
    /// What this pane's program proved of its machine ([`bt_shell_common::native_view::pane_carry`]).
    pub(crate) fn carry_machine(&self) -> Machine {
        let Some(session) = self.session() else {
            return Machine::default();
        };
        Machine {
            token: session.here_token(),
            seen: session
                .here_said()
                .map(|said| said.seen)
                .unwrap_or_default(),
        }
    }

    /// Whether the program of this pane and the program of `other` are on one machine: they prove it
    /// to each other, and a pane is on the machine of its own program (the files cut in it and
    /// pasted in another folder of it are moved).
    pub(crate) fn on_machine_of(&self, other: &TerminalPane) -> bool {
        other.id() == self.id() || same_machine(&self.carry_machine(), &other.carry_machine())
    }

    /// The answer of this pane to a drag of `carry`, out of `origin`, that is over it: `None` where
    /// this pane is not one that takes files (a terminal takes it as it did), and otherwise the
    /// operation — a move where the two programs are on one machine and `mask` allows it, a copy
    /// where it allows that, and none for the pane the drag began in and for a drag nobody keeps the
    /// files of. A folder is taken wherever it comes from: the program lists it and reads it as the
    /// pane that carried it builds it (`folder-read`, §8.14).
    pub(crate) fn carried_files_over(
        &self,
        origin: &Origin,
        carry: &Carry,
        mask: NSDragOperation,
    ) -> Option<NSDragOperation> {
        self.carried_files_for(origin, carry, mask, false)
    }

    /// As [`Self::carried_files_over`]; where the files are **pasted** and not dragged, the pane
    /// that copied them may be this one (a drag let go on the pane it began in does nothing, a paste
    /// into another folder of it is what ⌘V is for).
    pub(crate) fn carried_files_for(
        &self,
        origin: &Origin,
        carry: &Carry,
        mask: NSDragOperation,
        pasting: bool,
    ) -> Option<NSDragOperation> {
        if self.files_mode() != Some(true) || carry.files.is_empty() {
            return None;
        }
        let refused = Some(NSDragOperation::None);
        if (origin.pane.id() == self.id() && !pasting) || origin.drag.is_none() {
            return refused;
        }
        let same = self.on_machine_of(&origin.pane);
        Some(
            match way(
                same,
                mask.contains(NSDragOperation::Move),
                mask.contains(NSDragOperation::Copy),
            ) {
                Some(Way::Move) => NSDragOperation::Move,
                Some(Way::Copy) => NSDragOperation::Copy,
                None => NSDragOperation::None,
            },
        )
    }

    /// The drag of `carry` out of `origin` is let go on this pane at `at`: the page is given the
    /// files (each with a handle, and where the program that carried it lent the path, with that),
    /// and takes the keyboard. `false` where nothing could be given, so that the drop is turned
    /// away; `true` where the page is, or will be, given them (the paths are waited for a moment).
    pub(crate) fn take_pane_carry(
        &self,
        origin: &Origin,
        carry: &Carry,
        at: PagePoint,
        mask: NSDragOperation,
    ) -> bool {
        self.take_carried(origin, carry, at, mask, false)
    }

    /// [`Self::take_pane_carry`] for a drop (`pasting` false) or a paste ([`Self::paste_pane_files`]).
    pub(crate) fn take_carried(
        &self,
        origin: &Origin,
        carry: &Carry,
        at: PagePoint,
        mask: NSDragOperation,
        pasting: bool,
    ) -> bool {
        let Some(operation) = self.carried_files_for(origin, carry, mask, pasting) else {
            return false;
        };
        let (Some(session), Some(drag)) = (self.session(), origin.drag) else {
            return false;
        };
        if operation == NSDragOperation::None {
            return false;
        }
        let moving = operation == NSDragOperation::Move;
        let same = moving || self.on_machine_of(&origin.pane);
        sweep();
        let mut entries = Vec::new();
        let mut indexes = Vec::new();
        let names = dropped_names(&carry.files);
        for (index, (file, name)) in carry.files.iter().zip(names).enumerate() {
            let Some(name) = name else {
                continue;
            };
            let entry = if file.folder {
                // A folder is a handle too: the program lists it and opens the files of it as the pane
                // that carried it builds it (§8.14), wherever that pane's machine is.
                FileEntry {
                    handle: session.grant_folder(),
                    name,
                    size: 0,
                    media_type: "inode/directory".to_owned(),
                    path: None,
                    folder: true,
                    mark: None,
                    token: None,
                }
            } else {
                let Some(handle) = session.grant_carried(&FileGrant { size: file.size }) else {
                    continue;
                };
                FileEntry {
                    handle: Some(handle),
                    name,
                    size: file.size,
                    media_type: file
                        .media_type
                        .clone()
                        .unwrap_or_else(|| UNKNOWN_TYPE.to_owned()),
                    path: None,
                    folder: false,
                    mark: None,
                    token: None,
                }
            };
            entries.push(entry);
            indexes.push(index);
        }
        if entries.is_empty() {
            // Not taken, and not for nothing: the person is told what happened to what they let go.
            self.show_copy_line(
                "Failed: this pane could not take these files",
                TransferTone::Error,
                "Failed".len(),
            );
            return false;
        }
        // The bytes of the files are asked of the pane that carried them when they are first read,
        // and its record of the drag is kept for that.
        for (entry, &index) in entries.iter().zip(&indexes) {
            if let Some(handle) = &entry.handle {
                // One hold of the drag for each file that may be read: [`Self::fetch_ended`] lets
                // go of it when the file has come, and [`Self::carried_ended`] of those never read.
                origin
                    .pane
                    .finder_drops()
                    .borrow_mut()
                    .drags_mut()
                    .pin(drag);
                CARRIED.with_borrow_mut(|carried| {
                    carried.insert(
                        (self.id(), handle.clone()),
                        Fetch {
                            source: origin.pane.id(),
                            drag,
                            index,
                            folder: entry.folder,
                            state: FetchState::Idle,
                        },
                    );
                });
            }
        }
        let handles: Vec<Option<String>> = indexes
            .iter()
            .map(|&index| same.then(|| origin.pane.ask_lend(drag, index)).flatten())
            .collect();
        let number = NUMBER.with(|number| {
            number.set(number.get() + 1);
            number.get()
        });
        let pending = Pending {
            number,
            target: self.id(),
            source: origin.pane.id(),
            at,
            moving,
            entries,
            lends: Lends::new(handles, Instant::now() + LEND_WAIT),
            token: origin
                .pane
                .session()
                .and_then(|session| session.here_token()),
        };
        if pending.lends.complete() {
            self.give_pane_files(pending);
        } else {
            DROPS.with_borrow_mut(|drops| drops.push(pending));
            let (id, lookup) = (self.id(), self.lookup());
            if let Ok(when) = DispatchTime::try_from(LEND_WAIT + Duration::from_millis(50)) {
                // The error arm is not represented today: the drop is then given at the next
                // `lend` or, if none comes, with the pane.
                let _ = DispatchQueue::main().after(when, move || {
                    // audit: a block running on the main queue is by definition on the main thread.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(pane) = lookup(mtm, id) {
                        pane.lend_overdue(number);
                    }
                });
            }
        }
        true
    }

    /// The pane that carried files is asked for the path of the file `index` of the drag `drag`: the
    /// handle its page passes to its program, or `None` where the program cannot be asked (no
    /// session that has files, the view that carried it is another, too many are waiting).
    pub(crate) fn ask_lend(&self, drag: u64, index: usize) -> Option<String> {
        let wanted = self
            .finder_drops()
            .borrow()
            .drags()
            .peek(drag, index)
            .ok()?;
        let session = self.session()?;
        let handle = session.grant_lend(wanted.view)?;
        let (element, page_drag) = (wanted.element, wanted.page_drag);
        let told = self.page_touch(|page| {
            page.page()
                .lending(element, page_drag, index, handle.clone());
        });
        if told {
            Some(handle)
        } else {
            session.forget_lend(&handle);
            None
        }
    }

    /// The program of this pane (the one that carried files) said where the file `handle` stands for
    /// is (`Action::Lent`): the drop that waits for it is given the files when it has them all.
    pub(crate) fn lend_arrived(&self, handle: &str, path: String, mark: String) {
        // A copy offered to Finder asks for the paths of its files as a drop does.
        if self.offer_lend_arrived(handle, &path, &mark) {
            return;
        }
        let ready = DROPS.with_borrow_mut(|drops| {
            let at = drops.iter().position(|pending| {
                pending.source == self.id() && pending.lends.waiting().iter().any(|h| h == handle)
            })?;
            let pending = &mut drops[at];
            pending.lends.lent(handle, Lent { path, mark });
            pending.lends.complete().then(|| drops.remove(at))
        });
        if let Some(pending) = ready {
            self.give_to(pending);
        }
    }

    /// The time for the programs to say where the files are is over: what is lent is given, and the
    /// rest comes by its handle.
    fn lend_overdue(&self, number: u64) {
        let overdue = DROPS.with_borrow_mut(|drops| {
            let at = drops.iter().position(|pending| pending.number == number)?;
            Some(drops.remove(at))
        });
        if let Some(pending) = overdue {
            self.give_to(pending);
        }
    }

    /// Gives `pending` to the pane it is for, which may not be this one.
    fn give_to(&self, pending: Pending) {
        let lookup = self.lookup();
        if pending.target == self.id() {
            self.give_pane_files(pending);
        } else if let Some(pane) = lookup(self.mtm(), pending.target) {
            pane.give_pane_files(pending);
        } else {
            self.forget_lends(&pending);
        }
    }

    /// The terminal stops waiting for what `pending` still waits for.
    fn forget_lends(&self, pending: &Pending) {
        let lookup = self.lookup();
        if let Some(source) = lookup(self.mtm(), pending.source)
            && let Some(session) = source.session()
        {
            for handle in pending.lends.waiting() {
                session.forget_lend(&handle);
            }
        }
    }

    /// The page of this pane is given what `pending` holds: the paths of what was lent, and the
    /// handles of everything else; and the pane takes the keyboard.
    fn give_pane_files(&self, pending: Pending) {
        self.forget_lends(&pending);
        let Pending {
            at,
            moving,
            mut entries,
            lends,
            token,
            ..
        } = pending;
        for (entry, lent) in entries.iter_mut().zip(lends.into_lent()) {
            if let Some(lent) = lent {
                entry.path = Some(lent.path);
                entry.mark = Some(lent.mark);
                entry.token.clone_from(&token);
            }
        }
        // A folder with no handle (the session offers none) is read by its path or not at all: the
        // person is told it was not taken, and why.
        let given = entries.len();
        entries.retain(|entry| !entry.folder || entry.handle.is_some() || entry.path.is_some());
        if entries.len() < given {
            self.show_copy_line(
                "Failed: the program in this pane does not take a folder from another pane",
                TransferTone::Error,
                "Failed".len(),
            );
        }
        if entries.is_empty() {
            return;
        }
        let Some(handle) = self.page_handle() else {
            return;
        };
        handle
            .page()
            .give_moving(at, FileSource::Pane, entries, moving);
        self.drain_page();
        self.focus();
    }

    /// The view of this pane ended: the files of other panes it was given and never read are not
    /// asked for now, and the panes that carried them let go of their drags. A file that is being
    /// written lets go of its own when it is whole ([`Self::fetch_ended`]).
    pub(crate) fn carried_ended(&self) {
        let id = self.id();
        let ended = CARRIED.with_borrow_mut(|carried| {
            let keys: Vec<_> = carried
                .keys()
                .filter(|(pane, _)| *pane == id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| carried.remove(&key))
                .collect()
        });
        self.carried_given_up(ended);
    }

    /// The program of this pane let go of files of other panes it was given (`forget`): what is of
    /// them is as it is when the view ends, for these alone.
    pub(crate) fn carried_let_go(&self, handles: &[String]) {
        let id = self.id();
        let gone = CARRIED.with_borrow_mut(|carried| {
            handles
                .iter()
                .filter_map(|handle| carried.remove(&(id, handle.clone())))
                .collect()
        });
        self.carried_given_up(gone);
    }

    /// What is of the files that are no longer wanted: the panes that carried them let go of their
    /// drags, the program that writes one is told it is not wanted, and what was written is deleted.
    fn carried_given_up(&self, fetches: Vec<Fetch>) {
        let (mut idle, mut fetching, mut ready) = (Vec::new(), Vec::new(), Vec::new());
        let mut relaying = Vec::new();
        for fetch in fetches {
            match fetch.state {
                FetchState::Idle => idle.push((fetch.source, fetch.drag)),
                FetchState::Fetching { stream, place, .. } => {
                    fetching.push((fetch.source, fetch.drag, place, stream));
                }
                FetchState::Ready(stream) => ready.push(stream),
                FetchState::Relaying { tree, place, held } => {
                    relaying.push((fetch.source, fetch.drag, place, held, tree));
                }
                FetchState::Failed => {}
            }
        }
        // What was not read to its end is no longer wanted: it is deleted, not kept until the
        // pane it came from ends.
        for stream in ready {
            stream.delete();
        }
        let lookup = self.lookup();
        for (source, drag) in idle {
            if let Some(carrier) = lookup(self.mtm(), source) {
                let_go(&carrier, drag);
            }
        }
        // A folder that is being built for this pane is given up as a file is: the program that builds it
        // is told it is not wanted, and everything of it is thrown away.
        for (source, drag, place, held, tree) in relaying {
            if let Some(carrier) = lookup(self.mtm(), source) {
                if let Some(place) = place {
                    carrier.give_up_delivery(&place);
                }
                if held {
                    let_go(&carrier, drag);
                }
            }
            tree.discard();
        }
        // A file that is on its way is given up: the program that writes it is told it is not
        // wanted, and what it wrote is thrown away.
        for (source, drag, place, stream) in fetching {
            if let Some(carrier) = lookup(self.mtm(), source) {
                if let Some(place) = place {
                    carrier.give_up_delivery(&place);
                }
                let_go(&carrier, drag);
            }
            stream.delete();
        }
    }

    /// The program of this pane reads the file `handle` by `offset` and `length`, a file that came
    /// from another pane (`Action::ReadFile::carried`): the pane that carried it is asked for it
    /// when this is the first thing asked of it, and the read waits until the file is whole.
    pub(crate) fn carried_read(&self, read: u32, handle: &str, offset: u64, length: u64) {
        self.carried_ask(
            handle,
            Waiting::Read {
                read,
                offset,
                length,
            },
        );
    }

    /// As [`Self::carried_read`] for a transfer through the terminal's folder
    /// (`Action::StageFile::carried`).
    pub(crate) fn carried_stage(&self, stage: u32, handle: &str, offset: u64, pipe: &str) {
        self.carried_ask(
            handle,
            Waiting::Stage {
                stage,
                offset,
                pipe: pipe.to_owned(),
            },
        );
    }

    fn carried_ask(&self, handle: &str, ask: Waiting) {
        enum Next {
            Serve(Waiting),
            Wait,
            Start {
                source: u64,
                drag: u64,
                index: usize,
                ask: Waiting,
            },
            Fail(Waiting),
        }
        let next = CARRIED.with_borrow_mut(|carried| {
            let Some(fetch) = carried.get_mut(&(self.id(), handle.to_owned())) else {
                return Next::Fail(ask);
            };
            // A folder is listed and its files are opened: nothing of it is read by position.
            if fetch.folder {
                return Next::Fail(ask);
            }
            match &mut fetch.state {
                FetchState::Ready(_) => Next::Serve(ask),
                // What is read by position is a file's: a folder is listed.
                FetchState::Failed | FetchState::Relaying { .. } => Next::Fail(ask),
                FetchState::Fetching {
                    stream, waiting, ..
                } => match &ask {
                    Waiting::Read { offset, length, .. } => match stream.readable(*offset, *length)
                    {
                        Readable::Now => Next::Serve(ask),
                        Readable::Later => {
                            waiting.push(ask);
                            Next::Wait
                        }
                        Readable::Never => Next::Fail(ask),
                    },
                    // A transfer through a pipe waits for the bytes on a thread of its own.
                    Waiting::Stage { .. } => Next::Serve(ask),
                },
                FetchState::Idle => Next::Start {
                    source: fetch.source,
                    drag: fetch.drag,
                    index: fetch.index,
                    ask,
                },
            }
        });
        match next {
            Next::Wait => {}
            Next::Serve(ask) => self.carried_serve(handle, ask),
            Next::Fail(ask) => self.carried_failed(&ask),
            Next::Start {
                source,
                drag,
                index,
                ask,
            } => {
                // The first thing asked of it asks the pane that carried it; the file is then
                // being fetched (or will not come), and the ask is looked at again.
                self.start_fetch(handle, source, drag, index);
                self.carried_ask(handle, ask);
            }
        }
    }

    /// What the program asked of a file that is whole now, done as any file's the person gave.
    fn carried_serve(&self, handle: &str, ask: Waiting) {
        let Some(files) = self.view_files() else {
            self.carried_failed(&ask);
            return;
        };
        match ask {
            Waiting::Read {
                read,
                offset,
                length,
            } => files.read(read, handle, offset, length),
            Waiting::Stage {
                stage,
                offset,
                pipe,
            } => files.stage(stage, handle, offset, &pipe),
        }
    }

    /// What the program asked of a carried file is answered as of a file that is gone: the pane it
    /// came from has closed its view, or the file did not come.
    fn carried_failed(&self, ask: &Waiting) {
        let Some(session) = self.session() else {
            return;
        };
        match ask {
            Waiting::Read { read, .. } => session.file_read(*read, Err(FileError::Gone)),
            Waiting::Stage { stage, .. } => session.staged(*stage, Err(StageError::Gone)),
        }
    }

    /// Asks the pane `source` for the file `index` of the drag `drag`, to be written in a folder
    /// of the terminal's own and read here as it is written; [`Self::fetch_ended`] is told how it
    /// ended, and [`Self::fetch_progress`] whenever bytes came.
    fn start_fetch(&self, handle: &str, source: u64, drag: u64, index: usize) {
        let lookup = self.lookup();
        let carrier = lookup(self.mtm(), source);
        let place = carrier.as_ref().and_then(|carrier| {
            let wanted = carrier
                .finder_drops()
                .borrow()
                .drags()
                .peek(drag, index)
                .ok()?;
            let dir = relay_root()?.join(format!("{}", fresh_number()));
            std::fs::create_dir_all(&dir).ok()?;
            Some((dir, wanted))
        });
        let (Some(carrier), Some((dir, wanted)), Some(files)) = (carrier, place, self.view_files())
        else {
            self.fetch_ended(handle, &Ending::Failed("It did not come.".to_owned()));
            return;
        };
        let (id, key) = (self.id(), handle.to_owned());
        let queued = Arc::new(AtomicBool::new(false));
        let told = {
            let (key, queued) = (key.clone(), Arc::clone(&queued));
            move || {
                // Bytes come in pieces, and one look at what waits serves them all.
                if queued.swap(true, Ordering::AcqRel) {
                    return;
                }
                let (key, queued) = (key.clone(), Arc::clone(&queued));
                DispatchQueue::main().exec_async(move || {
                    queued.store(false, Ordering::Release);
                    // audit: a block running on the main queue is by definition on the main thread.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(pane) = lookup(mtm, id) {
                        pane.fetch_progress(&key);
                    }
                });
            }
        };
        let stream = Stream::new(wanted.size, Some(dir.clone()), told);
        files.keep_relayed(handle, Arc::clone(&stream));
        let settle = Settle::streamed(Arc::clone(&stream), move |ending| {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.fetch_ended(&key, &ending);
                }
            });
        });
        let place = carrier.deliver_to_pane(drag, index, dir.join(wanted.name), settle);
        CARRIED.with_borrow_mut(|carried| {
            if let Some(fetch) = carried.get_mut(&(self.id(), handle.to_owned()))
                && matches!(fetch.state, FetchState::Idle)
            {
                fetch.state = FetchState::Fetching {
                    stream,
                    place,
                    waiting: Vec::new(),
                };
            }
        });
    }

    /// The program of this pane lists the folder `handle` stands for, which another pane carried
    /// (`Action::ListFolder`): when this is the first thing asked of it, the pane that carried it is asked
    /// to build it, **for this pane to list and read as it is built** (§8.14, [`Tree`]); the entries
    /// come as that pane's program makes them, the files as it writes them, and the end of the listing
    /// when it is done. Nothing is done for a handle that is not one of those.
    pub(crate) fn carried_folder_listed(&self, handle: &str) {
        let start = CARRIED.with_borrow(|carried| {
            let fetch = carried.get(&(self.id(), handle.to_owned()))?;
            (fetch.folder && matches!(fetch.state, FetchState::Idle)).then_some((
                fetch.source,
                fetch.drag,
                fetch.index,
            ))
        });
        if let Some((source, drag, index)) = start {
            self.start_relay(handle, source, drag, index);
        }
    }

    /// Asks the pane `source` to build the folder `index` of the drag `drag` for this pane's program to
    /// read as it is built; [`Self::folder_ended`] is told how it ended.
    fn start_relay(&self, handle: &str, source: u64, drag: u64, index: usize) {
        let lookup = self.lookup();
        let carrier = lookup(self.mtm(), source);
        let place = carrier.as_ref().and_then(|carrier| {
            let wanted = carrier
                .finder_drops()
                .borrow()
                .drags()
                .peek(drag, index)
                .ok()?;
            let dir = relay_root()?.join(format!("{}", fresh_number()));
            std::fs::create_dir_all(&dir).ok()?;
            Some((dir, wanted))
        });
        let (Some(carrier), Some((dir, wanted)), Some(files)) = (carrier, place, self.view_files())
        else {
            self.folder_ended(handle, &Ending::Failed("It did not come.".to_owned()));
            return;
        };
        let (id, key) = (self.id(), handle.to_owned());
        let tree = Tree::new(dir.clone());
        files.keep_relay_dir(handle, Arc::clone(&tree));
        let settle = Settle::new(move |ending| {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.folder_ended(&key, &ending);
                }
            });
        });
        let place = carrier.deliver_relayed_folder(
            drag,
            index,
            dir.join(wanted.name),
            Arc::clone(&tree),
            settle,
        );
        CARRIED.with_borrow_mut(|carried| {
            if let Some(fetch) = carried.get_mut(&(self.id(), handle.to_owned()))
                && matches!(fetch.state, FetchState::Idle)
            {
                fetch.state = FetchState::Relaying {
                    tree,
                    place,
                    held: true,
                };
            }
        });
    }

    /// The pane that carried the folder `handle` stands for has built it, or has not: the tree says so
    /// to what waits on it (it said it was whole before the promise ended; it is told it is not
    /// otherwise), and the pane no longer has to keep the drag for this folder.
    fn folder_ended(&self, handle: &str, ending: &Ending) {
        let key = (self.id(), handle.to_owned());
        let ended = CARRIED.with_borrow_mut(|carried| {
            let fetch = carried.get_mut(&key)?;
            let hold = (fetch.source, fetch.drag);
            match &mut fetch.state {
                FetchState::Relaying { tree, held, .. } => {
                    let was = std::mem::replace(held, false);
                    Some((Some(Arc::clone(tree)), was.then_some(hold)))
                }
                FetchState::Idle => {
                    fetch.state = FetchState::Failed;
                    Some((None, Some(hold)))
                }
                _ => None,
            }
        });
        let Some((tree, hold)) = ended else {
            return;
        };
        if *ending != Ending::Done
            && let Some(tree) = tree
        {
            tree.fail();
        }
        if let Some((source, drag)) = hold
            && let Some(carrier) = (self.lookup())(self.mtm(), source)
        {
            let_go(&carrier, drag);
        }
    }

    /// Bytes of the file `handle` stands for have come, or it has ended: the reads that waited for
    /// bytes that are there now are answered.
    fn fetch_progress(&self, handle: &str) {
        let (serve, fail) = CARRIED.with_borrow_mut(|carried| {
            let mut serve = Vec::new();
            let mut fail = Vec::new();
            let Some(fetch) = carried.get_mut(&(self.id(), handle.to_owned())) else {
                return (serve, fail);
            };
            let FetchState::Fetching {
                stream, waiting, ..
            } = &mut fetch.state
            else {
                return (serve, fail);
            };
            for ask in std::mem::take(waiting) {
                let readable = match &ask {
                    Waiting::Read { offset, length, .. } => stream.readable(*offset, *length),
                    Waiting::Stage { .. } => Readable::Now,
                };
                match readable {
                    Readable::Now => serve.push(ask),
                    Readable::Later => waiting.push(ask),
                    Readable::Never => fail.push(ask),
                }
            }
            (serve, fail)
        });
        for ask in serve {
            self.carried_serve(handle, ask);
        }
        for ask in &fail {
            self.carried_failed(ask);
        }
    }

    /// The pane that carried the file `handle` stands for has written it, or has not: what waited
    /// is answered from the whole file, or as of a file that is gone.
    fn fetch_ended(&self, handle: &str, ending: &Ending) {
        let whole = *ending == Ending::Done;
        let key = (self.id(), handle.to_owned());
        let (waiting, held, lost) = CARRIED.with_borrow_mut(|carried| {
            let Some(fetch) = carried.get_mut(&key) else {
                return (Vec::new(), None, None);
            };
            let (waiting, stream) = match std::mem::replace(&mut fetch.state, FetchState::Failed) {
                FetchState::Fetching {
                    stream, waiting, ..
                } => (waiting, Some(stream)),
                _ => (Vec::new(), None),
            };
            let lost = match stream {
                Some(stream) if whole => {
                    fetch.state = FetchState::Ready(stream);
                    None
                }
                other => other,
            };
            (waiting, Some((fetch.source, fetch.drag)), lost)
        });
        // What did not come whole is not kept.
        if let Some(stream) = lost {
            stream.delete();
        }
        // The pane that carried it no longer has to keep the drag for this file.
        if let Some((source, drag)) = held
            && let Some(carrier) = (self.lookup())(self.mtm(), source)
        {
            let_go(&carrier, drag);
        }
        for ask in waiting {
            if whole {
                self.carried_serve(handle, ask);
            } else {
                self.carried_failed(&ask);
            }
        }
    }
}

/// The pane `carrier` lets go of one hold of its drag `drag`: with the last, what it kept of the drag is forgotten,
/// the promises it made to other applications for it too.
pub(crate) fn let_go(carrier: &TerminalPane, drag: u64) {
    let last = carrier.finder_drops().borrow_mut().drags_mut().unpin(drag);
    if last {
        carrier.forget_drag(drag);
    }
}

pub(crate) fn fresh_number() -> u64 {
    NUMBER.with(|number| {
        number.set(number.get() + 1);
        number.get()
    })
}

/// A drop of files of another pane on a terminal pane whose files are not on its machine: they are
/// copied into the shell's folder, each when it has come.
struct Gather {
    target: u64,
    /// What is still to come, and what has: the name each file is called by and where it landed.
    remaining: usize,
    landed: Vec<(String, PathBuf)>,
    /// The first reason a file did not come.
    failed: Option<String>,
    /// The source's record of the drag, which the copy holds until its files have come.
    source: u64,
    drag: u64,
}

thread_local! {
    static GATHERS: RefCell<HashMap<u64, Gather>> = RefCell::new(HashMap::new());
}

/// How long the result of a copy stays on the transfer line.
const RESULT_LINGER: Duration = Duration::from_secs(6);

impl TerminalPane {
    /// The folder the pane's programs are offered, as the proof of a program that its pane's
    /// machine has it is read against ([`bt_shell_common::native_view::pane_carry::terminal_way`]).
    pub(crate) fn carry_stage(&self) -> Option<bt_core::pencere::StageDir> {
        self.stage_dir()
    }

    /// What this terminal pane is handed of the files of a drag out of `origin`: their path where
    /// the files are on this pane's machine, a copy of them in the shell's folder everywhere else.
    pub(crate) fn terminal_files_way(&self, origin: &Origin) -> TerminalWay {
        let proved = origin
            .pane
            .session()
            .and_then(|session| session.here_said())
            .is_some_and(|said| said.stage);
        terminal_way(
            proved,
            origin.pane.carry_stage().as_ref(),
            self.carry_stage().as_ref(),
        )
    }

    /// Whether this terminal pane can be given the files of a drag out of `origin`: the path is
    /// typed where they are on its machine, and they are copied where its machine is one bateri
    /// keeps a folder on (this Mac, or a server's account). A plain `ssh` pane has neither: its
    /// shell's folder is on a machine bateri can prove nothing of, and a copy would land on this
    /// Mac's, so it takes none.
    pub(crate) fn terminal_takes_files_of(&self, origin: &Origin) -> bool {
        match self.terminal_files_way(origin) {
            TerminalWay::Path => true,
            TerminalWay::Copy => self.stage_dir().is_some() && origin.drag.is_some(),
        }
    }

    /// The files of `carry` that came from another pane are copied into the folder the shell is in:
    /// each is asked of the pane that carried it, into a folder of the terminal's own, and put where
    /// the shell is when it has come (under another name where one is there: `name 2`), or sent
    /// there by the pane's connection where the shell is on a server. Nothing is typed. The pane's
    /// transfer line says that it goes and how it ended. `false` where nothing can be copied.
    pub(crate) fn copy_carried_to_shell(&self, origin: &Origin, carry: &Carry) -> bool {
        let Some(drag) = origin.drag else {
            return false;
        };
        if self.stage_dir().is_none() {
            return false;
        }
        let names = dropped_names(&carry.files);
        let wanted: Vec<(usize, String)> = names
            .into_iter()
            .enumerate()
            .filter_map(|(index, name)| name.map(|name| (index, name)))
            .collect();
        if wanted.is_empty() || self.session().is_none() {
            return false;
        }
        let number = fresh_number();
        GATHERS.with_borrow_mut(|gathers| {
            gathers.insert(
                number,
                Gather {
                    target: self.id(),
                    remaining: wanted.len(),
                    landed: Vec::new(),
                    failed: None,
                    source: origin.pane.id(),
                    drag,
                },
            );
        });
        origin
            .pane
            .finder_drops()
            .borrow_mut()
            .drags_mut()
            .pin(drag);
        let what = if let [(_, name)] = wanted.as_slice() {
            name.clone()
        } else {
            format!("{} items", wanted.len())
        };
        self.show_copy_line(&format!("Copying {what}"), TransferTone::Quiet, 0);
        let lookup = self.lookup();
        let id = self.id();
        for (index, name) in wanted {
            let Some(dir) = relay_root().map(|root| root.join(fresh_number().to_string())) else {
                self.gathered(number, &name, Err("There is no room for it.".to_owned()));
                continue;
            };
            if std::fs::create_dir_all(&dir).is_err() {
                self.gathered(number, &name, Err("There is no room for it.".to_owned()));
                continue;
            }
            let landing = dir.join(&name);
            let at = landing.clone();
            let settle = Settle::new(move |ending| {
                DispatchQueue::main().exec_async(move || {
                    // audit: a block running on the main queue is by definition on the main thread.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(pane) = lookup(mtm, id) {
                        let result = match ending {
                            Ending::Done => Ok(at),
                            Ending::Failed(reason) => Err(reason),
                            Ending::Cancelled => Err("The pane it came from closed.".to_owned()),
                        };
                        pane.gathered(number, &name, result);
                    }
                });
            });
            origin.pane.deliver_to_pane(drag, index, landing, settle);
        }
        true
    }

    /// One of the files of the copy `number` has come (`Ok`, where it is) or has not (`Err`, why).
    fn gathered(&self, number: u64, name: &str, result: Result<PathBuf, String>) {
        let done = GATHERS.with_borrow_mut(|gathers| {
            let gather = gathers.get_mut(&number)?;
            match result {
                Ok(path) => gather.landed.push((name.to_owned(), path)),
                Err(reason) => {
                    gather.failed.get_or_insert(reason);
                }
            }
            gather.remaining = gather.remaining.saturating_sub(1);
            (gather.remaining == 0).then(|| gathers.remove(&number))?
        });
        let Some(gather) = done else {
            return;
        };
        if let Some(source) = (self.lookup())(self.mtm(), gather.source) {
            // The copy's one hold of the drag, taken when the files were asked.
            let_go(&source, gather.drag);
        }
        let Gather {
            target,
            landed,
            failed,
            ..
        } = gather;
        debug_assert_eq!(target, self.id());
        if landed.is_empty() {
            let reason = failed.unwrap_or_else(|| "Nothing came.".to_owned());
            self.show_copy_line(
                &format!("Failed: {reason}"),
                TransferTone::Error,
                "Failed".len(),
            );
            return;
        }
        let paths: Vec<PathBuf> = landed.iter().map(|(_, path)| path.clone()).collect();
        let names: Vec<String> = landed.iter().map(|(name, _)| name.clone()).collect();
        let left_out = failed.is_some();
        if self.server_target().is_some() {
            // The shell is on a server: the files go up by the pane's connection, as a Finder drop
            // of them does, and its sheet and line say how.
            let paths = paths
                .iter()
                .filter_map(|path| path.to_str().map(str::to_owned))
                .collect();
            if !self.upload_drop(paths) {
                self.show_copy_line(
                    "Failed: this pane takes no files",
                    TransferTone::Error,
                    "Failed".len(),
                );
            }
            return;
        }
        let Some(dir) = self
            .session()
            .and_then(|session| session.working_directory())
        else {
            self.show_copy_line(
                "Failed: the shell's folder is not known",
                TransferTone::Error,
                "Failed".len(),
            );
            return;
        };
        let (id, lookup) = (self.id(), self.lookup());
        std::thread::spawn(move || {
            let result: Result<(), String> =
                paths.iter().zip(&names).try_for_each(|(path, name)| {
                    copy_into(path, &dir, name)
                        .map(drop)
                        .map_err(|error| error.to_string())
                });
            // What came is where the shell is now, or will not be: the copy of it in the terminal's
            // own folder is not kept (each file has a folder of its own there).
            for path in &paths {
                if let Some(folder) = path.parent() {
                    let _ = std::fs::remove_dir_all(folder);
                }
            }
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                let Some(pane) = lookup(mtm, id) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        let what = if let [name] = names.as_slice() {
                            name.clone()
                        } else {
                            format!("{} items", names.len())
                        };
                        let line = if left_out {
                            format!("Copied {what} to ./, some left out")
                        } else {
                            format!("Copied {what} to ./")
                        };
                        pane.show_copy_line(&line, TransferTone::Success, "Copied".len());
                    }
                    Err(reason) => pane.show_copy_line(
                        &format!("Failed: {reason}"),
                        TransferTone::Error,
                        "Failed".len(),
                    ),
                }
            });
        });
    }

    /// Whether the transfer line shows `body` now.
    fn copy_line_is(&self, body: &str) -> bool {
        self.uploads()
            .borrow()
            .shown()
            .is_some_and(|line| line.body == body)
    }

    /// Says `body` on the pane's transfer line, the line the uploads and downloads use; a result
    /// (`tone` other than quiet) goes after a while.
    fn show_copy_line(&self, body: &str, tone: TransferTone, lead: usize) {
        self.show_transfer(Some(Transfer {
            host: String::new(),
            mark: HostMark::None,
            body: body.to_owned(),
            tone,
            lead,
            ..Transfer::default()
        }));
        if tone == TransferTone::Quiet {
            return;
        }
        let (id, lookup) = (self.id(), self.lookup());
        let shown = body.to_owned();
        let Ok(when) = DispatchTime::try_from(RESULT_LINGER) else {
            return;
        };
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is by definition on the main thread.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id)
                && pane.copy_line_is(&shown)
            {
                pane.show_transfer(None);
            }
        });
    }
}

/// Puts the file or folder at `from` in `dir`, under `name` or, where that is taken, the first of
/// `name 2`, `name 3` that is not: nothing is ever written over. Returns where it went.
fn copy_into(from: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let folder = from.is_dir();
    for candidate in keep_both_names(&dir.join(name), folder) {
        let made = if folder {
            std::fs::create_dir(&candidate).and_then(|()| copy_tree(from, &candidate))
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
                .and_then(|mut out| {
                    std::io::copy(&mut std::fs::File::open(from)?, &mut out).map(drop)
                })
        };
        match made {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                let _ = if folder {
                    std::fs::remove_dir_all(&candidate)
                } else {
                    std::fs::remove_file(&candidate)
                };
                return Err(error);
            }
        }
    }
    unreachable!("the names go on for ever")
}

/// The files and folders under `from` copied into the folder `to`, which is there and empty. A link
/// is copied as a link.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &target)?;
        } else if kind.is_dir() {
            std::fs::create_dir(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test, removed with it.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(what: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "bateri-pane-carry-test-{}-{what}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a folder to test in");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A file that is copied into the folder the shell is in is never put over one that is there:
    /// it takes the next name `keep both` gives, and the one that was there is as it was.
    #[test]
    fn a_copy_into_the_shells_folder_takes_the_next_name_and_never_writes_over() {
        let scratch = Scratch::new("naming");
        let from = scratch.0.join("came");
        let shell = scratch.0.join("shell");
        std::fs::create_dir_all(&from).expect("from");
        std::fs::create_dir_all(&shell).expect("shell");
        std::fs::write(from.join("report.txt"), "new").expect("source");
        std::fs::write(shell.join("report.txt"), "mine").expect("there already");

        let first = copy_into(&from.join("report.txt"), &shell, "report.txt").expect("copied");
        let second = copy_into(&from.join("report.txt"), &shell, "report.txt").expect("copied");

        assert_eq!(first, shell.join("report 2.txt"));
        assert_eq!(second, shell.join("report 3.txt"));
        assert_eq!(
            std::fs::read_to_string(shell.join("report.txt")).expect("untouched"),
            "mine"
        );
        assert_eq!(std::fs::read_to_string(first).expect("copy"), "new");
    }

    /// A folder is copied whole, a link as a link, and under a free name like a file.
    #[test]
    fn a_folder_is_copied_whole_under_a_free_name() {
        let scratch = Scratch::new("folder");
        let from = scratch.0.join("came").join("photos");
        let shell = scratch.0.join("shell");
        std::fs::create_dir_all(from.join("2026")).expect("tree");
        std::fs::create_dir_all(shell.join("photos")).expect("taken");
        std::fs::write(from.join("a.jpg"), "a").expect("a");
        std::fs::write(from.join("2026").join("b.jpg"), "b").expect("b");
        std::os::unix::fs::symlink("a.jpg", from.join("latest")).expect("link");

        let at = copy_into(&from, &shell, "photos").expect("copied");

        assert_eq!(
            at,
            shell.join("photos 2"),
            "a dot in a folder's name is no extension"
        );
        assert_eq!(std::fs::read_to_string(at.join("a.jpg")).expect("a"), "a");
        assert_eq!(
            std::fs::read_to_string(at.join("2026").join("b.jpg")).expect("b"),
            "b"
        );
        assert_eq!(
            std::fs::read_link(at.join("latest")).expect("a link stays one"),
            PathBuf::from("a.jpg")
        );
        assert!(
            std::fs::read_dir(shell.join("photos"))
                .expect("the one that was there")
                .next()
                .is_none(),
            "the folder that was there is not written into"
        );
    }

    /// Nothing is typed after a copy into the shell's folder (the shell would take it for the
    /// person's), and the result is one line on the pane's transfer line. A source scan, because a
    /// pane needs a window.
    #[test]
    fn nothing_is_typed_after_a_copy_and_the_result_is_one_line_on_the_transfer_line() {
        let source = include_str!("pane_carry.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source
            .find("fn gathered(")
            .expect("where the copied files are put");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        assert!(
            !body.contains(".paste(") && !body.contains("shell_quote"),
            "a copy is never typed: {body}"
        );
        assert!(
            body.contains("Copied "),
            "the result line says where it went"
        );
        assert!(body.contains("to ./"), "the result line says where it went");
    }

    /// What a program asks of a file that will not come (the pane it came from closed its view, or
    /// the file did not come) is answered as of a file that is gone, in both ways a program reads.
    #[test]
    fn a_read_of_a_file_that_will_not_come_is_answered_gone() {
        let source = include_str!("pane_carry.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source
            .find("fn carried_failed(")
            .expect("where a read is answered as gone");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("FileError::Gone"), "{body}");
        assert!(body.contains("StageError::Gone"), "{body}");
    }

    /// A file another pane carries is read as it is written, not once it is whole: a read of bytes
    /// that are not there yet waits (and only those), the end waits for the source to be done, and
    /// what was not read to its end is deleted when the reading pane lets go.
    #[test]
    fn a_carried_file_is_read_as_it_is_written() {
        let source = include_str!("pane_carry.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let start = body("fn start_fetch(");
        assert!(start.contains("keep_relayed("), "{start}");
        assert!(start.contains("Settle::streamed("), "{start}");
        let ask = body("fn carried_ask(");
        assert!(
            ask.contains("Readable::Later") && ask.contains("waiting.push(ask)"),
            "{ask}"
        );
        let ended = body("pub(crate) fn carried_ended(");
        assert!(ended.contains("carried_given_up("), "{ended}");
        let given_up = body("fn carried_given_up(");
        assert!(given_up.contains("stream.delete()"), "{given_up}");
        assert!(given_up.contains("give_up_delivery("), "{given_up}");
        let let_go = body("pub(crate) fn carried_let_go(");
        assert!(let_go.contains("carried_given_up("), "{let_go}");
    }

    /// A folder another pane carries is taken wherever that pane is: it is given the program by a handle
    /// that program lists, the pane that carried it builds it when the first page is asked for, for the
    /// listing and the files to be read as it is built, and what is not taken is said on the pane's line
    /// (the drop that does nothing and says nothing is what the person could not understand).
    #[test]
    fn a_folder_another_pane_carries_is_listed_as_it_is_built_and_what_is_not_taken_is_said() {
        let source = include_str!("pane_carry.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let over = body("pub(crate) fn carried_files_for(");
        assert!(
            !over.contains(".folder"),
            "no folder is refused for its machine: {over}"
        );
        let take = body("pub(crate) fn take_carried(");
        assert!(take.contains("session.grant_folder()"), "{take}");
        assert!(
            take.contains("Failed:"),
            "a drop that took nothing says so: {take}"
        );
        let give = body("fn give_pane_files(");
        assert!(
            give.contains("Failed:"),
            "a folder that could not be given says so: {give}"
        );
        let start = body("fn start_relay(");
        assert!(
            start.contains("Tree::new(")
                && start.contains("keep_relay_dir(")
                && start.contains("deliver_relayed_folder("),
            "{start}"
        );
        let ended = body("fn folder_ended(");
        assert!(ended.contains("tree.fail()"), "{ended}");
        let given_up = body("fn carried_given_up(");
        assert!(given_up.contains("tree.discard()"), "{given_up}");
        let pane = include_str!("pane.rs");
        let list = &pane[pane.find("Action::ListFolder {").expect("the list")..];
        let list = &list[..list.find("Action::OpenInFolder").expect("the next")];
        assert!(
            list.find("carried_folder_listed(").expect("a relay starts")
                < list.find("list_folder(").expect("then listed"),
            "{list}"
        );
    }
}
