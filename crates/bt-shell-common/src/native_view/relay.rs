//! A file that crosses from the pane whose program carries it to the pane whose program reads it,
//! written by the one and read by the other **at once** (specification §8.13).
//!
//! The bytes go through bateri's own folder on this Mac, because the two programs may be on
//! different machines and no byte of one reaches the other any other way. The source's program
//! writes the file as it writes the place of any application's promise (a part beside the place,
//! [`super::files`]); the target's program reads it by its handle, by position, as it reads a file
//! the person gave. What joins them is a [`Stream`]: how many bytes of the file are there, whether
//! the file is whole, and the descriptor of the part, which is read where it is written and keeps
//! meaning the same file when the part is given its name.
//!
//! **A read is answered when the bytes it asks for are there**, not when the file is whole: the
//! target's program reads the first bytes while the source's program is still sending the last,
//! and the two legs overlap however large the file is. **The end is told only by a file that is
//! whole** (the source's program has finished and the place has its name): a read that would reach
//! the last byte, and an empty one at the end, wait for it, so that a program is never told a file
//! has ended that is going to fail. A file that fails (the program ends short, the place is given
//! up, the pane closes) breaks the stream, and what waits on it is told the file is gone.
//!
//! **What is kept is what has not been read.** The file is deleted once the target has read it from
//! one end to the other, or lets go of it (its view ends); until then it is there, because a read
//! is addressed by position and a program asks for the same bytes again when its `data` was dropped
//! (§4.8), or reads the end of a file before its beginning. How much
//! is written and not yet read ([`Stream::unread`]) is what a folder's next file waits on past
//! [`WINDOW`]: **the files of a folder cross one at a time at the window's pace, and a single file
//! is never held** (the largest file that crosses is what the disk has free, less its floor).
//!
//! **A file whose length is not known** ([`Stream::of_unknown_size`]) is one of a folder another pane's
//! program is sending (§8.14: the host says no length of a file that is still being written): a
//! read of it is answered when the bytes it asks for are all there (a short answer comes only with
//! the end), and its length is said when the file is whole ([`Stream::finish_sized`]).

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use bt_core::pencere::{FileError, StageError};

use super::files::{lock, read_error};

/// How many bytes written and not yet read a folder's next file waits for (the next
/// file's `made` is held while this much of the ones before it is still in bateri's folder).
pub const WINDOW: u64 = 16 * 1024 * 1024;

/// Where the file stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The source's program is still sending it.
    Open,
    /// The file is whole and has its name.
    Whole,
    /// It will not be: nothing more comes, and nothing that waits for it is answered.
    Broken,
}

struct State {
    /// The part, read by the descriptor the writer opened it with; `None` before the first byte
    /// and after the file was deleted.
    file: Option<Arc<File>>,
    /// How long the file is: [`UNKNOWN`] until it is whole, for a file whose length was not said.
    size: u64,
    written: u64,
    /// How much of the file has been read **in order from its start**: a read that begins where
    /// the ones before it ended makes it longer, and one that does not (a program that reads the
    /// end of a file first) does not, so that the file is deleted only when it has been read
    /// from end to end and never from under a program that asks for the rest.
    consumed: u64,
    end: End,
    /// The file was deleted (it was read to its end, or let go).
    deleted: bool,
    /// The file is not wanted (the reader will not open it): what it was written for it is deleted and
    /// what comes of it after is not kept.
    forgone: bool,
    /// What was written and not read is not counted by the folder's window any more (the file was
    /// deleted, or failed).
    released: bool,
}

/// The length of a file whose length is not known yet.
const UNKNOWN: u64 = u64::MAX;

/// What the files of one folder that crosses share: how much is written and not yet read of all of
/// them (what the folder's next file waits for), and who is told when the one side has moved that
/// the other waits on: the reader when bytes come, the writer when bytes are read.
#[derive(Default)]
pub struct Link {
    unread: AtomicU64,
    /// How many bytes were read in all: a reader that reads nothing for a while is a reader that is stuck,
    /// which is what the program that waits for it is watched for.
    read: AtomicU64,
    reader: Mutex<Option<Waker>>,
    writer: Mutex<Option<Waker>>,
}

