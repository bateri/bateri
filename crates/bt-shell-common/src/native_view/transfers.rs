//! The bytes of a file crossing through a pipe in the folder bateri keeps on the program's machine
//! (specification §8.11), in place of the `read`s and `write`s of the files beside a view's bundle
//! (`files`): a person's file poured into a pipe the program reads (`stage`), and a pipe the
//! program fills poured into a part beside the place the person chose (`fetch`).
//!
//! **A transfer is a thread of its own**, not a job of the files' worker: that worker serves one
//! job at a time, and a transfer lasts as long as the file is long, so a large one would keep the
//! same pane's other reads waiting. Every wait on a pipe is a poll of a few milliseconds that
//! looks at the transfer's cancel flag, so that nothing in here blocks for good on a program that
//! never opens its end, and a transfer taken back (`unstage`, the view's end, the pane's) ends
//! at once and takes its pipe and its part with it.
//!
//! A program on a server has its pipe there: a script run through the account's main connection
//! makes it and carries the bytes to or from it ([`server`]); the thread that runs it is the same
//! kind of thread, and it is taken back the same way.
//!
//! The session names the pipe (32 hex digits of its own randomness) and rules on who may ask
//! for what; this is only the moving. What came of it is told to the session
//! ([`Outcomes`]): first that the pipe is there, then how it ended.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bt_core::pencere::{FetchError, FileError, StageError};

use super::files::{
    GivenFile, Outcomes, Part, Quarantine, Row, forget_child, lock, read_error, write_error,
};
use super::places::{Ending, Naming, Place};
use super::relay::Stream;
use crate::stage::{self, Way};

mod server;

/// How a transfer waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waits {
    /// How long a pipe that the program was told of may stay unopened (to stage) or unwritten
    /// (to fetch) before the transfer is `io`: the program that does not take it is not coming,
    /// as it does not wait for a first byte for ever either.
    pub opened_within: Duration,
    /// How long a pipe whose other end is open may stay silent before the transfer is `io`.
    pub silent_for: Duration,
    /// What a transfer looks at between two tries of a pipe, and so the longest that a
    /// transfer taken back takes to notice.
    pub look_again: Duration,
    /// How long the end of a transfer on a server waits for the script there to have ended: the
    /// pipe is gone when it has, and the program is not told the transfer is over before.
    pub tidy_within: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            opened_within: Duration::from_secs(10),
            silent_for: Duration::from_secs(30),
            look_again: Duration::from_millis(5),
            tidy_within: Duration::from_secs(2),
        }
    }
}

/// The piece a file is poured in, and the longest a poll of a pipe sleeps.
const PIECE: usize = 64 * 1024;
const POLL_MS: i32 = 20;

/// What a transfer needs of the files it belongs to.
#[derive(Clone)]
pub(super) struct Ground {
    pub(super) table: Arc<Mutex<HashMap<String, Row>>>,
    /// The saves under way, by handle: the part a fetch writes is the one a `write` would.
    pub(super) parts: Arc<Mutex<HashMap<String, Part>>>,
    pub(super) outcomes: Arc<dyn Outcomes>,
    pub(super) quarantine: Quarantine,
    pub(super) way: Way,
    pub(super) waits: Waits,
}

struct Running {
    cancel: Arc<AtomicBool>,
    /// The save the transfer fetches for, where it is one.
    handle: Option<String>,
    /// The pipe, when it is a file of this Mac's: the one of a server is taken with the script
    /// that made it.
    pipe: Option<PathBuf>,
}

/// The transfers of a view that are under way, by the id of the `stage` or `fetch` they answer.
#[derive(Default)]
pub(super) struct Transfers {
    running: Arc<Mutex<HashMap<u32, Running>>>,
}

impl Transfers {
    /// Pours the file `handle` names, from `offset`, into the pipe `pipe`.
    pub(super) fn stage(
        &self,
        ground: Ground,
        transfer: u32,
        handle: String,
        offset: u64,
        pipe: &str,
    ) {
        let started = if stage::is_pipe_name(pipe) {
            match ground.way.clone() {
                Way::Here(dir) => {
                    let path = dir.join(pipe);
                    let own = path.clone();
                    self.start(
                        transfer,
                        Some(path),
                        None,
                        &ground,
                        move |ground, cancel| {
                            run_stage(ground, transfer, &handle, offset, &own, cancel)
                                .map(Finished::Staged)
                        },
                    )
                }
                Way::Server(server) => {
                    let name = pipe.to_owned();
                    self.start(transfer, None, None, &ground, move |ground, cancel| {
                        server::run_stage(ground, &server, transfer, &handle, offset, &name, cancel)
                            .map(Finished::Staged)
                    })
                }
            }
        } else {
            None
        };
        if started.is_none() {
            ground.outcomes.staged(transfer, Err(StageError::Io));
        }
    }

    /// Fills the part of the save `handle` names from the pipe `pipe`, until the file is `size`
    /// long.
    pub(super) fn fetch(
        &self,
        ground: Ground,
        transfer: u32,
        handle: String,
        offset: u64,
        size: u64,
        pipe: &str,
    ) {
        let place = handle.clone();
        let started = if stage::is_pipe_name(pipe) {
            match ground.way.clone() {
                Way::Here(dir) => {
                    let path = dir.join(pipe);
                    let own = path.clone();
                    let save = handle.clone();
                    self.start(
                        transfer,
                        Some(path),
                        Some(save),
                        &ground,
                        move |ground, cancel| {
                            let ended =
                                run_fetch(ground, transfer, &handle, offset, size, &own, cancel);
                            end_place(ground, &handle, ended.as_ref());
                            ended.map(Finished::Fetched)
                        },
                    )
                }
                Way::Server(server) => {
                    let name = pipe.to_owned();
                    let save = handle.clone();
                    self.start(
                        transfer,
                        None,
                        Some(save),
                        &ground,
                        move |ground, cancel| {
                            let ended = server::run_fetch(
                                ground, &server, transfer, &handle, offset, size, &name, cancel,
                            );
                            end_place(ground, &handle, ended.as_ref());
                            ended.map(Finished::Fetched)
                        },
                    )
                }
            }
        } else {
            None
        };
        if started.is_none() {
            // A fetch that never began ends the place it was for, or the application that asked for the file
            // waits for it until the program is told it has been silent.
            end_place(&ground, &place, Some(&Err(FetchError::Io)));
            ground.outcomes.fetched(transfer, Err(FetchError::Io));
        }
    }

    /// The transfer is taken back: its thread stops, the pipe goes at once and what it had
    /// written of a part goes with the thread. Nothing is told to the session.
    pub(super) fn unstage(&self, transfer: u32) {
        if let Some(running) = lock(&self.running).get(&transfer) {
            running.cancel.store(true, Ordering::Release);
            if let Some(pipe) = &running.pipe {
                let _ = fs::remove_file(pipe);
            }
        }
    }

    /// Every transfer is taken back: the view is over, or the pane is.
    pub(super) fn end_all(&self) {
        for running in lock(&self.running).values() {
            running.cancel.store(true, Ordering::Release);
            if let Some(pipe) = &running.pipe {
                let _ = fs::remove_file(pipe);
            }
        }
    }

