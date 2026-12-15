//! A file that crosses from the pane whose program carries it to the pane whose program reads it,
//! written by the one and read by the other **at once** (specification §8.13; set lspen/005,
//! decision 4).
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

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use bt_core::pencere::{FileError, StageError};

use super::files::{lock, read_error};

/// How many bytes written and not yet read a folder's next file waits for (decision 4: the next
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
    written: u64,
    /// How much of the file has been read **in order from its start**: a read that begins where
    /// the ones before it ended makes it longer, and one that does not (a program that reads the
    /// end of a file first) does not, so that the file is deleted only when it has been read
    /// from end to end and never from under a program that asks for the rest.
    consumed: u64,
    end: End,
    /// The file was deleted (it was read to its end, or let go).
    deleted: bool,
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
    size: u64,
    /// The folder the file is in, which is deleted with it.
    dir: Option<PathBuf>,
    state: Mutex<State>,
    wake: Condvar,
    /// Said, on the writer's thread and with no lock held, whenever something that a read waits on
    /// changed: the way a pane that parked a read finds out.
    told: Box<dyn Fn() + Send + Sync>,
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
            size,
            dir,
            state: Mutex::new(State {
                file: None,
                written: 0,
                consumed: 0,
                end: End::Open,
                deleted: false,
            }),
            wake: Condvar::new(),
            told: Box::new(told),
        })
    }

    /// How long the file will be.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The writer made the part: `file` is its descriptor, which can be read as well as written.
    pub(super) fn begin(&self, file: File) {
        {
            let mut state = lock(&self.state);
            if state.deleted || state.end != End::Open {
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
            state.written = state.written.max(written);
        }
        self.changed();
    }

    /// The file is whole and has its name.
    pub(super) fn finish(&self) {
        {
            let mut state = lock(&self.state);
            if state.end == End::Open {
                state.end = End::Whole;
            }
        }
        self.changed();
    }

    /// The file will not be whole: what waits for it is told it is gone.
    pub(super) fn fail(&self) {
        {
            let mut state = lock(&self.state);
            if state.end == End::Open {
                state.end = End::Broken;
            }
        }
        self.changed();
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
        self.readable_in(&state, offset, length)
    }

    fn readable_in(&self, state: &State, offset: u64, length: u64) -> Readable {
        if state.end == End::Broken {
            return Readable::Never;
        }
        let end = offset.saturating_add(length).min(self.size);
        let there = if end >= self.size {
            state.end == End::Whole
        } else {
            state.written >= end
        };
        if !there {
            return Readable::Later;
        }
        // What was deleted is gone, but the end of the file is still told: a read at its end asks
        // for nothing.
        if state.deleted && offset < self.size {
            return Readable::Never;
        }
        Readable::Now
    }

    /// Up to `length` bytes from `offset`, as a read of the file gives them: fewer where it ends.
    /// A read of what is not there yet is `gone` (the caller asks [`Self::readable`] first; the
    /// reads of a file that is going to be whole are parked until they can be given). A read that
    /// reaches the end deletes the file.
    pub(super) fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, FileError> {
        if offset > self.size {
            return Err(FileError::Range);
        }
        let wanted = length.min(self.size - offset);
        let file = {
            let state = lock(&self.state);
            if self.readable_in(&state, offset, length) != Readable::Now {
                return Err(FileError::Gone);
            }
            state.file.clone()
        };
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
        let ended = {
            let mut state = lock(&self.state);
            if from <= state.consumed {
                state.consumed = state.consumed.max(to.min(self.size));
            }
            state.consumed >= self.size && state.end == End::Whole
        };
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
            if state.end == End::Broken || (state.deleted && at < self.size) {
                return Some(Err(StageError::Gone));
            }
            if state.end == End::Whole && at >= self.size {
                return Some(Ok(0));
            }
            // The last byte waits for the file to be whole, as it does for a read.
            let limit = if state.end == End::Whole {
                self.size
            } else if state.written >= self.size {
                self.size.saturating_sub(1)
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
        {
            let mut state = lock(&self.state);
            state.deleted = true;
            state.file = None;
        }
        if let Some(dir) = &self.dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // What is left of a file nobody holds any more (the views that wrote and read it ended).
        if let Some(dir) = &self.dir {
            let _ = fs::remove_dir_all(dir);
        }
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