/// What a side of a [`Link`] is told with, on whichever thread the other side moved.
pub type Waker = Box<dyn Fn() + Send + Sync>;

impl Link {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// How many bytes are written and not yet read of the files of the folder.
    #[must_use]
    pub fn unread(&self) -> u64 {
        self.unread.load(Ordering::Acquire)
    }

    /// How many bytes of the files of the folder were read, in all.
    #[must_use]
    pub fn read(&self) -> u64 {
        self.read.load(Ordering::Acquire)
    }

    /// The reader is told with `waker` whenever something it waits on has changed.
    pub fn on_reader(&self, waker: Waker) {
        *lock(&self.reader) = Some(waker);
    }

    /// The writer is told with `waker` whenever bytes were read, or a file was let go of.
    pub fn on_writer(&self, waker: Waker) {
        *lock(&self.writer) = Some(waker);
    }

    pub(super) fn wake_reader(&self) {
        if let Some(waker) = &*lock(&self.reader) {
            waker();
        }
    }

    pub(super) fn wake_writer(&self) {
        if let Some(waker) = &*lock(&self.writer) {
            waker();
        }
    }

    fn add(&self, bytes: u64) {
        self.unread.fetch_add(bytes, Ordering::AcqRel);
    }

    fn sub(&self, bytes: u64) {
        self.read.fetch_add(bytes, Ordering::AcqRel);
        self.unread
            .update(Ordering::AcqRel, Ordering::Acquire, |unread| {
                unread.saturating_sub(bytes)
            });
    }
}

/// Whether the bytes a read asks for can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readable {
    Now,
    /// Not yet: they will be, or the stream will break.
    Later,
    /// Never: the stream broke, or the file was deleted.
    Never,
}

/// A file written by one program and read by another.
pub struct Stream {
    /// What is deleted with the file: the folder it is in, or the file itself (the part of a file of a
    /// folder).
    dir: Option<PathBuf>,
    state: Mutex<State>,
    wake: Condvar,
    /// Said, on the writer's thread and with no lock held, whenever something that a read waits on
    /// changed: the way a pane that parked a read finds out.
    told: Box<dyn Fn() + Send + Sync>,
    /// What the files of the folder this one is of share, if it is one.
    link: Option<Arc<Link>>,
}