    /// The fetches of the save `handle` names are taken back, as [`Self::unstage`] takes one: their
    /// ids, which the session has not been told the end of (a transfer taken back tells it nothing).
    pub(super) fn stop_handle(&self, handle: &str) -> Vec<u32> {
        let mut stopped = Vec::new();
        for (transfer, running) in lock(&self.running).iter() {
            if running.handle.as_deref() == Some(handle) {
                running.cancel.store(true, Ordering::Release);
                if let Some(pipe) = &running.pipe {
                    let _ = fs::remove_file(pipe);
                }
                stopped.push(*transfer);
            }
        }
        stopped
    }

    /// Whether a fetch of the save `handle` names is under way.
    pub(super) fn fetching(&self, handle: &str) -> bool {
        lock(&self.running)
            .values()
            .any(|running| running.handle.as_deref() == Some(handle))
    }

    /// How many are under way.
    #[cfg(test)]
    pub(super) fn open(&self) -> usize {
        lock(&self.running).len()
    }

    /// Starts `work` on a thread of its own; `None` when there is no thread to start. `work`
    /// returns how the transfer ended, or nothing when it was taken back. `pipe` is the file the
    /// transfer makes on this Mac, if it makes one.
    fn start(
        &self,
        transfer: u32,
        pipe: Option<PathBuf>,
        handle: Option<String>,
        ground: &Ground,
        work: impl FnOnce(&Ground, &AtomicBool) -> Option<Finished> + Send + 'static,
    ) -> Option<()> {
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&self.running).insert(
            transfer,
            Running {
                cancel: Arc::clone(&cancel),
                handle,
                pipe: pipe.clone(),
            },
        );
        let ground = ground.clone();
        let running = Arc::clone(&self.running);
        let spawned = thread::Builder::new()
            .name("view-transfer".into())
            .spawn(move || {
                let finished = work(&ground, &cancel);
                // The pipe goes before the session hears how it ended: "closes the pipe and
                // deletes it, whatever the answer" is the protocol's, and a program that is told
                // `sent` and looks at the folder finds it empty.
                if let Some(pipe) = &pipe {
                    let _ = fs::remove_file(pipe);
                }
                lock(&running).remove(&transfer);
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                match finished {
                    Some(Finished::Staged(result)) => ground.outcomes.staged(transfer, result),
                    Some(Finished::Fetched(result)) => ground.outcomes.fetched(transfer, result),
                    None => {}
                }
            });
        if spawned.is_err() {
            lock(&self.running).remove(&transfer);
            return None;
        }
        Some(())
    }
}

enum Finished {
    Staged(Result<u64, StageError>),
    Fetched(Result<u64, FetchError>),
}

/// A file given to the view as it is now, if it is as it was given.
fn same(file: &File, source: &GivenFile) -> Result<(), StageError> {
    let meta = file.metadata().map_err(|_| StageError::Gone)?;
    if !source.is_as_given(&meta) {
        return Err(StageError::Gone);
    }
    Ok(())
}

/// What a stage pours from: a file the person gave, open as it was given, or a file another pane's
/// program is writing, which is poured as it is written.
pub(super) enum Source {
    Given(File, GivenFile),
    Relayed(Arc<Stream>),
}

impl Source {
    /// Waits for bytes from `at` on: how many can be read now (`0` at the end of the file),
    /// `None` where the transfer was taken back, an error where the file will not come. A file the
    /// person gave is there at once; one another pane's program writes comes as it is written.
    pub(super) fn ready(
        &self,
        at: u64,
        cancel: &AtomicBool,
        look: Duration,
    ) -> Option<Result<u64, StageError>> {
        match self {
            Self::Given(_, source) => Some(Ok(source.size.saturating_sub(at))),
            Self::Relayed(stream) => stream.wait(at, cancel, look),
        }
    }

    /// Reads into `buffer` from `at`.
    pub(super) fn read_at(&self, buffer: &mut [u8], at: u64) -> io::Result<usize> {
        match self {
            Self::Given(file, _) => file.read_at(buffer, at),
            Self::Relayed(stream) => stream.read_into(buffer, at),
        }
    }

    /// What was poured from `from` to `to` has been read: a file another pane's program wrote is
    /// deleted once all of it has been.
    pub(super) fn poured(&self, from: u64, to: u64) {
        if let Self::Relayed(stream) = self {
            stream.consumed(from, to);
        }
    }

    /// How long the file is, where the file says: one another pane's program wrote has its own length
    /// once it is whole (it may not have been known till then, and what the pour counted is not it).
    pub(super) fn length(&self) -> Option<u64> {
        match self {
            Self::Given(..) => None,
            Self::Relayed(stream) => Some(stream.size()),
        }
    }

    /// What was poured is what was given: a file that changed under the pour is not the file, and
    /// a file that was written is whole.
    pub(super) fn check(&self) -> Result<(), StageError> {
        match self {
            Self::Given(file, source) => same(file, source),
            Self::Relayed(stream) => {
                if stream.is_whole() {
                    Ok(())
                } else {
                    Err(StageError::Gone)
                }
            }
        }
    }
}

/// The file `handle` names, open, as it was given and with `offset` inside it: what a stage
/// pours from.
fn open_source(ground: &Ground, handle: &str, offset: u64) -> Result<Source, StageError> {
    let row = lock(&ground.table).get(handle).cloned();
    let (file, source) = match row {
        Some(Row::Given(source)) => (File::open(&source.path), source),
        Some(Row::Relayed(stream)) => {
            if offset > stream.size() {
                return Err(StageError::Size);
            }
            return Ok(Source::Relayed(stream));
        }
        _ => return Err(StageError::Gone),
    };
    let file = file.map_err(|error| match read_error(error) {
        FileError::Gone => StageError::Gone,
        _ => StageError::Io,
    })?;
    // The file that is open is the one looked at: what is checked is what is poured.
    same(&file, &source)?;
    if offset > source.size {
        return Err(StageError::Size);
    }
    Ok(Source::Given(file, source))
}

/// Pours the file `handle` names, from `offset` to its end, into the pipe at `pipe`, once the
/// program has opened it. `None` when the transfer was taken back.
fn run_stage(
    ground: &Ground,
    transfer: u32,
    handle: &str,
    offset: u64,
    pipe: &Path,
    cancel: &AtomicBool,
) -> Option<Result<u64, StageError>> {
    let source = match open_source(ground, handle, offset) {
        Ok(opened) => opened,
        Err(error) => return Some(Err(error)),
    };
    let waits = ground.waits;
    // The pipe is not told of before the file has begun to come: a program waits only so long for
    // the first byte of a pipe it was given, and falls back to reading when it does not come.
    if let Err(error) = source.ready(offset, cancel, waits.look_again)? {
        return Some(Err(error));
    }
    if stage::make_fifo(pipe).is_err() {
        return Some(Err(StageError::Io));
    }
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    ground.outcomes.pipe_ready(transfer);
    // The writing end opens once the program has the reading end open.
    let began = Instant::now();
    let mut writing = loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        match stage::open_pipe(pipe, false) {
            Ok(writing) => break writing,
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                if began.elapsed() > waits.opened_within {
                    return Some(Err(StageError::Io));
                }
                thread::sleep(waits.look_again);
            }
            Err(_) => return Some(Err(StageError::Io)),
        }
    };
    let mut at = offset;
    let ended = pour_file(&source, &mut writing, &mut at, cancel, waits);
    drop(writing);
    // A reader can sleep through the end of a pipe that nothing went into.
    if at == offset {
        end_again(pipe, cancel, waits.look_again);
    }
    ended
}

/// Pours the file from `at` to its end into the pipe, moving `at` along with what went in.
/// `None` when the transfer was taken back.
fn pour_file(
    source: &Source,
    writing: &mut File,
    at: &mut u64,
    cancel: &AtomicBool,
    waits: Waits,
) -> Option<Result<u64, StageError>> {
    let mut buffer = vec![0u8; PIECE];
    // The file ends where nothing more is ready: a file the person gave has the length it was given, and
    // one another pane's program writes says its end when it is whole (its length may not be known till then).
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let ready = match source.ready(*at, cancel, waits.look_again)? {
            Ok(ready) => ready,
            Err(error) => return Some(Err(error)),
        };
        if ready == 0 {
            break;
        }
        let wanted = usize::try_from(ready).map_or(PIECE, |left| left.min(PIECE));
        let read = match source.read_at(&mut buffer[..wanted], *at) {
            // A file that ends sooner than it said has changed.
            Ok(0) => return Some(Err(StageError::Gone)),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Some(Err(StageError::Io)),
        };
        match pour(writing, &buffer[..read], cancel, waits.silent_for) {
            Ok(true) => {
                source.poured(*at, *at + read as u64);
                *at += read as u64;
            }
            Ok(false) => return None,
            Err(_) => return Some(Err(StageError::Io)),
        }
    }
    if let Err(error) = source.check() {
        return Some(Err(error));
    }
    Some(Ok(source.length().unwrap_or(*at)))
}

/// How many times a pipe whose writing end closed with nothing poured is given its end again.
const ENDS_AGAIN: u32 = 3;

/// Gives a program that still has `pipe` open to read its end again, a few times `look_again`
/// apart: the writing end was closed with no byte poured into it (nothing was left of the file,
/// or it failed before its first piece). Now and then macOS leaves a reader that goes into its
/// `read` just as such an end comes asleep there for ever, with no writer anywhere; it was not
/// seen to once a byte had gone in. A writing end opened and closed again wakes it with the end.
/// Only a few times, and not until the program lets go: a program that reads without waiting
/// keeps its end open until it is told `sent`, which comes after this.
fn end_again(pipe: &Path, cancel: &AtomicBool, look_again: Duration) {
    for _ in 0..ENDS_AGAIN {
        thread::sleep(look_again);
        if cancel.load(Ordering::Acquire) {
            return;
        }
        // `ENXIO`: nobody has it open to read any more; `ENOENT`: it is gone.
        match stage::open_pipe(pipe, false) {
            Ok(again) => drop(again),
            Err(_) => return,
        }
    }
}