impl Stream {
    /// A file of `size` bytes that is to be written; `dir` is the folder it is written in, deleted
    /// when the file is read to its end or let go, and `told` is called whenever bytes come or the
    /// file ends.
    pub fn new(
        size: u64,
        dir: Option<PathBuf>,
        told: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            dir,
            state: Mutex::new(Self::begun(size)),
            wake: Condvar::new(),
            told: Box::new(told),
            link: None,
        })
    }

    /// A file of a folder that is to be written, whose length is not known until it is whole: the part
    /// is at `path`, which is deleted with the file, and what is written and not read of it counts for
    /// the folder's window ([`Link::unread`]), whose reader is told when bytes come.
    #[must_use]
    pub fn of_unknown_size(path: PathBuf, link: Arc<Link>) -> Arc<Self> {
        let told = Arc::clone(&link);
        Arc::new(Self {
            dir: Some(path),
            state: Mutex::new(Self::begun(UNKNOWN)),
            wake: Condvar::new(),
            told: Box::new(move || told.wake_reader()),
            link: Some(link),
        })
    }

    fn begun(size: u64) -> State {
        State {
            file: None,
            size,
            written: 0,
            consumed: 0,
            end: End::Open,
            deleted: false,
            forgone: false,
            released: false,
        }
    }

    /// How long the file will be: [`u64::MAX`] while it is not known.
    #[must_use]
    pub fn size(&self) -> u64 {
        lock(&self.state).size
    }

    /// Where the part is, and so what is deleted with the file.
    #[must_use]
    pub(super) fn path(&self) -> Option<&std::path::Path> {
        self.dir.as_deref()
    }

    /// The writer made the part: `file` is its descriptor, which can be read as well as written.
    pub(super) fn begin(&self, file: File) {
        {
            let mut state = lock(&self.state);
            if state.deleted || state.end != End::Open {
                // A file nobody wants (it was let go of before its part was made) is not kept: what is
                // written to it goes nowhere.
                if state.deleted
                    && let Some(path) = &self.dir
                {
                    remove_path(path);
                }
                return;
            }
            state.file = Some(Arc::new(file));
        }
        self.changed();
    }

    /// The writer has written the first `written` bytes.
    pub(super) fn advance(&self, written: u64) {
        {
            let mut state = lock(&self.state);
            let more = written.saturating_sub(state.written);
            state.written += more;
            if more > 0
                && !state.released
                && let Some(link) = &self.link
            {
                link.add(more);
            }
        }
        self.changed();
    }

    /// The file is whole and has its name.
    pub(super) fn finish(&self) {
        let read = {
            let mut state = lock(&self.state);
            if state.end == End::Open {
                if state.size == UNKNOWN {
                    state.size = state.written;
                }
                state.end = End::Whole;
                state.consumed >= state.size
            } else {
                false
            }
        };
        self.changed();
        if read {
            self.delete();
        }
    }

    /// The file is whole, and is `size` bytes long.
    pub(super) fn finish_sized(&self, size: u64) {
        let read = {
            let mut state = lock(&self.state);
            if state.end == End::Open {
                state.size = size;
                let more = size.saturating_sub(state.written);
                state.written += more;
                if more > 0
                    && !state.released
                    && let Some(link) = &self.link
                {
                    link.add(more);
                }
                state.end = End::Whole;
                state.consumed >= state.size
            } else {
                false
            }
        };
        self.changed();
        // A file whose length was not known was poured as far as it was written, and its last byte
        // was read before there was an end to read it to: [`Self::consumed`] found it not yet whole.
        // The read is over, so it is deleted here (and a file whose size was known, read to its
        // end while still being written, is no different).
        if read {
            self.delete();
        }
    }

    /// The file will not be whole: what waits for it is told it is gone.
    pub(super) fn fail(&self) {
        let freed = {
            let mut state = lock(&self.state);
            let mut freed = false;
            if state.end == End::Open {
                state.end = End::Broken;
                freed = self.release(&mut state);
            }
            freed
        };
        self.changed();
        if freed && let Some(link) = &self.link {
            link.wake_writer();
        }
    }

    /// What was written and not read no longer counts for the folder's window: `true` where it did.
    fn release(&self, state: &mut State) -> bool {
        if state.released {
            return false;
        }
        state.released = true;
        match &self.link {
            Some(link) => {
                link.sub(state.written.saturating_sub(state.consumed));
                true
            }
            None => false,
        }
    }

    fn changed(&self) {
        self.wake.notify_all();
        (self.told)();
    }

    /// Whether the file is whole.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        lock(&self.state).end == End::Whole
    }

    /// Whether the file is not wanted any more: nobody will read it, and what is written for it is
    /// not kept ([`Self::forgo`]).
    #[must_use]
    pub(super) fn is_forgone(&self) -> bool {
        lock(&self.state).forgone
    }

    /// How many bytes are written and not yet read: what a folder's next file is held for while it
    /// is [`WINDOW`] or more.
    #[must_use]
    pub fn unread(&self) -> u64 {
        let state = lock(&self.state);
        if state.deleted {
            return 0;
        }
        state.written.saturating_sub(state.consumed)
    }

    /// Whether the bytes `length` from `offset` can be given: those before the last are there when
    /// they are written, and the last, with everything that ends the file, when it is whole.
    #[must_use]
    pub fn readable(&self, offset: u64, length: u64) -> Readable {
        let state = lock(&self.state);
        Self::readable_in(&state, offset, length)
    }

    fn readable_in(state: &State, offset: u64, length: u64) -> Readable {
        if state.end == End::Broken {
            return Readable::Never;
        }
        let end = offset.saturating_add(length).min(state.size);
        let there = if end >= state.size {
            state.end == End::Whole
        } else {
            state.written >= end
        };
        if !there {
            return Readable::Later;
        }
        // What was deleted is gone, but the end of the file is still told: a read at its end asks
        // for nothing.
        if state.deleted && offset < state.size {
            return Readable::Never;
        }
        Readable::Now
    }

    /// Up to `length` bytes from `offset`, as a read of the file gives them: fewer where it ends.
    /// A read of what is not there yet is `gone` (the caller asks [`Self::readable`] first; the
    /// reads of a file that is going to be whole are parked until they can be given). A read that
    /// reaches the end deletes the file.
    pub(super) fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, FileError> {
        let (file, size) = {
            let state = lock(&self.state);
            if offset > state.size {
                // A file of a folder is read past its end by the reads a program has out when it is
                // told its end: they are answered with no bytes.
                return if self.link.is_some() && state.end == End::Whole {
                    Ok(Vec::new())
                } else {
                    Err(FileError::Range)
                };
            }
            if Self::readable_in(&state, offset, length) != Readable::Now {
                return Err(FileError::Gone);
            }
            (state.file.clone(), state.size)
        };
        let wanted = length.min(size - offset);
        let mut bytes = vec![0; usize::try_from(wanted).map_err(|_| FileError::Range)?];
        if wanted > 0 {
            let file = file.ok_or(FileError::Gone)?;
            fill(&file, &mut bytes, offset).map_err(|error| match error {
                Fill::Short => FileError::Gone,
                Fill::Io(error) => read_error(error),
            })?;
        }
        self.consumed(offset, offset + wanted);
        Ok(bytes)
    }

    /// Reads into `buffer` from `at`: what a transfer through a pipe pours from. Only what
    /// [`Self::wait`] said is there.
    pub(super) fn read_into(&self, buffer: &mut [u8], at: u64) -> io::Result<usize> {
        let file = lock(&self.state)
            .file
            .clone()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        file.read_at(buffer, at)
    }

    /// The reader has read the file from `from` to `to`; the file is deleted when what was read in
    /// order from its start reaches its end.
    pub(super) fn consumed(&self, from: u64, to: u64) {
        let (ended, freed) = {
            let mut state = lock(&self.state);
            let mut freed = false;
            if from <= state.consumed {
                let now = state.consumed.max(to.min(state.size));
                let more = now - state.consumed;
                state.consumed = now;
                if more > 0
                    && !state.released
                    && let Some(link) = &self.link
                {
                    link.sub(more);
                    freed = true;
                }
            }
            (
                state.consumed >= state.size && state.end == End::Whole,
                freed,
            )
        };
        if freed && let Some(link) = &self.link {
            link.wake_writer();
        }
        if ended {
            self.delete();
        }
    }

    /// Waits for bytes from `at` on, for a transfer on a thread of its own: how many can be read
    /// now (`0` where `at` is the end of a file that is whole), `None` where the transfer was
    /// taken back, an error where the file will not come. Looks at `cancel` every `look`.
    pub(super) fn wait(
        &self,
        at: u64,
        cancel: &AtomicBool,
        look: Duration,
    ) -> Option<Result<u64, StageError>> {
        let mut state = lock(&self.state);
        loop {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if state.end == End::Broken || (state.deleted && at < state.size) {
                return Some(Err(StageError::Gone));
            }
            if state.end == End::Whole && at >= state.size {
                return Some(Ok(0));
            }
            // The last byte waits for the file to be whole, as it does for a read.
            let limit = if state.end == End::Whole {
                state.size
            } else if state.written >= state.size {
                state.size.saturating_sub(1)
            } else {
                state.written
            };
            if limit > at {
                return Some(Ok(limit - at));
            }
            state = self
                .wake
                .wait_timeout(state, look)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Deletes the file: what is read from now on is gone, except the end of the file.
    pub fn delete(&self) {
        let freed = {
            let mut state = lock(&self.state);
            state.deleted = true;
            state.file = None;
            self.release(&mut state)
        };
        if let Some(path) = &self.dir {
            remove_path(path);
        }
        // What waits for it is answered as for a file that is gone.
        self.wake.notify_all();
        if freed && let Some(link) = &self.link {
            link.wake_writer();
        }
    }

    /// The reader will not read the file (the program left it out): it is deleted, and what the
    /// writer sends of it after is not kept.
    pub(super) fn forgo(&self) {
        lock(&self.state).forgone = true;
        self.delete();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // What is left of a file nobody holds any more (the views that wrote and read it ended).
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(link) = &self.link
            && !state.released
        {
            link.sub(state.written.saturating_sub(state.consumed));
        }
        if let Some(path) = &self.dir {
            remove_path(path);
        }
    }
}

/// Removes what is at `path`, a file or a folder with all that is in it; nothing is followed.
fn remove_path(path: &std::path::Path) {
    if fs::remove_file(path).is_err() {
        let _ = fs::remove_dir_all(path);
    }
}

enum Fill {
    /// The file ended before `buffer` was full.
    Short,
    Io(io::Error),
}

/// Reads `buffer.len()` bytes from `offset`.
fn fill(file: &File, buffer: &mut [u8], offset: u64) -> Result<(), Fill> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read_at(&mut buffer[filled..], offset + filled as u64) {
            Ok(0) => return Err(Fill::Short),
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Fill::Io(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A part and the stream of a file whose length is not known, in a folder of its own.
    fn unknown(name: &str, bytes: usize) -> (Arc<Stream>, PathBuf) {
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!("bateri-stream-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a folder");
        let part = dir.join("file.part");
        let mut file = fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&part)
            .expect("a part");
        file.write_all(&vec![7u8; bytes]).expect("written");
        let stream = Stream::of_unknown_size(part.clone(), Link::new());
        stream.begin(file);
        stream.advance(bytes as u64);
        (stream, part)
    }

    /// A file of a folder is poured as it is written, and with no length known the pour is offered
    /// every byte written, the last one too: it has read all of it before the file is whole, and
    /// that is when the file is deleted — not when the stream is dropped, which can be long after
    /// (the pour used to end with nothing left to read and no call to say so).
    #[test]
    fn a_file_of_unknown_length_read_to_its_last_byte_is_deleted_when_it_is_whole() {
        let cancel = AtomicBool::new(false);
        let look = Duration::from_millis(10);

        let mut folders = Vec::new();
        let (stream, part) = unknown("finish", 10);
        folders.push(part.parent().expect("its folder").to_owned());
        assert_eq!(stream.wait(0, &cancel, look), Some(Ok(10)));
        stream.consumed(0, 10);
        assert!(part.exists(), "not whole: it may yet grow");
        stream.finish();
        assert!(!part.exists(), "read to its end, whole: gone");
        assert_eq!(stream.wait(10, &cancel, look), Some(Ok(0)), "and it ends");

        let (stream, part) = unknown("finish-sized", 10);
        folders.push(part.parent().expect("its folder").to_owned());
        stream.consumed(0, 10);
        assert!(part.exists());
        stream.finish_sized(10);
        assert!(!part.exists(), "the same where the end comes with its size");

        // What is not read to the end is not deleted by the end coming.
        let (stream, part) = unknown("unread", 10);
        folders.push(part.parent().expect("its folder").to_owned());
        stream.consumed(0, 4);
        stream.finish();
        assert!(part.exists(), "a reader has six bytes to go");
        stream.consumed(4, 10);
        assert!(!part.exists(), "and the last of them deletes it, as before");
        for folder in folders {
            let _ = fs::remove_dir_all(folder);
        }
    }
}