/// Writes all of `bytes` into the pipe; `false` when the transfer was taken back first. A pipe
/// that nobody reads for `silent_for` is a failure.
fn pour(
    pipe: &mut File,
    mut bytes: &[u8],
    cancel: &AtomicBool,
    silent_for: Duration,
) -> io::Result<bool> {
    let mut moved = Instant::now();
    while !bytes.is_empty() {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        match pipe.write(bytes) {
            Ok(written) => {
                bytes = &bytes[written..];
                moved = Instant::now();
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !stage::ready(pipe, false, POLL_MS) && moved.elapsed() > silent_for {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // The program closed its end before the file was in: it gave the file up, or ended.
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// What a failure of writing a part is told to the program as.
fn fetch_error(error: io::Error) -> FetchError {
    match write_error(error) {
        FileError::Space => FetchError::Space,
        _ => FetchError::Io,
    }
}

/// The fetch of a save that ended in failure ends the promise of the application that asked for
/// the file, if the save is one: the program cannot send it again. A fetch that stopped on the way
/// (`route`) is one the program goes on with, and one taken back is the session's or ours to
/// answer.
fn end_place(ground: &Ground, handle: &str, ended: Option<&Result<u64, FetchError>>) {
    let Some(ended) = ended else {
        return;
    };
    if matches!(ended, Err(FetchError::Route { .. })) {
        return;
    }
    // A file of a folder is held no more once its fetch is over, and a disk with no room says so
    // for the folder; the file's failure ends no promise but its own (a file of a folder has none:
    // the program goes on with the rest, and the file is left out).
    if matches!(ended, Err(FetchError::Space))
        && let Some(Row::Save(Place {
            child: Some(child), ..
        })) = lock(&ground.table).get(handle)
    {
        child.folder.note_full();
    }
    forget_child(&ground.table, handle);
    let Err(error) = ended else {
        return;
    };
    let landing = match lock(&ground.table).get(handle) {
        Some(Row::Save(place)) => place.landing.clone(),
        _ => None,
    };
    if let Some(landing) = landing {
        landing.close(Ending::Failed(match error {
            FetchError::Size => "The file is not as long as it was said to be.".to_owned(),
            FetchError::Space => "The disk is full on this Mac.".to_owned(),
            _ => "The file could not be written.".to_owned(),
        }));
    }
}

/// What a failure of naming a part is told to the program as.
fn naming_error(error: Naming) -> FetchError {
    match error {
        Naming::Io(error) => fetch_error(error),
        Naming::Size => FetchError::Size,
        Naming::Over => FetchError::Io,
    }
}

/// The place of the save `handle` names and the part its bytes go to: made anew for the first
/// bytes, and the one that holds `offset` bytes after.
fn take_part(
    ground: &Ground,
    handle: &str,
    offset: u64,
    size: u64,
) -> Result<(Place, Part), FetchError> {
    let place = match lock(&ground.table).get(handle) {
        Some(Row::Save(place)) => place.clone(),
        _ => return Err(FetchError::Io),
    };
    if offset > size {
        return Err(FetchError::Size);
    }
    // A file of a folder has no length said: what it fetches is the folder's silence, and is refused
    // once the folder is over.
    if let Some(child) = &place.child
        && !child.folder.touch()
    {
        return Err(FetchError::Io);
    }
    // A file an application asked for has the length the view said, and a program that says
    // another sends bytes that are not that file's: it is told before they come.
    if let Some(landing) = &place.landing {
        if !landing.begin() {
            return Err(FetchError::Io);
        }
        if size != landing.size() {
            landing.close(Ending::Failed(
                "The file is not as long as it was said to be.".to_owned(),
            ));
            return Err(FetchError::Size);
        }
    }
    let earlier = lock(&ground.parts).remove(handle);
    let part = if offset == 0 {
        drop(earlier);
        let part = match &place.child {
            Some(child) => child.folder.create_part(handle, child.stream.as_ref()),
            None => Part::create(&place.target, handle),
        }
        .map_err(fetch_error)?;
        // A file that is read as it is written is read by a descriptor of the part, as it is
        // where the program writes it with `write`.
        if let Some(stream) = place.stream() {
            stream.begin(part.file.try_clone().map_err(fetch_error)?);
        }
        part
    } else {
        match earlier {
            Some(part) if part.length == offset => part,
            _ => return Err(FetchError::Size),
        }
    };
    Ok((place, part))
}

/// Tells the stream of a file that is read as it is written how far the part has got.
pub(super) fn advance_stream(place: &Place, part: &Part) {
    if let Some(stream) = place.stream() {
        stream.advance(part.length);
    }
}

/// Reads the pipe at `pipe` into the part of the save `handle` names until the file is `size` long,
/// then gives the part the place's name. `None` when the transfer was taken back.
fn run_fetch(
    ground: &Ground,
    transfer: u32,
    handle: &str,
    offset: u64,
    size: u64,
    pipe: &Path,
    cancel: &AtomicBool,
) -> Option<Result<u64, FetchError>> {
    let (place, mut part) = match take_part(ground, handle, offset, size) {
        Ok(taken) => taken,
        Err(error) => return Some(Err(error)),
    };
    if stage::make_fifo(pipe).is_err() {
        return Some(Err(FetchError::Io));
    }
    // The reading end is open before the program is told of the pipe, so that it can open the
    // writing end at once.
    let Ok(mut reading) = stage::open_pipe(pipe, true) else {
        return Some(Err(FetchError::Io));
    };
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    ground.outcomes.pipe_ready(transfer);
    let waits = ground.waits;
    let want = size - offset;
    let mut buffer = vec![0u8; PIECE];
    let mut got = 0u64;
    let began = Instant::now();
    let mut last = began;
    while got < want {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let step = usize::try_from(want - got).map_or(PIECE, |left| left.min(PIECE));
        match reading.read(&mut buffer[..step]) {
            // No end is open to write: the program has not opened its yet, or it closed it.
            Ok(0) => {
                if got > 0 {
                    // What had come is all that does.
                    return Some(Err(FetchError::Size));
                }
                if began.elapsed() > waits.opened_within {
                    return Some(Err(FetchError::Io));
                }
                thread::sleep(waits.look_again);
            }
            Ok(read) => {
                if let Err(error) = part.file.write_all_at(&buffer[..read], part.length) {
                    return Some(Err(fetch_error(error)));
                }
                part.length += read as u64;
                got += read as u64;
                last = Instant::now();
                advance_stream(&place, &part);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !stage::ready(&reading, true, POLL_MS) && last.elapsed() > waits.silent_for {
                    return Some(Err(FetchError::Io));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Some(Err(FetchError::Io)),
        }
    }
    // A pipe from which more would come than the file has: the bytes are not the file's.
    let _ = stage::ready(&reading, true, POLL_MS * 2);
    if matches!(reading.read(&mut buffer), Ok(more) if more > 0) {
        return Some(Err(FetchError::Size));
    }
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    if let Err(error) = place.keep(part, &ground.quarantine) {
        return Some(Err(naming_error(error)));
    }
    Some(Ok(size))
}

#[cfg(test)]
pub(in crate::native_view) mod tests {
    use super::super::files::{GivenFile, ViewFiles, Watch};
    use super::super::places::Settle;
    use super::*;
    use crate::child::wait_until;
    use crate::kablo::remote::RemoteCommand;
    use crate::kablo::served::Served;
    use crate::ssh_route::Ask;
    use crate::stage::{Folder, prepare_here};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::SystemTime;

    pub(super) const PIPE: &str = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";

    /// What the session was told, in order.
    #[derive(Debug, PartialEq)]
    pub(super) enum Told {
        PipeReady(u32),
        Staged(u32, Result<u64, StageError>),
        Fetched(u32, Result<u64, FetchError>),
    }

    pub(super) struct Tell(Mutex<Sender<Told>>);

    impl Outcomes for Tell {
        fn file_read(&self, _: u32, _: Result<Vec<u8>, FileError>) {}
        fn file_written(&self, _: u32, _: Result<(), FileError>) {}
        fn entry_made(&self, _: u32, _: Result<Option<String>, bt_core::pencere::EntryError>) {}
        fn folder_finished(&self, _: u32, _: Result<(), FileError>) {}
        fn pipe_ready(&self, transfer: u32) {
            let _ = lock(&self.0).send(Told::PipeReady(transfer));
        }
        fn staged(&self, transfer: u32, result: Result<u64, StageError>) {
            let _ = lock(&self.0).send(Told::Staged(transfer, result));
        }
        fn fetched(&self, transfer: u32, result: Result<u64, FetchError>) {
            let _ = lock(&self.0).send(Told::Fetched(transfer, result));
        }
        fn folder_listed(
            &self,
            _: u32,
            _: Result<bt_core::pencere::FolderPage, bt_core::pencere::ReadError>,
        ) {
        }
        fn folder_opened(&self, _: u32, _: Result<Option<u64>, bt_core::pencere::ReadError>) {}
    }

    /// A home, the folder bateri keeps there, and the files of a view that was offered it.
    pub(super) struct Rig {
        pub(super) home: PathBuf,
        pub(super) folder: Folder,
        pub(super) files: ViewFiles,
        pub(super) told: Receiver<Told>,
        pub(super) marked: Arc<Mutex<Vec<PathBuf>>>,
        _clean: Clean,
    }

    /// The home goes when the rig does.
    struct Clean(PathBuf);

    impl Drop for Clean {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Rig {
        pub(super) fn new(name: &str) -> Self {
            Self::with_waits(name, Waits::default())
        }

        pub(super) fn with_waits(name: &str, waits: Waits) -> Self {
            Self::build(name, waits, |home| {
                let folder = prepare_here(home, "c148d55a").expect("a folder");
                let way = Way::Here(folder.dir().to_owned());
                (folder, way)
            })
        }

        /// A rig whose folder is the one of a server, made by the script that makes it, and whose
        /// way is an ssh that runs the commands here.
        pub(super) fn server(name: &str, waits: Waits) -> Self {
            Self::server_over(name, waits, |home| {
                let ssh = home.join("ssh");
                crate::child::tests::write_program(&ssh, &fake_ssh(home));
                let argv = vec![
                    ssh.to_string_lossy().into_owned(),
                    "-T".into(),
                    "host".into(),
                ];
                Served::fake(argv)
            })
        }

        /// A rig whose way is the server `served` makes of this computer, its folder made by the
        /// script that makes it.
        pub(super) fn server_over(
            name: &str,
            waits: Waits,
            served: impl FnOnce(&Path) -> Served,
        ) -> Self {
            Self::build(name, waits, |home| {
                let folder = crate::kablo::install::prepare_stage(&Sh(home.to_owned()), "c148d55a")
                    .expect("a folder");
                let dir = folder.dir().to_string_lossy().into_owned();
                let way = Way::Server(crate::stage::Server::new(
                    dir,
                    Arc::new(Fixed(served(home))),
                ));
                (folder, way)
            })
        }

        /// A rig whose way is a server that cannot be reached with no one asked.
        pub(super) fn unreachable(name: &str, waits: Waits) -> Self {
            Self::build(name, waits, |home| {
                let folder = crate::kablo::install::prepare_stage(&Sh(home.to_owned()), "c148d55a")
                    .expect("a folder");
                let dir = folder.dir().to_string_lossy().into_owned();
                let way = Way::Server(crate::stage::Server::new(
                    dir,
                    Arc::new(Fixed(Served::none())),
                ));
                (folder, way)
            })
        }

        fn build(
            name: &str,
            waits: Waits,
            folder_and_way: impl FnOnce(&Path) -> (Folder, Way),
        ) -> Self {
            let home = std::env::temp_dir()
                .join(format!("bateri-transfers-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&home);
            fs::create_dir_all(&home).expect("a home");
            let clean = Clean(home.clone());
            let (folder, way) = folder_and_way(&home);
            let (sender, told) = mpsc::channel();
            let marked = Arc::new(Mutex::new(Vec::new()));
            let mark = Arc::clone(&marked);
            let files = ViewFiles::new(
                Arc::new(Tell(Mutex::new(sender))),
                Arc::new(move |path: &Path| lock(&mark).push(path.to_owned())),
            )
            .with_way(way)
            .with_waits(waits);
            Self {
                _clean: clean,
                home,
                folder,
                files,
                told,
                marked,
            }
        }

        /// What the fake ssh does from now on (see [`fake_ssh`]).
        pub(super) fn mode(&self, mode: &str) {
            fs::write(self.home.join("fake-mode"), mode).expect("a mode");
        }

        pub(super) fn pipe(&self) -> PathBuf {
            self.folder.dir().join(PIPE)
        }

        /// A file the person gave, of `bytes`.
        pub(super) fn give(&self, bytes: &[u8]) -> String {
            let path = self.home.join("given.bin");
            fs::write(&path, bytes).expect("a file");
            let handle = "1".repeat(32);
            self.files
                .keep_given(&handle, GivenFile::of(&path).expect("a source"));
            handle
        }

        /// A place the person chose to save in.
        pub(super) fn place(&self, name: &str) -> (String, PathBuf) {
            let target = self.home.join(name);
            let handle = "2".repeat(32);
            self.files.keep_save(&handle, target.clone());
            (handle, target)
        }

        pub(super) fn next(&self) -> Told {
            self.told
                .recv_timeout(Duration::from_secs(10))
                .expect("the session was told")
        }

        /// Nothing more was told, though the transfer had time to say it.
        pub(super) fn nothing_more(&self) {
            thread::sleep(Duration::from_millis(150));
            assert_eq!(self.told.try_recv().ok(), None);
        }

        /// What is in the folder besides its marker.
        pub(super) fn left_in_folder(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.folder.dir())
                .expect("a listing")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name != crate::stage::MARKER)
                .collect();
            names.sort();
            names
        }

        /// Every file in the home's top level that is a part.
        pub(super) fn parts(&self) -> Vec<String> {
            fs::read_dir(&self.home)
                .expect("a listing")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".pencere-part"))
                .collect()
        }
    }

    /// A channel that runs a script for real with `sh`, in a home of its own.
    struct Sh(PathBuf);

    impl crate::kablo::install::Channel for Sh {
        fn run(&self, script: &str, input: &[u8]) -> io::Result<crate::kablo::install::Reply> {
            let home = crate::upload::sq(&self.0.to_string_lossy());
            crate::kablo::install::run_command(
                &[
                    "sh".into(),
                    "-c".into(),
                    format!("cd {home} && HOME={home} {script}"),
                ],
                input,
                Duration::from_secs(20),
            )
        }
    }

    /// What a server offers a program that runs there, as a pane offers it: its folder, made by the script that makes
    /// it in `home`, and the way a transfer reaches it, over `served` (the commands run here).
    pub(in crate::native_view) fn server_offer(
        home: &Path,
        token: &str,
        served: Served,
    ) -> stage::Offered {
        fs::create_dir_all(home).expect("a home");
        let folder =
            crate::kablo::install::prepare_stage(&Sh(home.to_owned()), token).expect("a folder");
        stage::Offered::server(&folder, Arc::new(Fixed(served))).expect("an offer")
    }

    /// The connection a way reaches the server by.
    struct Fixed(Served);

    impl stage::Reach for Fixed {
        fn run(&self, script: &str, wait: Duration) -> Result<RemoteCommand, String> {
            self.0.sh(script, Ask::Never, wait)
        }

        fn key(&self) -> String {
            "fixed".to_owned()
        }
    }

    /// An ssh that runs its last word (the command) here, in `home`, and does what the file
    /// `fake-mode` there says besides: `refuse` is a connection that goes at once, `tee` keeps
    /// what it is sent, `die-after:N` loses the connection (the process is killed, as a stream
    /// that has no exit status) after N bytes of the script's output (`dd` of a byte at a time
    /// writes what it has read at once, which `head` does not), `leave-after:N` after N bytes of
    /// what it is sent.
    fn fake_ssh(home: &Path) -> String {
        format!(
            r#"#!/bin/sh
for last; do :; done
HOME={home}
export HOME
cd "$HOME" || exit 1
mode=$(cat "$HOME/fake-mode" 2>/dev/null)
case $mode in
  refuse) kill -9 $$;;
  tee) tee "$HOME/stdin-log" | sh -c "$last"; exit $?;;
  die-after:*) sh -c "$last" | dd bs=1 count="${{mode#die-after:}}" 2>/dev/null; kill -9 $$;;
  leave-after:*) head -c "${{mode#leave-after:}}" | sh -c "$last"; kill -9 $$;;
  stall-after:*) sh -c "$last" | dd bs=1 count="${{mode#stall-after:}}" 2>/dev/null; sleep 60; exit 0;;
esac
exec sh -c "$last"
"#,
            home = crate::upload::sq(&home.to_string_lossy())
        )
    }

    /// Bytes that are not the same from one piece to the next.
    pub(super) fn bytes(len: usize) -> Vec<u8> {
        (0..len)
            .map(|at| u8::try_from((at * 31 + at / 251) % 256).unwrap_or(0))
            .collect()
    }

    /// How long a program's read of a pipe may take before the test fails instead of waiting.
    const READ_WITHIN: Duration = Duration::from_secs(10);

    /// What a program does with a pipe it was told of: opens it to read, waiting for the writer,
    /// and reads to the end, as a program that does not use the kit may.
    pub(super) fn read_pipe(path: PathBuf) -> Program {
        let (ended, read) = mpsc::channel::<()>();
        let pipe = path.clone();
        let thread = thread::spawn(move || {
            // Dropped however the read ends, a panic included.
            let _ended = ended;
            let mut pipe = File::open(pipe).expect("the pipe opens");
            let mut got = Vec::new();
            pipe.read_to_end(&mut got).expect("the pipe reads");
            got
        });
        Program { path, read, thread }
    }

    /// A program reading a pipe on a thread of its own ([`read_pipe`]).
    pub(super) struct Program {
        path: PathBuf,
        read: Receiver<()>,
        thread: thread::JoinHandle<Vec<u8>>,
    }

    impl Program {
        /// What the program read, once its read has come to the end of the pipe. A read that has
        /// not ended within [`READ_WITHIN`] fails the test by name instead of holding it for
        /// ever; its thread is left where it waits.
        #[track_caller]
        pub(super) fn join(self) -> thread::Result<Vec<u8>> {
            if let Err(RecvTimeoutError::Timeout) = self.read.recv_timeout(READ_WITHIN) {
                panic!(
                    "the program's read of {} has not ended within {READ_WITHIN:?}: \
                     no end of the pipe reached it",
                    self.path.display()
                );
            }
            self.thread.join()
        }
    }

    #[test]
    fn a_file_is_poured_into_the_pipe_and_the_pipe_is_gone_when_the_session_hears_it_ended() {
        let rig = Rig::new("pour");
        let file = bytes(3 * 1024 * 1024 + 17);
        let handle = rig.give(&file);
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(1, Ok(file.len() as u64)));
        assert!(
            program.join().expect("the program") == file,
            "the same bytes"
        );
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
        rig.nothing_more();
    }

    #[test]
    fn a_file_is_poured_from_the_offset_and_the_end_it_reports_is_the_files() {
        let rig = Rig::new("offset");
        let file = bytes(200_000);
        let handle = rig.give(&file);
        rig.files.stage(3, &handle, 150_000, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(3));
        let program = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(3, Ok(200_000)));
        assert!(program.join().expect("the program") == file[150_000..]);
        // From the end of the file: nothing to pour, and the end is where it was asked for.
        rig.files.stage(4, &handle, 200_000, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(4));
        let program = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(4, Ok(200_000)));
        assert!(program.join().expect("the program").is_empty());
    }

    /// How many stages with nothing to pour the next test tries: macOS leaves a reader without its
    /// end now and then, not every time.
    const NOTHING_TRIES: u32 = 400;

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_reader_waiting_on_a_pipe_with_nothing_to_pour_is_given_its_end() {
        // A writer that looks for the reader every millisecond: the stages take less.
        let waits = Waits {
            look_again: Duration::from_millis(1),
            ..Waits::default()
        };
        let rig = Rig::with_waits("nothing", waits);
        let handle = rig.give(&bytes(1000));
        for transfer in 1..=NOTHING_TRIES {
            rig.files.stage(transfer, &handle, 1000, PIPE);
            assert_eq!(rig.next(), Told::PipeReady(transfer));
            let program = read_pipe(rig.pipe());
            assert_eq!(rig.next(), Told::Staged(transfer, Ok(1000)));
            assert!(
                program.join().expect("the program").is_empty(),
                "stage {transfer}"
            );
        }
    }

    #[test]
    fn a_stage_that_cannot_begin_is_answered_without_a_pipe() {
        let rig = Rig::new("refused");
        let handle = rig.give(b"0123456789");
        // Past the end of the file.
        rig.files.stage(1, &handle, 11, PIPE);
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Size)));
        // A file that is not what it was when it was given.
        fs::write(rig.home.join("given.bin"), b"0123456789ABC").expect("a file");
        rig.files.stage(2, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::Staged(2, Err(StageError::Gone)));
        // A handle the table does not have.
        rig.files.stage(3, &"9".repeat(32), 0, PIPE);
        assert_eq!(rig.next(), Told::Staged(3, Err(StageError::Gone)));
        // A name that is not one the session gives is never part of a path.
        rig.files.stage(4, &handle, 0, "../escape");
        assert_eq!(rig.next(), Told::Staged(4, Err(StageError::Io)));
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    #[test]
    fn a_file_that_changes_while_it_is_poured_is_gone() {
        let rig = Rig::new("changes");
        let file = bytes(2 * 1024 * 1024);
        let handle = rig.give(&file);
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        fs::OpenOptions::new()
            .write(true)
            .open(rig.home.join("given.bin"))
            .expect("the file")
            .set_modified(SystemTime::now() + Duration::from_secs(60))
            .expect("a new time");
        let program = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Gone)));
        let _ = program.join();
    }

    #[test]
    fn a_program_that_closes_its_end_early_fails_the_transfer() {
        let rig = Rig::new("closes");
        let handle = rig.give(&bytes(4 * 1024 * 1024));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let path = rig.pipe();
        let program = thread::spawn(move || {
            let mut pipe = File::open(path).expect("the pipe opens");
            let mut some = vec![0; 1000];
            pipe.read_exact(&mut some).expect("a little");
        });
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Io)));
        program.join().expect("the program");
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    #[test]
    fn a_pipe_the_program_never_opens_is_waited_for_a_while_and_then_io() {
        let waits = Waits {
            opened_within: Duration::from_millis(150),
            ..Waits::default()
        };
        let rig = Rig::with_waits("never", waits);
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        assert!(
            rig.pipe().exists(),
            "the pipe is there while it is waited for"
        );
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Io)));
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    /// A file another pane's program is writing is poured as it is written: the pipe is not told of
    /// before the first byte is there, and the end is told when the file is whole.
    #[test]
    fn a_file_that_is_being_written_is_poured_as_it_comes() {
        let rig = Rig::new("relayed");
        let file = bytes(3 * 1024 * 1024 + 5);
        let part = rig.home.join("relayed.part");
        let stream = Stream::new(file.len() as u64, None, || {});
        let handle = "3".repeat(32);
        rig.files.keep_relayed(&handle, Arc::clone(&stream));
        rig.files.stage(1, &handle, 0, PIPE);
        // Nothing has come: the program is not told of a pipe it would wait for in vain.
        rig.nothing_more();
        let writing = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&part)
            .expect("a part");
        stream.begin(writing.try_clone().expect("a descriptor"));
        let first = 1024 * 1024;
        writing.write_all_at(&file[..first], 0).expect("written");
        stream.advance(first as u64);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = read_pipe(rig.pipe());
        // The rest comes while the program reads: the pour waits for it, it does not end short.
        thread::sleep(Duration::from_millis(100));
        assert!(!stream.is_whole());
        writing
            .write_all_at(&file[first..], first as u64)
            .expect("written");
        stream.advance(file.len() as u64);
        // Every byte is there and the file is not whole: the last byte and the end wait.
        thread::sleep(Duration::from_millis(100));
        rig.nothing_more();
        stream.finish();
        assert_eq!(rig.next(), Told::Staged(1, Ok(file.len() as u64)));
        assert!(
            program.join().expect("the program") == file,
            "the same bytes"
        );
    }

    /// A file that does not come whole ends the stage that waited for it, and a stage taken back
    /// while it waits ends at once.
    #[test]
    fn a_stage_of_a_file_that_breaks_or_is_taken_back_while_it_waits_ends() {
        let rig = Rig::new("relayed-ends");
        let stream = Stream::new(1000, None, || {});
        let handle = "4".repeat(32);
        rig.files.keep_relayed(&handle, Arc::clone(&stream));
        rig.files.stage(1, &handle, 0, PIPE);
        rig.nothing_more();
        stream.fail();
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Gone)));
        let waiting = Stream::new(1000, None, || {});
        let other = "5".repeat(32);
        rig.files.keep_relayed(&other, waiting);
        rig.files.stage(2, &other, 0, PIPE);
        rig.nothing_more();
        rig.files.unstage(2);
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
        rig.nothing_more();
    }

    #[test]
    fn a_stage_taken_back_ends_at_once_takes_its_pipe_and_tells_nothing() {
        let rig = Rig::new("unstage");
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        rig.files.unstage(1);
        assert!(!rig.pipe().exists(), "the pipe goes with the call");
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
        rig.nothing_more();
        // A transfer that is not out is nothing to take back.
        rig.files.unstage(9);
    }

    #[test]
    fn the_views_end_takes_the_transfers_with_it() {
        let rig = Rig::new("ends");
        let file = bytes(4 * 1024 * 1024);
        let handle = rig.give(&file);
        let (save, target) = rig.place("out.bin");
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let fetch_pipe = "5".repeat(32);
        rig.files.fetch(2, &save, 0, 10, &fetch_pipe);
        assert_eq!(rig.next(), Told::PipeReady(2));
        assert_eq!(rig.parts().len(), 1, "the part of the fetch is there");
        let Rig {
            files,
            folder,
            home,
            told,
            ..
        } = &rig;
        files.end_transfers();
        assert!(!folder.dir().join(PIPE).exists());
        assert!(!folder.dir().join(&fetch_pipe).exists());
        wait_until("the part to go", || {
            fs::read_dir(home)
                .expect("a listing")
                .flatten()
                .all(|entry| {
                    !entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".pencere-part")
                })
        });
        wait_until("the transfers to end", || files.open_transfers() == 0);
        assert!(!target.exists());
        thread::sleep(Duration::from_millis(100));
        assert_eq!(told.try_recv().ok(), None);
    }

    #[test]
    fn dropping_the_files_takes_the_pipes_at_once() {
        let rig = Rig::new("drop");
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let Rig { files, folder, .. } = rig;
        let pipe = folder.dir().join(PIPE);
        assert!(pipe.exists());
        drop(files);
        assert!(!pipe.exists());
    }

    #[test]
    fn a_pipe_the_program_fills_is_saved_whole_under_the_places_name() {
        let rig = Rig::new("fetch");
        let file = bytes(3 * 1024 * 1024 + 5);
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let path = rig.pipe();
        let sent = file.clone();
        let program = thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            pipe.write_all(&sent).expect("the bytes");
        });
        assert_eq!(rig.next(), Told::Fetched(1, Ok(file.len() as u64)));
        program.join().expect("the program");
        assert!(fs::read(&target).expect("the saved file") == file);
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
        assert_eq!(*lock(&rig.marked), [target], "marked as a saved file is");
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
    }

    /// Fills the pipe of a fetch with `bytes` and closes it.
    pub(super) fn fill(rig: &Rig, bytes: Vec<u8>) -> thread::JoinHandle<()> {
        let path = rig.pipe();
        thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            let _ = pipe.write_all(&bytes);
        })
    }

    /// A place an application asked for of a drag out of a view, `size` bytes long, and how its
    /// promise ended.
    fn asked_for(rig: &Rig, name: &str, size: u64) -> (String, PathBuf, mpsc::Receiver<Ending>) {
        let target = rig.home.join(name);
        let handle = "3".repeat(32);
        let (sender, receiver) = mpsc::channel();
        let settle = Settle::new(move |ending| {
            let _ = sender.send(ending);
        });
        rig.files
            .keep_dropped(&handle, target.clone(), size, settle);
        (handle, target, receiver)
    }

    fn promise_end(receiver: &mpsc::Receiver<Ending>) -> Ending {
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the promise ended")
    }

    #[test]
    fn a_pipe_the_program_fills_is_named_once_for_the_application_that_asked_for_the_file() {
        let rig = Rig::new("asked");
        let file = bytes(300 * 1024 + 7);
        let (handle, target, ending) = asked_for(&rig, "out.bin", file.len() as u64);
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, file.clone());
        assert_eq!(rig.next(), Told::Fetched(1, Ok(file.len() as u64)));
        program.join().expect("the program");
        assert!(fs::read(&target).expect("the file") == file);
        assert_eq!(promise_end(&ending), Ending::Done);
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(*lock(&rig.marked), [target]);
        // It is kept: it is not given up now.
        assert_eq!(rig.files.stop_place(&handle, Ending::Cancelled), None);
    }

    /// A program that writes a file it carries into another pane's place through a pipe, as it does
    /// with `write`, is read as it writes: the stream of the place is told how far the part is.
    #[test]
    fn a_pipe_the_program_fills_feeds_the_stream_of_a_file_that_is_read_as_it_is_written() {
        let rig = Rig::new("fetch-streamed");
        let file = bytes(300 * 1024 + 7);
        let stream = Stream::new(file.len() as u64, None, || {});
        let target = rig.home.join("streamed.bin");
        let handle = "3".repeat(32);
        rig.files.keep_dropped(
            &handle,
            target.clone(),
            file.len() as u64,
            Settle::streamed(Arc::clone(&stream), |_| {}),
        );
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let path = rig.pipe();
        let sent = file.clone();
        let program = thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            pipe.write_all(&sent).expect("the bytes");
        });
        assert_eq!(rig.next(), Told::Fetched(1, Ok(file.len() as u64)));
        program.join().expect("the program");
        // What a pane that reads it asks of the stream is the file, and it is whole.
        wait_until("the stream to be whole", || stream.is_whole());
        let read = stream.read(0, file.len() as u64).expect("the bytes");
        assert!(read == file, "the stream holds what the pipe carried");
        assert!(fs::read(&target).expect("the saved file") == file);
    }

    #[test]
    fn a_file_that_is_at_the_place_is_not_replaced_by_a_fetch_and_the_new_one_takes_the_next_name()
    {
        let rig = Rig::new("exists");
        let file = bytes(1000);
        let (handle, target, ending) = asked_for(&rig, "out.bin", file.len() as u64);
        fs::write(&target, b"the person's own").expect("a file");
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, file.clone());
        assert_eq!(rig.next(), Told::Fetched(1, Ok(file.len() as u64)));
        program.join().expect("the program");
        assert_eq!(fs::read(&target).expect("the file"), b"the person's own");
        let landed = rig.home.join("out 2.bin");
        assert!(fs::read(&landed).expect("the file") == file);
        assert_eq!(promise_end(&ending), Ending::Done);
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(*lock(&rig.marked), [landed]);
    }

    /// A name that is taken and cannot be numbered (the longest a name may be) is a failure of naming
    /// after the last byte: the program is told on the pipe's way too, and nothing is left.
    #[test]
    fn a_taken_name_that_cannot_be_numbered_is_told_to_the_program_by_a_fetch() {
        let rig = Rig::new("unnumbered");
        let file = bytes(1000);
        let name = format!("{}.bin", "a".repeat(251));
        let (handle, target, ending) = asked_for(&rig, &name, file.len() as u64);
        fs::write(&target, b"the person's own").expect("a file");
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, file);
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Io)));
        program.join().expect("the program");
        assert_eq!(fs::read(&target).expect("the file"), b"the person's own");
        assert!(matches!(promise_end(&ending), Ending::Failed(_)));
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert!(lock(&rig.marked).is_empty());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    /// A program that says another length than the view did is not sent for: it is told `size`
    /// before a pipe is made, and the promise fails.
    #[test]
    fn a_fetch_of_another_length_than_the_view_said_is_size_before_any_pipe() {
        let rig = Rig::new("another-size");
        let (handle, target, ending) = asked_for(&rig, "out.bin", 100);
        rig.files.fetch(1, &handle, 0, 101, PIPE);
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Size)));
        assert!(matches!(promise_end(&ending), Ending::Failed(_)));
        assert!(!target.exists());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    /// A file of no bytes is fetched through a pipe that carries none, and named like any other.
    #[test]
    fn a_pipe_that_carries_no_bytes_names_an_empty_file_for_the_application_that_asked() {
        let rig = Rig::new("asked-empty");
        let (handle, target, ending) = asked_for(&rig, "empty.bin", 0);
        rig.files.fetch(1, &handle, 0, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, Vec::new());
        assert_eq!(rig.next(), Told::Fetched(1, Ok(0)));
        program.join().expect("the program");
        assert_eq!(fs::read(&target).expect("the file"), b"");
        assert_eq!(promise_end(&ending), Ending::Done);
        assert_eq!(rig.parts(), Vec::<String>::new());
    }

    /// A fetch that fails ends the promise: the session will not let the program send it again.
    #[test]
    fn a_pipe_that_ends_short_fails_the_promise_of_the_application_that_asked() {
        let rig = Rig::new("short");
        let (handle, target, ending) = asked_for(&rig, "out.bin", 100);
        rig.files.fetch(1, &handle, 0, 100, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, bytes(90));
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Size)));
        program.join().expect("the program");
        assert!(matches!(promise_end(&ending), Ending::Failed(_)));
        assert!(!target.exists());
        assert_eq!(rig.parts(), Vec::<String>::new());
    }

    /// The terminal gives the place up while the program is sending: the fetch is taken back (its
    /// id is the caller's to answer), the part goes, the promise is cancelled and the file is
    /// never named, whatever has come.
    #[test]
    fn a_place_given_up_while_the_program_sends_stops_the_fetch_and_names_nothing() {
        let rig = Rig::new("stopped");
        let file = bytes(64 * 1024);
        let (handle, target, ending) = asked_for(&rig, "out.bin", file.len() as u64 * 4);
        rig.files.fetch(7, &handle, 0, file.len() as u64 * 4, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(7));
        assert_eq!(
            rig.files.watch(&handle, 0),
            Watch::Moving(1),
            "a fetch is under way"
        );
        let path = rig.pipe();
        let sender = thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            // The first of it, and then the program waits to be told to stop.
            let _ = pipe.write_all(&file);
            thread::sleep(Duration::from_millis(500));
        });
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            rig.files.stop_place(&handle, Ending::Cancelled),
            Some(vec![7])
        );
        assert_eq!(promise_end(&ending), Ending::Cancelled);
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
        sender.join().expect("the program");
        assert!(!target.exists());
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
        // A transfer taken back tells the session nothing: it is the caller who answers.
        rig.nothing_more();
    }

    #[test]
    fn a_pipe_that_ends_short_or_holds_more_is_size_and_leaves_no_part_and_no_file() {
        let rig = Rig::new("size");
        let (handle, target) = rig.place("out.bin");
        for (transfer, sent) in [(1, 90), (2, 106)] {
            rig.files.fetch(transfer, &handle, 0, 100, PIPE);
            assert_eq!(rig.next(), Told::PipeReady(transfer));
            let program = fill(&rig, bytes(sent));
            assert_eq!(
                rig.next(),
                Told::Fetched(transfer, Err(FetchError::Size)),
                "{sent} bytes for 100"
            );
            program.join().expect("the program");
            assert!(!target.exists());
            assert_eq!(rig.parts(), Vec::<String>::new());
            assert_eq!(rig.left_in_folder(), Vec::<String>::new());
            wait_until("the transfer to be over", || {
                rig.files.open_transfers() == 0
            });
        }
    }

    #[test]
    fn a_pipe_nobody_writes_is_waited_for_a_while_and_then_io_with_no_part() {
        let waits = Waits {
            opened_within: Duration::from_millis(150),
            ..Waits::default()
        };
        let rig = Rig::with_waits("silent", waits);
        let (handle, _) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, 100, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Io)));
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
    }

    #[test]
    fn a_fetch_taken_back_leaves_no_part_and_no_pipe_and_tells_nothing() {
        let rig = Rig::new("fetch-back");
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, 100, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        assert_eq!(rig.parts().len(), 1);
        rig.files.unstage(1);
        wait_until("the part to go", || rig.parts().is_empty());
        assert!(!rig.pipe().exists());
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
        assert!(!target.exists());
        rig.nothing_more();
    }

    #[test]
    fn a_fetch_that_cannot_begin_is_answered_without_a_pipe() {
        let rig = Rig::new("fetch-refused");
        let (handle, _) = rig.place("out.bin");
        // Bytes after the first with no part of the earlier try to add them to.
        rig.files.fetch(1, &handle, 40, 100, PIPE);
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Size)));
        // A place whose folder is gone.
        let lost = "3".repeat(32);
        rig.files
            .keep_save(&lost, rig.home.join("no-such-folder").join("out.bin"));
        rig.files.fetch(2, &lost, 0, 100, PIPE);
        assert_eq!(rig.next(), Told::Fetched(2, Err(FetchError::Io)));
        // A handle that names no place to save in.
        rig.files.fetch(3, &"8".repeat(32), 0, 100, PIPE);
        assert_eq!(rig.next(), Told::Fetched(3, Err(FetchError::Io)));
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
        assert_eq!(rig.parts(), Vec::<String>::new());
    }

    /// A fetch that never began is the end of its place: the application that asked for the file is
    /// told at once, not when the program has been silent long enough.
    #[test]
    fn a_fetch_that_never_began_ends_the_promise_of_its_place() {
        let rig = Rig::new("fetch-not-begun");
        let (handle, _target, ending) = asked_for(&rig, "out.bin", 100);
        // A name that is no pipe's is never made a pipe of.
        rig.files.fetch(1, &handle, 0, 100, "not-a-pipe");
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Io)));
        assert!(matches!(promise_end(&ending), Ending::Failed(_)));
        assert_eq!(rig.parts(), Vec::<String>::new());
    }

    #[test]
    fn files_not_offered_a_folder_answer_io_and_make_no_pipe() {
        let (sender, told) = mpsc::channel();
        let files = ViewFiles::new(Arc::new(Tell(Mutex::new(sender))), Arc::new(|_: &Path| {}));
        files.stage(1, &"1".repeat(32), 0, PIPE);
        files.fetch(2, &"2".repeat(32), 0, 10, PIPE);
        assert_eq!(
            told.recv_timeout(Duration::from_secs(1)).ok(),
            Some(Told::Staged(1, Err(StageError::Io)))
        );
        assert_eq!(
            told.recv_timeout(Duration::from_secs(1)).ok(),
            Some(Told::Fetched(2, Err(FetchError::Io)))
        );
    }
}
