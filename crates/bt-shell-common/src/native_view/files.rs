//! The files beside a native view's bundle, on the terminal's side (specification §8.8 to §8.10):
//! the handles the terminal made of the files the person gave the view and of the places the
//! person chose to save in, and the one thread that reads and writes them.
//!
//! The session rules and does no I/O (`bt-core` has none): it keeps the handles, counts, and asks
//! the terminal to read (`Action::ReadFile`) and write (`Action::WriteFile`, `Action::AbortWrite`)
//! and to be told what came of it. This is where that is done, in the pane's own words: a pane has
//! a [`ViewFiles`] while it shows a view, and drops it with the view. **The disk is never waited
//! for on a thread that draws or reads the program's output**: a job goes to the pane's worker
//! thread, which is started by the first one, and its result is told to the session from there
//! ([`Outcomes`]).
//!
//! **A file is read where the person left it and written where the person chose, and nowhere
//! else.** A handle names a row of the table; the table is filled by the pane, from what the
//! person did (the pane's drop, paste and panels), and never from what the program says. A read
//! finds the file as it was when it was given — its length and the time it changed — or says
//! `gone`. A save goes to a part beside its place, `.<name>.<handle>.pencere-part`, made new (a
//! part left by a process that was killed is replaced, and a link put there is not written
//! through), and is given the place's name when the last of it is in; a save that ends any other
//! way — the program gives it up, fails, ends, the view ends, the pane is closed — leaves no part
//! behind.
//!
//! The platform's own mark on a file saved (macOS' quarantine) is put by a hook the platform's
//! shell gives ([`Quarantine`]): this crate names no platform library.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::SystemTime;

use bt_core::Session;
use bt_core::pencere::{
    Entry, EntryError, FetchError, FileError, FileGrant, FolderPage, Left, ReadError, StageError,
    ViewId,
};
use pencere_sandbox::ImageLimits;
use pencere_view::{FileEntry, Saving};

use super::folders::{Folder, has_room};
use super::places::{Ending, Landing, Naming, Place, Settle};
use super::reading::GivenDir;
use super::relay::{Readable, Stream, Waker};
use super::transfers::{Ground, Transfers, Waits};
use super::tree::{Listing, Tree};
use crate::stage::Way;

/// The name a file the person gave has for the view that draws it: `file:` and its handle.
pub const FILE_SCHEME: &str = "file:";

/// The most bytes of a file a page draws as a picture: the most the images of a view hold for a
/// file ([`ImageLimits::file_bytes`]). A larger one is not read.
fn picture_limit() -> u64 {
    u64::try_from(ImageLimits::default().file_bytes).unwrap_or(u64::MAX)
}

/// The mark the platform puts on a file the program saved, once it has its place's name.
pub type Quarantine = Arc<dyn Fn(&Path) + Send + Sync>;

/// Where the worker tells what came of a job: the session, in the pane.
pub trait Outcomes: Send + Sync + 'static {
    /// What came of the read whose id this is.
    fn file_read(&self, read: u32, result: Result<Vec<u8>, FileError>);
    /// What came of the write whose id this is.
    fn file_written(&self, write: u32, result: Result<(), FileError>);
    /// What came of the entry of a folder whose `make` this is: where it landed if not under the
    /// name asked, or why not.
    fn entry_made(&self, make: u32, result: Result<Option<String>, EntryError>);
    /// What came of the giving of its name to the folder whose `finish` this is.
    fn folder_finished(&self, finish: u32, result: Result<(), FileError>);
    /// The pipe of the transfer whose id this is exists: the program may open it.
    fn pipe_ready(&self, transfer: u32);
    /// How the `stage` whose id this is ended: where in the file the end was, or why not.
    fn staged(&self, transfer: u32, result: Result<u64, StageError>);
    /// How the `fetch` whose id this is ended: how long the saved file is, or why not.
    fn fetched(&self, transfer: u32, result: Result<u64, FetchError>);
    /// What came of the `list` whose id this is: the next page of a folder the person gave.
    fn folder_listed(&self, list: u32, result: Result<FolderPage, ReadError>);
    /// What came of the `open` whose id this is: the file is open, with its length, or why not.
    fn folder_opened(&self, open: u32, result: Result<Option<u64>, ReadError>);
}

/// A session that is gone is told nothing: the view its files were for is gone with it.
impl Outcomes for Weak<Session> {
    fn file_read(&self, read: u32, result: Result<Vec<u8>, FileError>) {
        if let Some(session) = self.upgrade() {
            session.file_read(read, result);
        }
    }

    fn file_written(&self, write: u32, result: Result<(), FileError>) {
        if let Some(session) = self.upgrade() {
            session.file_written(write, result);
        }
    }

    fn entry_made(&self, make: u32, result: Result<Option<String>, EntryError>) {
        if let Some(session) = self.upgrade() {
            session.entry_made(make, result);
        }
    }

    fn folder_finished(&self, finish: u32, result: Result<(), FileError>) {
        if let Some(session) = self.upgrade() {
            session.folder_finished(finish, result);
        }
    }

    fn pipe_ready(&self, transfer: u32) {
        if let Some(session) = self.upgrade() {
            session.pipe_ready(transfer);
        }
    }

    fn staged(&self, transfer: u32, result: Result<u64, StageError>) {
        if let Some(session) = self.upgrade() {
            session.staged(transfer, result);
        }
    }

    fn fetched(&self, transfer: u32, result: Result<u64, FetchError>) {
        if let Some(session) = self.upgrade() {
            session.fetched(transfer, result);
        }
    }

    fn folder_listed(&self, list: u32, result: Result<FolderPage, ReadError>) {
        if let Some(session) = self.upgrade() {
            session.folder_listed(list, result);
        }
    }

    fn folder_opened(&self, open: u32, result: Result<Option<u64>, ReadError>) {
        if let Some(session) = self.upgrade() {
            session.folder_opened(open, result);
        }
    }
}

/// A file as it was when the person gave it. A read says `gone` when its length or the time it
/// changed is another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The device and the file number of the file as it was given: a read opens the path again, and
    /// what it opens is read only if it is that file (a link put in the place of a folder of the
    /// path since is another).
    pub identity: Option<(u64, u64)>,
}

impl GivenFile {
    /// The file at `path` as it is now: a regular file, which a link is followed to (the person
    /// gave what the link shows them).
    ///
    /// # Errors
    ///
    /// The file cannot be looked at, or is not a regular file.
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::from_meta(path, &fs::metadata(path)?)
    }

    /// The file at `path` as `meta` (what `fs::metadata` said of it) shows it.
    fn from_meta(path: &Path, meta: &fs::Metadata) -> io::Result<Self> {
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
        }
        Ok(Self {
            path: path.to_owned(),
            size: meta.len(),
            modified: meta.modified().ok(),
            identity: Some((meta.dev(), meta.ino())),
        })
    }

    /// Whether `meta`, of the file that was opened, is the file as it was given.
    pub(super) fn is_as_given(&self, meta: &fs::Metadata) -> bool {
        meta.is_file()
            && meta.len() == self.size
            && meta.modified().ok() == self.modified
            && self
                .identity
                .is_none_or(|identity| identity == (meta.dev(), meta.ino()))
    }
}

/// How the program is doing with a place an application waits on ([`ViewFiles::watch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    /// The place is over or named, or is none an application waits on: nothing to watch.
    Over,
    /// The program has sent something (the count of what it has begun): look again later.
    Moving(u64),
    /// The program has sent nothing since the last look.
    Stalled,
}

/// What a handle names.
#[derive(Clone)]
pub(super) enum Row {
    /// A file the person gave.
    Given(GivenFile),
    /// A place to save in: the person's choice in the Save panel, or the place an application
    /// asked for of a drag out of the view; or the place of a file of a folder.
    Save(Place),
    /// A folder an application asked for of a drag out of the view, which the program builds the
    /// tree of by the places it is given for the files of it.
    Folder(Arc<Folder>),
    /// A file another pane's program carries, which this view's program reads as it is written
    /// ([`Stream`]).
    Relayed(Arc<Stream>),
    /// A folder the person gave, which the program lists a page at a time and opens the files of
    /// (§8.14).
    Dir(Arc<GivenDir>),
    /// A folder another pane's program is building, which this view's program lists a page at a time
    /// and opens the files of as it is built (§8.14, [`Tree`]).
    RelayDir(Arc<Tree>),
}

enum Job {
    List {
        list: u32,
        handle: String,
        budget: usize,
    },
    OpenIn {
        open: u32,
        folder: String,
        parts: Vec<String>,
        file: String,
    },
    Read {
        read: u32,
        handle: String,
        offset: u64,
        length: u64,
    },
    Write {
        write: u32,
        handle: String,
        offset: u64,
        bytes: Vec<u8>,
        end: bool,
    },
    Abort {
        handle: String,
    },
    Make {
        make: u32,
        folder: String,
        parts: Vec<String>,
        entry: Entry,
    },
    Finish {
        finish: u32,
        folder: String,
        left: Vec<Left>,
    },
    AbortFolder {
        folder: String,
    },
    /// What a parked `list` or read waits on has changed: they are looked at again. The flag, where
    /// there is one, is the waker's: it is let down before they are looked at.
    Look(Option<Arc<AtomicBool>>),
    /// Bytes of the files of a folder were read: the `make`s that waited for them are looked at again.
    Release(Option<Arc<AtomicBool>>),
}

/// The files of the view a pane shows: its handles and the thread that reads and writes them.
pub struct ViewFiles {
    table: Arc<Mutex<HashMap<String, Row>>>,
    /// The worker's queue, made by the first job.
    jobs: Arc<Mutex<Option<Sender<Job>>>>,
    outcomes: Arc<dyn Outcomes>,
    quarantine: Quarantine,
    /// The folder of files the pane made itself, made by the first (see [`Self::scratch`]).
    scratch: Mutex<Option<PathBuf>>,
    /// How many files were made there, to give each a folder of its own.
    made: AtomicU64,
    /// The saves under way, by handle: the worker's writes and a transfer's are one table.
    parts: Arc<Mutex<HashMap<String, Part>>>,
    /// How much of the disk a drop leaves free at the least ([`FLOOR`]).
    floor: Arc<AtomicU64>,
    /// The way to the folder the program was offered, if it was offered one (see
    /// [`Self::with_way`]).
    way: Option<Way>,
    /// How long the transfers wait on a pipe.
    waits: Waits,
    /// The transfers under way: each is a thread of its own, out of the worker's queue.
    transfers: Transfers,
}

impl ViewFiles {
    /// Files with nothing given yet. `outcomes` is told what comes of the jobs and `quarantine`
    /// marks what is saved.
    #[must_use]
    pub fn new(outcomes: Arc<dyn Outcomes>, quarantine: Quarantine) -> Self {
        Self {
            table: Arc::default(),
            jobs: Arc::default(),
            outcomes,
            quarantine,
            scratch: Mutex::new(None),
            made: AtomicU64::new(0),
            parts: Arc::default(),
            floor: Arc::new(AtomicU64::new(FLOOR)),
            way: None,
            waits: Waits::default(),
            transfers: Transfers::default(),
        }
    }

    /// These files' program was offered the folder that `way` leads to (see [`crate::stage`]):
    /// its `stage` and `fetch` are carried out there. Without it they are answered `io`, the
    /// session having offered nothing to be asked for.
    #[must_use]
    pub fn with_way(mut self, way: Way) -> Self {
        self.way = Some(way);
        self
    }

    /// How much of the disk a drop leaves free at the least (a test's: the product's is [`FLOOR`]).
    #[cfg(test)]
    pub(super) fn set_floor(&self, bytes: u64) {
        self.floor.store(bytes, Ordering::Relaxed);
    }

    /// How long the transfers wait on a pipe (a test's, shorter than the product's).
    #[must_use]
    pub fn with_waits(mut self, waits: Waits) -> Self {
        self.waits = waits;
        self
    }

    /// A file of `name` made of `bytes` in a folder of the pane's own, for something the person
    /// gave that is no file (a picture pasted from the pasteboard): the program is given it as
    /// it is given any other, by a handle. The folder is the pane's alone (`0700`, under the
    /// temporary folder) and goes with these files, when the view's page is gone; every file is
    /// in a folder of its own, so that two of one name never replace each other.
    ///
    /// # Errors
    ///
    /// The folder or the file cannot be made, or `name` is more than a name.
    pub fn scratch(&self, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a name"));
        }
        let root = {
            let mut slot = lock(&self.scratch);
            if slot.is_none() {
                static FOLDERS: AtomicU64 = AtomicU64::new(0);
                let folder = std::env::temp_dir().join(format!(
                    "bateri-view-{}-{}",
                    std::process::id(),
                    FOLDERS.fetch_add(1, Ordering::Relaxed)
                ));
                fs::DirBuilder::new().mode(0o700).create(&folder)?;
                *slot = Some(folder);
            }
            slot.clone().ok_or_else(|| io::Error::other("no folder"))?
        };
        let folder = root.join(self.made.fetch_add(1, Ordering::Relaxed).to_string());
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let path = folder.join(name);
        fs::write(&path, bytes)?;
        Ok(path)
    }

    /// `handle` names a file the person gave, as it is (see [`GivenFile::of`]). To be called before
    /// the handle is told to the page.
    pub fn keep_given(&self, handle: &str, source: GivenFile) {
        lock(&self.table).insert(handle.to_owned(), Row::Given(source));
    }

    /// `handle` names a folder the person gave, which the program lists a page at a time and opens
    /// the files of (§8.14). To be called before the handle is told to the page.
    pub(super) fn keep_dir(&self, handle: &str, dir: GivenDir) {
        lock(&self.table).insert(handle.to_owned(), Row::Dir(Arc::new(dir)));
    }

    /// `handle` names a file another pane's program is writing, which this view's program reads as
    /// it is written (see [`Stream`]). To be called before the handle is told to the page.
    pub fn keep_relayed(&self, handle: &str, stream: Arc<Stream>) {
        lock(&self.table).insert(handle.to_owned(), Row::Relayed(stream));
    }

    /// `handle` names a folder another pane's program is building, which this view's program lists a
    /// page at a time and opens the files of as it is built (§8.14, [`Tree`]). To be called before
    /// the handle is told to the page.
    pub fn keep_relay_dir(&self, handle: &str, tree: Arc<Tree>) {
        tree.link()
            .on_reader(self.waker(|queued| Job::Look(Some(queued))));
        lock(&self.table).insert(handle.to_owned(), Row::RelayDir(tree));
    }

    /// What is told, on whichever thread, to have the worker look again at what it parked or held.
    /// The worker is started now, so that nobody who wakes it has to. Many wakes are one job.
    fn waker(&self, job: fn(Arc<AtomicBool>) -> Job) -> Waker {
        self.send(Job::Look(None));
        let queued = Arc::new(AtomicBool::new(false));
        let jobs = Arc::downgrade(&self.jobs);
        Box::new(move || {
            if queued.swap(true, Ordering::AcqRel) {
                return;
            }
            let sent = jobs.upgrade().is_some_and(|jobs| {
                lock(&jobs)
                    .as_ref()
                    .is_some_and(|sender| sender.send(job(Arc::clone(&queued))).is_ok())
            });
            if !sent {
                queued.store(false, Ordering::Release);
            }
        })
    }

    /// `handle` names the place `target` the person chose in the Save panel. To be called before
    /// the handle is told to the page.
    pub fn keep_save(&self, handle: &str, target: PathBuf) {
        lock(&self.table).insert(handle.to_owned(), Row::Save(Place::chosen(target)));
    }

    /// `handle` names the place `target` where an application the person let a drag out of the view
    /// go on asked for a file of `size` bytes, and `settle` is the promise that file keeps: the
    /// program writes to it as it writes to the place of the Save panel, but the file is named only
    /// if it is `size` long, only while the place is wanted and never over a file that is there.
    /// To be called before the handle is told to the page.
    pub fn keep_dropped(&self, handle: &str, target: PathBuf, size: u64, settle: Settle) {
        let place = Place::asked(target, Landing::new(size, settle));
        lock(&self.table).insert(handle.to_owned(), Row::Save(place));
    }

    /// `handle` names the folder an application the person let a drag out of the view go on asked
    /// for, to be built where `target` is, and `settle` is the promise it keeps when its tree has
    /// its name. Nothing is made on the disk yet. To be called before the handle is told to the page.
    pub fn keep_dropped_folder(&self, handle: &str, target: PathBuf, settle: Settle) {
        let folder = Folder::new(handle, target, settle);
        lock(&self.table).insert(handle.to_owned(), Row::Folder(folder));
    }

    /// `handle` names the folder the program of another pane is asked for, to be built as
    /// [`Self::keep_dropped_folder`]'s is, and read by the program of the pane that wants it as it is
    /// built, by `tree`: what the folder's files have written and the other has not read is what the
    /// next file waits on ([`WINDOW`](super::WINDOW)). `target` is only where its hidden folder is.
    pub fn keep_relayed_folder(
        &self,
        handle: &str,
        target: PathBuf,
        settle: Settle,
        tree: Arc<Tree>,
    ) {
        tree.link()
            .on_writer(self.waker(|queued| Job::Release(Some(queued))));
        let folder = Folder::relayed(handle, target, settle, tree);
        lock(&self.table).insert(handle.to_owned(), Row::Folder(folder));
    }

    /// The place of an application's promise `handle` names, if it names one: a file's or a
    /// folder's.
    fn landing(&self, handle: &str) -> Option<Arc<Landing>> {
        match lock(&self.table).get(handle)? {
            Row::Save(place) => place.landing.clone(),
            Row::Folder(folder) => Some(folder.landing()),
            Row::Given(_) | Row::Relayed(_) | Row::Dir(_) | Row::RelayDir(_) => None,
        }
    }

    /// The folder `handle` names, if it names one.
    fn folder(&self, handle: &str) -> Option<Arc<Folder>> {
        match lock(&self.table).get(handle)? {
            Row::Folder(folder) => Some(Arc::clone(folder)),
            _ => None,
        }
    }

    /// How many places the table holds (a test asks what is left of what a program was let make).
    #[cfg(test)]
    pub(super) fn rows(&self) -> usize {
        lock(&self.table).len()
    }

    /// The place `handle` names, an application's promise, is given up with `ending`, and what the
    /// program had sent for it is thrown away. `None` where `handle` names no such place or it is
    /// over already or its file has its name (the promise is kept: it cannot be given up); else
    /// the fetches that were under way for it, stopped, which the session is to be told ended
    /// ([`give_up_place`] does it, after it has said the place is given up).
    pub fn stop_place(&self, handle: &str, ending: Ending) -> Option<Vec<u32>> {
        let landing = self.landing(handle)?;
        if !landing.close(ending) {
            return None;
        }
        lock(&self.parts).remove(handle);
        // A folder that is given up is thrown away on the worker's thread, whether or not the
        // session says so too (a view that ended has no session to say it).
        if self.folder(handle).is_some() {
            self.send(Job::AbortFolder {
                folder: handle.to_owned(),
            });
        }
        Some(self.transfers.stop_handle(handle))
    }

    /// How the program is doing with the place `handle` names, which an application waits on: the
    /// terminal looks again every so often, with the count it was told last (`seen`, 0 at first).
    /// It has written something since, or a fetch is under way (a fetch is as patient as its own
    /// waits make it), or it has not.
    #[must_use]
    pub fn watch(&self, handle: &str, seen: u64) -> Watch {
        let Some(touches) = self.landing(handle).and_then(|landing| landing.touches()) else {
            return Watch::Over;
        };
        // A folder's program is patient as long as a fetch of any file of it is: they run under
        // the handles of the files and not the folder's.
        let fetching = self.transfers.fetching(handle)
            || self
                .folder(handle)
                .is_some_and(|folder| folder.fetching(&self.transfers));
        // A folder built for another pane has its next file wait for what that pane has not yet read:
        // the program is not silent then, as long as the pane that reads goes on reading. What the pane
        // reads counts as something the program did, so that a program that waits for a pane that
        // reads nothing is the silent one, and is given up.
        let touches = touches + self.folder(handle).map_or(0, |folder| folder.read());
        if touches != seen || fetching {
            Watch::Moving(touches)
        } else {
            Watch::Stalled
        }
    }

    /// Every place an application's promise is waiting on is given up (the view ended or the pane
    /// closes): the promises are cancelled and what was written for them is thrown away.
    pub fn end_places(&self) {
        let waiting: Vec<String> = lock(&self.table)
            .iter()
            .filter(|(_, row)| {
                matches!(row, Row::Save(place) if place.landing.is_some())
                    || matches!(row, Row::Folder(_))
            })
            .map(|(handle, _)| handle.clone())
            .collect();
        for handle in waiting {
            self.stop_place(&handle, Ending::Cancelled);
        }
        // The folders are thrown away here and not by the worker: the pane is going away, and
        // what the worker has not done by the time the process ends is left in the person's folder
        // (a folder whose place was given up before is thrown away again at no cost). Everything
        // the person gave up at their own pace is the worker's, which keeps this thread free.
        let folders: Vec<Arc<Folder>> = lock(&self.table)
            .values()
            .filter_map(|row| match row {
                Row::Folder(folder) => Some(Arc::clone(folder)),
                _ => None,
            })
            .collect();
        for folder in folders {
            folder.discard();
        }
    }

    /// The file `handle` names, if it names a file the person gave.
    #[must_use]
    pub fn given(&self, handle: &str) -> Option<GivenFile> {
        match lock(&self.table).get(handle)? {
            Row::Given(source) => Some(source.clone()),
            Row::Save(_) | Row::Folder(_) | Row::Relayed(_) | Row::Dir(_) | Row::RelayDir(_) => {
                None
            }
        }
    }

    /// The bytes of the file `handle` names, for a page to draw as a picture (the name
    /// `file:` and the handle, [`FILE_SCHEME`]); `None` for a handle that names no file, a file
    /// that is not what it was, or one too large to be a picture. Reads on the thread it is
    /// called on, which is the images' worker.
    #[must_use]
    pub fn picture(&self, handle: &str) -> Option<Arc<[u8]>> {
        let source = self.given(handle)?;
        if source.size > picture_limit() {
            return None;
        }
        read_range(&source, 0, source.size).ok().map(Arc::from)
    }

    /// Reads up to `length` bytes of the file `handle` names from `offset`; the result is told to
    /// the session ([`Outcomes::file_read`]).
    pub fn read(&self, read: u32, handle: &str, offset: u64, length: u64) {
        self.send(Job::Read {
            read,
            handle: handle.to_owned(),
            offset,
            length,
        });
    }

    /// Lists the next page of the folder `handle` names, at most `budget` bytes of what the session
    /// writes of it; the result is told to the session ([`Outcomes::folder_listed`]).
    pub fn list_folder(&self, list: u32, handle: &str, budget: usize) {
        self.send(Job::List {
            list,
            handle: handle.to_owned(),
            budget,
        });
    }

    /// Opens the file at `parts` of the folder `folder` names, and makes `file` the handle it is
    /// read by; the result is told to the session ([`Outcomes::folder_opened`]).
    pub fn open_in_folder(&self, open: u32, folder: &str, parts: Vec<String>, file: &str) {
        self.send(Job::OpenIn {
            open,
            folder: folder.to_owned(),
            parts,
            file: file.to_owned(),
        });
    }

    /// The program let go of these handles (or the view ended): the folders and files the person
    /// gave and the files opened in them are held no more. A read that is out for one is answered
    /// as of a file that is gone, and the session ignores the answer.
    pub fn let_go(&self, handles: &[String]) {
        let gone: Vec<Row> = {
            let mut table = lock(&self.table);
            let mut gone = Vec::new();
            for handle in handles {
                if matches!(
                    table.get(handle),
                    Some(Row::Given(_) | Row::Dir(_) | Row::Relayed(_) | Row::RelayDir(_))
                ) && let Some(row) = table.remove(handle)
                {
                    gone.push(row);
                }
            }
            gone
        };
        // What another pane's program wrote for a view that lets go of it is not kept.
        for row in gone {
            match row {
                Row::Relayed(stream) => stream.delete(),
                Row::RelayDir(tree) => tree.discard(),
                _ => {}
            }
        }
        // A read of what was let go of that is parked is answered as of a file that is gone.
        self.send(Job::Look(None));
    }

    /// Writes `bytes` at `offset` of the save `handle` names; with `end` they are the last, and
    /// the file is given its place's name. The result is told to the session
    /// ([`Outcomes::file_written`]).
    pub fn write(&self, write: u32, handle: &str, offset: u64, bytes: Vec<u8>, end: bool) {
        self.send(Job::Write {
            write,
            handle: handle.to_owned(),
            offset,
            bytes,
            end,
        });
    }

    /// The save `handle` names is given up: what was written for it is deleted.
    pub fn abort(&self, handle: &str) {
        self.send(Job::Abort {
            handle: handle.to_owned(),
        });
    }

    /// Makes the entry `entry` at `parts` of the folder `folder` names; what came of it is told to
    /// the session ([`Outcomes::entry_made`]).
    pub fn make_entry(&self, make: u32, folder: &str, parts: Vec<String>, entry: Entry) {
        self.send(Job::Make {
            make,
            folder: folder.to_owned(),
            parts,
            entry,
        });
    }

    /// Gives the folder `folder` names its name, after the writes before it; what came of it is told
    /// to the session ([`Outcomes::folder_finished`]). `left` is what the program could not send:
    /// told to the pane that reads a folder built for it, with the last page of its listing.
    pub fn finish_folder(&self, finish: u32, folder: &str, left: Vec<Left>) {
        self.send(Job::Finish {
            finish,
            folder: folder.to_owned(),
            left,
        });
    }

    /// The folder `folder` names is given up: what was built for it is thrown away, and the
    /// application that asked for it is told that it did not come.
    pub fn abort_folder(&self, folder: &str) {
        self.send(Job::AbortFolder {
            folder: folder.to_owned(),
        });
    }

    /// Pours the file `handle` names, from `offset`, into the pipe `pipe` of the folder, on a
    /// thread of its own. The session is told that the pipe is there
    /// ([`Outcomes::pipe_ready`]) and then how the transfer ended ([`Outcomes::staged`]).
    pub fn stage(&self, transfer: u32, handle: &str, offset: u64, pipe: &str) {
        match self.ground() {
            Some(ground) => {
                self.transfers
                    .stage(ground, transfer, handle.to_owned(), offset, pipe);
            }
            None => self.outcomes.staged(transfer, Err(StageError::Io)),
        }
    }

    /// Fills the part of the save `handle` names from the pipe `pipe` of the folder, from `offset`
    /// until the file is `size` long, on a thread of its own, and gives the part the place's name
    /// ([`Outcomes::pipe_ready`], then [`Outcomes::fetched`]).
    pub fn fetch(&self, transfer: u32, handle: &str, offset: u64, size: u64, pipe: &str) {
        match self.ground() {
            Some(ground) => {
                self.transfers
                    .fetch(ground, transfer, handle.to_owned(), offset, size, pipe);
            }
            None => self.outcomes.fetched(transfer, Err(FetchError::Io)),
        }
    }

    /// The transfer whose id this is is taken back: it stops, its pipe goes and so does what it had
    /// written of a part. The session is told nothing: it asked for this.
    pub fn unstage(&self, transfer: u32) {
        self.transfers.unstage(transfer);
    }

    /// Every transfer is taken back (the view ended, or the pane is closing). Does not wait for
    /// the threads: each notices at its next look at its pipe and goes.
    pub fn end_transfers(&self) {
        self.transfers.end_all();
    }

    /// How many transfers are under way.
    #[cfg(test)]
    pub(super) fn open_transfers(&self) -> usize {
        self.transfers.open()
    }

    /// What a transfer needs, when the program was offered a folder.
    fn ground(&self) -> Option<Ground> {
        Some(Ground {
            table: Arc::clone(&self.table),
            parts: Arc::clone(&self.parts),
            outcomes: Arc::clone(&self.outcomes),
            quarantine: Arc::clone(&self.quarantine),
            way: self.way.clone()?,
            waits: self.waits,
        })
    }

    fn send(&self, job: Job) {
        let mut jobs = lock(&self.jobs);
        if jobs.is_none() {
            let (sender, receiver) = mpsc::channel();
            let work = Worker {
                table: Arc::clone(&self.table),
                outcomes: Arc::clone(&self.outcomes),
                quarantine: Arc::clone(&self.quarantine),
                parts: Arc::clone(&self.parts),
                floor: Arc::clone(&self.floor),
                lists: Vec::new(),
                reads: Vec::new(),
                held: Vec::new(),
            };
            if std::thread::Builder::new()
                .name("view-files".into())
                .spawn(move || work.run(&receiver))
                .is_err()
            {
                // No thread to work on: the job is answered as a disk that failed would.
                drop(jobs);
                self.fail(job);
                return;
            }
            *jobs = Some(sender);
        }
        if let Some(Err(mpsc::SendError(job))) = jobs.as_ref().map(|sender| sender.send(job)) {
            drop(jobs);
            self.fail(job);
        }
    }

    fn fail(&self, job: Job) {
        match job {
            Job::Read { read, .. } => self.outcomes.file_read(read, Err(FileError::Io)),
            Job::Write { write, .. } => self.outcomes.file_written(write, Err(FileError::Io)),
            Job::Make { make, .. } => self.outcomes.entry_made(make, Err(EntryError::Io)),
            Job::Finish { finish, .. } => {
                self.outcomes.folder_finished(finish, Err(FileError::Io));
            }
            Job::List { list, .. } => self.outcomes.folder_listed(list, Err(ReadError::Io)),
            Job::OpenIn { open, .. } => self.outcomes.folder_opened(open, Err(ReadError::Io)),
            Job::Abort { .. } | Job::AbortFolder { .. } | Job::Look(_) | Job::Release(_) => {}
        }
    }
}

impl Drop for ViewFiles {
    fn drop(&mut self) {
        self.transfers.end_all();
        // The applications that were promised files hear that none are coming, now and not when
        // the last reference to the table goes.
        self.end_places();
        if let Some(folder) = lock(&self.scratch).take() {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

/// How the files a person lets go over a pane are taken, by what is up in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropWay {
    /// A page whose view has files (a `lua` view) is up: it is given them by handle,
    /// with the path of each where the program reads what the person does (a local pane).
    Handles,
    /// A page whose view has none is up: it is told the paths, as it was before files.
    Paths,
    /// No page is up, in a pane of a remote session: the files are uploaded.
    Upload,
    /// No page is up, in a local pane: the paths are written to the line, quoted.
    Paste,
}

/// The way a drop is taken. `page` is `None` where no page of a program's view is up, and
/// otherwise whether its view has files.
#[must_use]
pub fn drop_way(page: Option<bool>, remote: bool) -> DropWay {
    match (page, remote) {
        (Some(true), _) => DropWay::Handles,
        (Some(false), _) => DropWay::Paths,
        (None, true) => DropWay::Upload,
        (None, false) => DropWay::Paste,
    }
}

/// What a page is told of the files the person gave it: an entry for each of `paths` that is
/// a file or a folder, in their order. A file is made a handle of by the session (`None` from
/// it — the view has no files, or no room for another — leaves the file out), noted in `files`
/// before the page hears of it, and given the path it has when `local`: only when the program
/// reads the same files as the person, which it does not in a remote session. A folder is no
/// file to read: it is told with no handle (§8.9). What is neither, or cannot be looked at, is
/// left out. `media_type` is the terminal's guess at a file's type.
pub fn entries_given(
    session: &Session,
    files: &ViewFiles,
    paths: &[PathBuf],
    local: bool,
    media_type: &dyn Fn(&Path) -> String,
) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    for path in paths {
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        let shown = if local {
            path.to_str().map(str::to_owned)
        } else {
            None
        };
        if meta.is_dir() {
            // A folder is a handle too where the view's program reads folders (§8.14): it lists
            // it and opens its files, with no path, so that it works where the program does not
            // share the person's disk. Without, it is told with none.
            let handle = GivenDir::of(path)
                .ok()
                .and_then(|dir| session.grant_folder().map(|handle| (handle, dir)))
                .map(|(handle, dir)| {
                    files.keep_dir(&handle, dir);
                    handle
                });
            entries.push(FileEntry {
                handle,
                name,
                size: 0,
                media_type: "inode/directory".to_owned(),
                path: shown,
                folder: true,
                mark: None,
                token: None,
            });
            continue;
        }
        let Ok(given) = GivenFile::from_meta(path, &meta) else {
            continue;
        };
        let Some(handle) = session.grant_file(&FileGrant { size: given.size }) else {
            continue;
        };
        let size = given.size;
        files.keep_given(&handle, given);
        entries.push(FileEntry {
            handle: Some(handle),
            name,
            size,
            media_type: media_type(path),
            path: shown,
            folder: false,
            mark: None,
            token: None,
        });
    }
    entries
}

/// The place the person chose in the Save panel, as the page is told of it: the handle the
/// session made of it, noted in `files` before the page hears of it, with the name the person
/// gave the file. `None` when the view has no files (it ended while the panel was up).
pub fn place_saved(session: &Session, files: &ViewFiles, target: PathBuf) -> Option<Saving> {
    let name = target.file_name()?.to_string_lossy().into_owned();
    let handle = session.grant_save()?;
    files.keep_save(&handle, target);
    Some(Saving { handle, name })
}

/// The place an application asked for of a drag out of the view, as the page is told of it: the
/// handle the session made of the file called `name` that the view `view` (as the session said it
/// when the drag began) said the drag carried, noted in `files` before the page hears of it, with
/// the name the terminal gives the file. `target` is where the application asked for it to be
/// written, `size` the length the view said, and `settle` the promise the file keeps when it is
/// named.
///
/// `None` where there is no place: the view that carried the file is not the one that runs (a
/// place made for another view's drag would have the running view's program write the earlier one's
/// file), or nothing is left of the name. The promise is then ended: failed, in words the person
/// can read.
pub fn place_dropped(
    session: &Session,
    files: &ViewFiles,
    view: ViewId,
    name: &str,
    target: PathBuf,
    size: u64,
    settle: Settle,
) -> Option<Saving> {
    let Some(dropped) = session.grant_dropped(view, name) else {
        settle.end(Ending::Failed(
            "The view that carried the file has ended.".to_owned(),
        ));
        return None;
    };
    files.keep_dropped(&dropped.handle, target, size, settle);
    Some(Saving {
        handle: dropped.handle,
        name: dropped.name,
    })
}

/// The place an application asked for of a drag out of the view that is a **folder**, as the page is
/// told of it: the handle the session made of the folder called `name` that the view `view` said the
/// drag carried, noted in `files` before the page hears of it, with the name the terminal gives the
/// folder. `target` is where the application asked for it, and `settle` the promise the folder keeps
/// when its tree has its name. Nothing is made on the disk here, which is the main queue's: the
/// first thing the program asks for makes the hidden folder the tree is built in, on the worker.
///
/// `None` as for [`place_dropped`]: the promise is then ended, failed, in words the person can read.
pub fn place_dropped_folder(
    session: &Session,
    files: &ViewFiles,
    view: ViewId,
    name: &str,
    target: PathBuf,
    settle: Settle,
) -> Option<Saving> {
    let Some(dropped) = session.grant_dropped_folder(view, name) else {
        settle.end(Ending::Failed(
            "The view that carried the folder has ended.".to_owned(),
        ));
        return None;
    };
    files.keep_dropped_folder(&dropped.handle, target, settle);
    Some(Saving {
        handle: dropped.handle,
        name: dropped.name,
    })
}

/// The place the program of the pane that carries a **folder** is asked for the folder to be built in,
/// for the pane that reads it as it is built ([`Tree`]): as [`place_dropped_folder`] makes it, with the
/// tree told every entry and every file read by the other pane as it is written. `target` is only where the
/// hidden folder is made beside; `settle` is told how the folder ended.
pub fn place_relayed_folder(
    session: &Session,
    files: &ViewFiles,
    view: ViewId,
    name: &str,
    target: PathBuf,
    settle: Settle,
    tree: Arc<Tree>,
) -> Option<Saving> {
    let Some(dropped) = session.grant_dropped_folder(view, name) else {
        settle.end(Ending::Failed(
            "The view that carried the folder has ended.".to_owned(),
        ));
        return None;
    };
    files.keep_relayed_folder(&dropped.handle, target, settle, tree);
    Some(Saving {
        handle: dropped.handle,
        name: dropped.name,
    })
}

/// The terminal gives up the place `handle` names, which an application asked for (the promise ends
/// as `ending` says, with nothing written left): the session is told first, so that the program is
/// refused what it sends for it and told `cancelled` for a fetch that was under way, and then the
/// fetches that were under way are answered. `false` where the place is over already or its file
/// has its name: the promise is kept and the place is not given up.
pub fn give_up_place(session: &Session, files: &ViewFiles, handle: &str, ending: Ending) -> bool {
    let Some(fetches) = files.stop_place(handle, ending) else {
        return false;
    };
    session.abandon_save(handle);
    for fetch in fetches {
        session.fetched(fetch, Err(FetchError::Io));
    }
    true
}

/// The thread that does the jobs, in the order they came. It ends when the pane's files are
/// dropped, after the jobs that are in its queue, and deletes the parts that were not finished.
struct Worker {
    table: Arc<Mutex<HashMap<String, Row>>>,
    outcomes: Arc<dyn Outcomes>,
    quarantine: Quarantine,
    /// The saves under way, by handle.
    parts: Arc<Mutex<HashMap<String, Part>>>,
    /// How much of the disk a drop leaves free at the least.
    floor: Arc<AtomicU64>,
    /// The `list`s of folders another pane is building that have no entry to give yet.
    lists: Vec<Parked>,
    /// The reads of files another pane is writing that are of bytes not written yet.
    reads: Vec<Parked>,
    /// The `make`s of files of folders built for another pane that wait for its reads, in order.
    held: Vec<Held>,
}

/// A `list` or a read that waits for the other pane.
struct Parked {
    id: u32,
    handle: String,
    /// The budget of a `list`, the offset of a read.
    a: u64,
    /// The length of a read.
    b: u64,
}

/// A `make` of a file that waits.
struct Held {
    make: u32,
    folder: String,
    parts: Vec<String>,
    entry: Entry,
}

impl Worker {
    /// A page of the folder `handle` names, which waits where it is of a folder being built and has
    /// no entry to give.
    fn list(&mut self, list: u32, handle: &str, budget: usize) {
        let row = lock(&self.table).get(handle).cloned();
        let result = match row {
            Some(Row::Dir(dir)) => dir.list(budget),
            Some(Row::RelayDir(tree)) => match tree.list(budget) {
                Listing::Page(page) => Ok(page),
                Listing::Wait => {
                    self.lists.push(Parked {
                        id: list,
                        handle: handle.to_owned(),
                        a: budget as u64,
                        b: 0,
                    });
                    return;
                }
                Listing::Failed(error) => Err(error),
            },
            _ => Err(ReadError::Gone),
        };
        self.outcomes.folder_listed(list, result);
    }

    /// A read of the file `handle` names, which waits where it is of a file another pane is
    /// writing and the bytes are not there.
    fn read(&mut self, read: u32, handle: &str, offset: u64, length: u64) {
        let row = lock(&self.table).get(handle).cloned();
        let result = match row {
            Some(Row::Given(source)) => read_range(&source, offset, length),
            Some(Row::Relayed(stream)) => match stream.readable(offset, length) {
                Readable::Now => stream.read(offset, length),
                Readable::Later => {
                    self.reads.push(Parked {
                        id: read,
                        handle: handle.to_owned(),
                        a: offset,
                        b: length,
                    });
                    return;
                }
                Readable::Never => Err(FileError::Gone),
            },
            _ => Err(FileError::Gone),
        };
        self.outcomes.file_read(read, result);
    }

    /// What waited for another pane is looked at again.
    fn look_again(&mut self) {
        for parked in std::mem::take(&mut self.lists) {
            self.list(
                parked.id,
                &parked.handle,
                usize::try_from(parked.a).unwrap_or(0),
            );
        }
        for parked in std::mem::take(&mut self.reads) {
            self.read(parked.id, &parked.handle, parked.a, parked.b);
        }
    }

    /// The `make`s that waited for another pane's reads are done, in their order, as far as the
    /// reads have gone.
    fn release(&mut self) {
        let mut blocked: Vec<String> = Vec::new();
        for held in std::mem::take(&mut self.held) {
            let found = self.folder(&held.folder);
            let file = matches!(held.entry, Entry::File { .. });
            let stops =
                blocked.contains(&held.folder) || found.as_ref().is_some_and(|f| f.holds(file));
            if stops {
                blocked.push(held.folder.clone());
                self.held.push(held);
                continue;
            }
            if let Some(folder) = &found {
                folder.held().fetch_sub(1, Ordering::AcqRel);
            }
            let result = self.make(&held.folder, held.parts, held.entry);
            self.outcomes.entry_made(held.make, result);
        }
    }

    fn run(mut self, jobs: &Receiver<Job>) {
        for job in jobs {
            match job {
                Job::Read {
                    read,
                    handle,
                    offset,
                    length,
                } => {
                    self.read(read, &handle, offset, length);
                }
                Job::Write {
                    write,
                    handle,
                    offset,
                    bytes,
                    end,
                } => {
                    let result = self.write(&handle, offset, &bytes, end);
                    if let Err(error) = result {
                        lock(&self.parts).remove(&handle);
                        self.fail_place(&handle, error);
                    }
                    // A file of a folder that has its name, or has not got one, is held no more.
                    if end || result.is_err() {
                        forget_child(&self.table, &handle);
                    }
                    self.outcomes.file_written(write, result);
                }
                Job::List {
                    list,
                    handle,
                    budget,
                } => {
                    self.list(list, &handle, budget);
                }
                Job::OpenIn {
                    open,
                    folder,
                    parts,
                    file,
                } => {
                    let row = lock(&self.table).get(&folder).cloned();
                    let result = match row {
                        Some(Row::Dir(dir)) => dir.open(&parts).and_then(|given| {
                            let size = given.size;
                            let mut table = lock(&self.table);
                            // A folder let go of while the file was opened takes it with it.
                            if !matches!(table.get(&folder), Some(Row::Dir(_))) {
                                return Err(ReadError::Gone);
                            }
                            table.insert(file, Row::Given(given));
                            Ok(Some(size))
                        }),
                        // A file of a folder another pane is building is read as it is written; its
                        // length is said only when it is whole.
                        Some(Row::RelayDir(tree)) => {
                            tree.open(&parts).and_then(|(stream, size)| {
                                let mut table = lock(&self.table);
                                if !matches!(table.get(&folder), Some(Row::RelayDir(_))) {
                                    return Err(ReadError::Gone);
                                }
                                table.insert(file, Row::Relayed(stream));
                                Ok(size)
                            })
                        }
                        _ => Err(ReadError::Gone),
                    };
                    self.outcomes.folder_opened(open, result);
                }
                Job::Abort { handle } => {
                    lock(&self.parts).remove(&handle);
                    // Whoever asked for the file has no file coming.
                    if let Some(landing) = self.landing(&handle) {
                        landing.close(Ending::Cancelled);
                    }
                    // So has whoever reads a file of a folder built for another pane.
                    self.fail_stream(&handle);
                    forget_child(&self.table, &handle);
                }
                Job::Make {
                    make,
                    folder,
                    parts,
                    entry,
                } => {
                    // The next file of a folder built for another pane waits while what the files
                    // before it wrote has not been read: the program is not answered, and goes on
                    // when it is. The ones that wait are answered in the order they came.
                    let file = matches!(entry, Entry::File { .. });
                    let waits = self.held.iter().any(|held| held.folder == folder)
                        || self.folder(&folder).is_some_and(|found| found.holds(file));
                    if waits {
                        if let Some(found) = self.folder(&folder) {
                            found.held().fetch_add(1, Ordering::AcqRel);
                        }
                        self.held.push(Held {
                            make,
                            folder,
                            parts,
                            entry,
                        });
                    } else {
                        let result = self.make(&folder, parts, entry);
                        self.outcomes.entry_made(make, result);
                    }
                }
                Job::Finish {
                    finish,
                    folder,
                    left,
                } => {
                    let found = self.folder(&folder);
                    let result = match &found {
                        Some(folder) => folder.finish(left),
                        None => Err(FileError::Io),
                    };
                    if let Some(folder) = &found {
                        self.let_go_of_children(folder);
                    }
                    self.outcomes.folder_finished(finish, result);
                }
                Job::AbortFolder { folder } => {
                    if let Some(folder) = self.folder(&folder) {
                        folder.abort();
                        self.let_go_of_children(&folder);
                    }
                    // What waited to be made is answered as for a folder that is over.
                    self.release();
                }
                Job::Look(queued) => {
                    if let Some(queued) = queued {
                        queued.store(false, Ordering::Release);
                    }
                    self.look_again();
                }
                Job::Release(queued) => {
                    if let Some(queued) = queued {
                        queued.store(false, Ordering::Release);
                    }
                    self.release();
                }
            }
        }
    }

    /// The place of an application's promise `handle` names, if it names one.
    fn landing(&self, handle: &str) -> Option<Arc<Landing>> {
        match lock(&self.table).get(handle)? {
            Row::Save(place) => place.landing.clone(),
            Row::Folder(folder) => Some(folder.landing()),
            Row::Given(_) | Row::Relayed(_) | Row::Dir(_) | Row::RelayDir(_) => None,
        }
    }

    /// The folder `handle` names, if it names one.
    fn folder(&self, handle: &str) -> Option<Arc<Folder>> {
        match lock(&self.table).get(handle)? {
            Row::Folder(folder) => Some(Arc::clone(folder)),
            _ => None,
        }
    }

    /// The places of the files of a folder that is over are held no more: a file the program made
    /// and never wrote, or gave up without a word the terminal hears, would otherwise stay in the
    /// table for as long as the view does, and a program can make files as long as it likes.
    fn let_go_of_children(&self, folder: &Folder) {
        for handle in folder.take_children() {
            lock(&self.parts).remove(&handle);
            forget_child(&self.table, &handle);
        }
    }

    /// Makes the entry of the folder `folder` names. A file is made no part until its first
    /// bytes: its place is made here, and the session tells the program of it only once this says
    /// it is there.
    fn make(
        &self,
        folder: &str,
        parts: Vec<String>,
        entry: Entry,
    ) -> Result<Option<String>, EntryError> {
        let folder = self.folder(folder).ok_or(EntryError::Io)?;
        // Asking for a thing is something the program does for the folder, and not for one that
        // is over.
        if !folder.touch() {
            return Err(EntryError::Io);
        }
        match entry {
            Entry::Folder => folder.make_folder(&parts).map(|()| None),
            Entry::Link { target } => folder.make_link(&parts, &target),
            Entry::File { handle } => {
                let (parent, name, stream) = folder.make_file(&parts)?;
                folder.add_child(&handle);
                lock(&self.table).insert(
                    handle,
                    Row::Save(Place::of_folder(Arc::clone(&folder), parent, name, stream)),
                );
                Ok(None)
            }
            _ => Err(EntryError::Unsupported),
        }
    }

    /// The file `handle` names, a file of a folder another pane reads as it is built, will not be
    /// whole: what waits for it is told so.
    fn fail_stream(&self, handle: &str) {
        let stream = match lock(&self.table).get(handle) {
            Some(Row::Save(place)) => place.child.as_ref().and_then(|child| child.stream.clone()),
            _ => None,
        };
        if let Some(stream) = stream {
            stream.fail();
        }
    }

    /// A write that failed ends the promise of the application that asked for the file, if there
    /// is one: the program is told it failed and cannot send the file again.
    fn fail_place(&self, handle: &str, error: FileError) {
        // The pane that reads the file as it is written is told it will not come.
        self.fail_stream(handle);
        // A file of a folder that a disk with no room stopped says so for the folder, which the
        // session stops (`space`) and the application is told the disk is full of; the file alone
        // fails otherwise, and the folder goes on without it.
        if matches!(error, FileError::Space)
            && let Some(Row::Save(Place {
                child: Some(child), ..
            })) = lock(&self.table).get(handle)
        {
            child.folder.note_full();
        }
        if let Some(landing) = self.landing(handle) {
            landing.close(Ending::Failed(match error {
                FileError::Space => "The disk is full on this Mac.".to_owned(),
                _ => "The file could not be written.".to_owned(),
            }));
        }
    }

    fn write(
        &mut self,
        handle: &str,
        offset: u64,
        bytes: &[u8],
        end: bool,
    ) -> Result<(), FileError> {
        let place = match lock(&self.table).get(handle) {
            Some(Row::Save(place)) => place.clone(),
            _ => return Err(FileError::Io),
        };
        // The parts are locked before the place is asked, so that a place that is given up between the two
        // does not get a part made for it after its own was thrown away ([`ViewFiles::stop_place`] closes
        // the place first and then takes the part).
        let mut parts = lock(&self.parts);
        // What the program sends once the place is over is refused, and so is more than the file was said
        // to be: the part is in the person's folder, and a program must not fill the disk through it.
        // A file of a folder has no length to be said: what it writes is the folder's silence, and is
        // refused once the folder is over.
        if let Some(child) = &place.child
            && !child.folder.touch()
        {
            return Err(FileError::Io);
        }
        if let Some(landing) = &place.landing
            && (!landing.begin() || offset.saturating_add(bytes.len() as u64) > landing.size())
        {
            return Err(FileError::Io);
        }
        // A drop is not let take the disk below the floor of free room: a disk with no room left breaks everything else
        // that runs on it, and a program that is not the person's own can send as long as it likes. A file of a folder is
        // asked before each write; a file that was said to be `size` long, once, before its first (a place of the Save
        // panel is the person's own choice and has no size said).
        let floor = self.floor.load(Ordering::Relaxed);
        if let Some(child) = &place.child {
            if !child
                .folder
                .has_room(bytes.len() as u64, floor)
                .map_err(write_error)?
            {
                return Err(FileError::Space);
            }
        } else if offset == 0
            && let Some(landing) = &place.landing
        {
            let free = place.target.parent().and_then(crate::download::free_space);
            if !has_room(free, landing.size(), floor) {
                return Err(FileError::Space);
            }
        }
        // A file the pane that reads the folder does not want (it left it out) is not kept: what the program
        // sends of it is answered, and nothing is written.
        if place.stream().is_some_and(|stream| stream.is_forgone()) {
            parts.remove(handle);
            return Ok(());
        }
        if offset == 0 && !parts.contains_key(handle) {
            let part = match &place.child {
                Some(child) => child.folder.create_part(handle, child.stream.as_ref()),
                None => Part::create(&place.target, handle),
            };
            let part = part.map_err(write_error)?;
            // A file that is read as it is written is read by a descriptor of the part.
            if let Some(stream) = place.stream() {
                stream.begin(part.file.try_clone().map_err(write_error)?);
            }
            parts.insert(handle.to_owned(), part);
        }
        let part = parts.get_mut(handle).ok_or(FileError::Io)?;
        // The session writes in order and with no gap; a part that is not where the write is
        // would be a file the program did not write.
        if part.length != offset {
            return Err(FileError::Io);
        }
        part.file.write_all_at(bytes, offset).map_err(write_error)?;
        part.length = part.length.saturating_add(bytes.len() as u64);
        let written = part.length;
        let finished = if end { parts.remove(handle) } else { None };
        // The name is given with the parts unlocked: the file is made durable first, which a big file
        // takes a while to be, and the view that ends or the terminal that looks at the place
        // ([`ViewFiles::stop_place`], [`ViewFiles::watch`]) is not to wait for it.
        drop(parts);
        // What is written is read at once; the end waits for the place to be named.
        if let Some(stream) = place.stream() {
            stream.advance(written);
        }
        if let Some(part) = finished {
            place
                .keep(part, &self.quarantine)
                .map_err(|error| match error {
                    Naming::Io(error) => write_error(error),
                    Naming::Size | Naming::Over => FileError::Io,
                })?;
        }
        Ok(())
    }
}

/// How much of the disk a drop leaves free at the least, in bytes (1 GiB): what an application takes from a view, and what a
/// program sends for it, stops with `space` there, as it does at a full disk, and nothing is left.
pub(super) const FLOOR: u64 = 1 << 30;

/// The longest a file's name may be on the disks bateri runs on.
pub(super) const NAME_MAX: usize = 255;

/// What ends the name of a part.
const PART_SUFFIX: &str = ".pencere-part";

/// Where the part of a save goes: beside `target`, hidden, and named for the save as well as for
/// its place (the last of its handle), so that two saves to one place do not share a part, and
/// short enough to be a name wherever the place's own is.
fn part_path(target: &Path, handle: &str) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a place with no name"))?
        .to_string_lossy();
    let tag = &handle[handle.len().saturating_sub(8)..];
    let room = NAME_MAX - ".".len() - ".".len() - tag.len() - PART_SUFFIX.len();
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    Ok(target.with_file_name(format!(".{}.{tag}{PART_SUFFIX}", &name[..end])))
}

/// A save under way: the part, beside the place, which is deleted if it is dropped unkept.
pub(super) struct Part {
    path: PathBuf,
    pub(super) file: fs::File,
    pub(super) length: u64,
    /// The part has been given its place's name: there is nothing to delete.
    kept: bool,
}

impl Part {
    pub(super) fn create(target: &Path, handle: &str) -> io::Result<Self> {
        let path = part_path(target, handle)?;
        // A part a process that was killed left is ours to replace. What is there now is not
        // followed if it is a link, and one put there meanwhile fails the save rather than be
        // written through.
        let _ = fs::remove_file(&path);
        Self::create_at(path)
    }

    /// A part made new at `path`, which is a name nothing is at (`O_CREAT | O_EXCL`, which a link
    /// there fails, and `O_NOFOLLOW`): the file the bytes are written to by this descriptor and by
    /// no path again.
    pub(super) fn create_at(path: PathBuf) -> io::Result<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            length: 0,
            kept: false,
        })
    }

    /// Where the part is.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The part has been given a name by a rename of its own (by descriptor, in a folder): there
    /// is nothing to delete.
    pub(super) fn mark_kept(&mut self) {
        self.kept = true;
    }

    /// Gives the part the name of its place; what is there is replaced (the person chose the
    /// place and was asked about replacing).
    pub(super) fn keep(mut self, target: &Path) -> io::Result<()> {
        self.file.sync_all()?;
        fs::rename(&self.path, target)?;
        // The name is the place's now: the file closes with the part and nothing is deleted.
        self.kept = true;
        Ok(())
    }

    /// Makes what was written durable: a name is given to a part that has been through it
    /// (`Self::keep_new` does not do it, so that the one who names does so with no lock held).
    pub(super) fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    /// Gives the part the name `target` if nothing is at that name: a file that is there is never
    /// replaced (`AlreadyExists`), and the part is still the caller's, to give another name or to
    /// throw away.
    pub(super) fn keep_new(&mut self, target: &Path) -> io::Result<()> {
        rename_new(&self.path, target)?;
        self.kept = true;
        Ok(())
    }
}

/// One way of giving a file a name that is free: `Ok(true)` where it is done, `Ok(false)` where the file
/// system cannot do it that way (the next way is tried), the error where the name is taken or the
/// file could not be named.
type Step = fn(&Path, &Path) -> io::Result<bool>;

/// Renames `from` to `to` only if nothing is at `to`: a file that is there is never replaced, and
/// another process that puts one there meanwhile is not replaced either where the file system can
/// do it as one step. The ways are the rename that fails where the name is taken, a hard link
/// (which does too), and then the name reserved by a file of its own that the part is renamed over.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    rename_new_through(from, to, &[rename_excl, link_rename])
}

/// [`rename_new`] with the ways it may be given: the one that is not allowed by the file system
/// goes on to the next, and the last way is the reservation.
pub(super) fn rename_new_through(from: &Path, to: &Path, steps: &[Step]) -> io::Result<()> {
    for step in steps {
        if step(from, to)? {
            return Ok(());
        }
    }
    reserve_rename(from, to)
}

/// The rename that does not replace (`RENAME_EXCL`, one step in the file system).
#[cfg(target_vendor = "apple")]
fn rename_excl(from: &Path, to: &Path) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: two NUL-terminated paths that live through the call.
    let done = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) };
    if done == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    // Not every file system has the rename; the others have said what they think.
    if matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL)
    ) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Where there is no such rename the next way is tried.
#[cfg(not(target_vendor = "apple"))]
fn rename_excl(_from: &Path, _to: &Path) -> io::Result<bool> {
    Ok(false)
}

/// A hard link, which fails where the name is taken, and then the part's own name is let go (it is
/// the part's to remove again if that fails: the file has its name).
pub(super) fn link_rename(from: &Path, to: &Path) -> io::Result<bool> {
    match fs::hard_link(from, to) {
        Ok(()) => {
            let _ = fs::remove_file(from);
            Ok(true)
        }
        // A disk with no hard links (FAT, exFAT, some network shares) says so in one of these.
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOTSUP | libc::ENOSYS | libc::EPERM)
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// The name is reserved by a file of its own, created where nothing is (it fails where the name is
/// taken), and the part is renamed over it.
fn reserve_rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(to)?;
    fs::rename(from, to).inspect_err(|_| {
        let _ = fs::remove_file(to);
    })
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The place of a file of a folder is held no more: its file has its name, or will not have one.
pub(super) fn forget_child(table: &Mutex<HashMap<String, Row>>, handle: &str) {
    let gone = {
        let mut table = lock(table);
        match table.get(handle) {
            Some(Row::Save(place)) if place.child.is_some() => table.remove(handle),
            _ => None,
        }
    };
    if let Some(Row::Save(Place {
        child: Some(child), ..
    })) = gone
    {
        child.folder.forget_child(handle);
    }
}

/// What a failure of writing is told to the program as: a disk with no room, or any other.
pub(super) fn write_error(error: io::Error) -> FileError {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => FileError::Space,
        _ => FileError::Io,
    }
}

/// Up to `length` bytes of `source` from `offset` (fewer where the file ends), if the file is as
/// it was given.
fn read_range(source: &GivenFile, offset: u64, length: u64) -> Result<Vec<u8>, FileError> {
    let file = fs::File::open(&source.path).map_err(read_error)?;
    // The file that is open is the one looked at: what is checked is what is read.
    let meta = file.metadata().map_err(read_error)?;
    if !source.is_as_given(&meta) {
        return Err(FileError::Gone);
    }
    if offset > source.size {
        return Err(FileError::Range);
    }
    let wanted = length.min(source.size - offset);
    let mut bytes = vec![0; usize::try_from(wanted).map_err(|_| FileError::Range)?];
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read_at(&mut bytes[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(read_error(error)),
        }
    }
    // A file that ends sooner than it said has changed.
    if filled < bytes.len() {
        return Err(FileError::Gone);
    }
    Ok(bytes)
}

/// A file that is not there or may not be read is gone from the program's point of view.
pub(super) fn read_error(error: io::Error) -> FileError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => FileError::Gone,
        _ => FileError::Io,
    }
}

/// The lock, whether or not a thread that held it panicked: the tables are changed a row at a
/// time and never found half-changed.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    /// What the worker told, in order.
    #[derive(Debug, PartialEq)]
    enum Told {
        Read(u32, Result<Vec<u8>, FileError>),
        Written(u32, Result<(), FileError>),
        Listed(u32, Result<FolderPage, ReadError>),
        Opened(u32, Result<Option<u64>, ReadError>),
    }

    struct Tell(Mutex<Sender<Told>>);

    impl Outcomes for Tell {
        fn file_read(&self, read: u32, result: Result<Vec<u8>, FileError>) {
            let _ = lock(&self.0).send(Told::Read(read, result));
        }
        fn file_written(&self, write: u32, result: Result<(), FileError>) {
            let _ = lock(&self.0).send(Told::Written(write, result));
        }
        fn entry_made(&self, _: u32, _: Result<Option<String>, EntryError>) {}
        fn folder_finished(&self, _: u32, _: Result<(), FileError>) {}
        fn pipe_ready(&self, _: u32) {}
        fn staged(&self, _: u32, _: Result<u64, StageError>) {}
        fn fetched(&self, _: u32, _: Result<u64, FetchError>) {}
        fn folder_listed(&self, list: u32, result: Result<FolderPage, ReadError>) {
            let _ = lock(&self.0).send(Told::Listed(list, result));
        }
        fn folder_opened(&self, open: u32, result: Result<Option<u64>, ReadError>) {
            let _ = lock(&self.0).send(Told::Opened(open, result));
        }
    }

    /// Files whose outcomes come back on the receiver, and whose quarantine counts the paths it
    /// is asked to mark.
    fn files() -> (ViewFiles, Receiver<Told>, Arc<Mutex<Vec<PathBuf>>>) {
        let (sender, receiver) = mpsc::channel();
        let marked = Arc::new(Mutex::new(Vec::new()));
        let mark = Arc::clone(&marked);
        let files = ViewFiles::new(
            Arc::new(Tell(Mutex::new(sender))),
            Arc::new(move |path: &Path| lock(&mark).push(path.to_owned())),
        );
        (files, receiver, marked)
    }

    fn told(receiver: &Receiver<Told>) -> Told {
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the worker told what came of the job")
    }

    /// A directory of the test's own, deleted at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "bateri-view-files-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("a directory");
            Self(path)
        }
        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn given(files: &ViewFiles, dir: &Dir, name: &str, bytes: &[u8]) -> String {
        let path = dir.join(name);
        fs::write(&path, bytes).expect("a file");
        let handle = format!("{:032x}", name.len());
        files.keep_given(&handle, GivenFile::of(&path).expect("a source"));
        handle
    }

    /// A folder the person gave is listed and its files opened and read through the handles, and
    /// what the program lets go of is held no more: a read, a listing and an opening of it say
    /// `gone` after.
    #[test]
    fn a_folder_the_person_gave_is_listed_opened_read_and_let_go_of() {
        let (files, receiver, _) = files();
        let dir = Dir::new("given-folder");
        fs::create_dir_all(dir.join("sub")).expect("a folder");
        fs::write(dir.join("sub/a.txt"), b"hello folder").expect("a file");
        files.keep_dir("folder", GivenDir::of(&dir.0).expect("a folder"));
        assert_eq!(files.rows(), 1);

        files.list_folder(1, "folder", 1 << 19);
        let Told::Listed(1, Ok(page)) = told(&receiver) else {
            panic!("a page");
        };
        let listed: Vec<_> = page
            .entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.path.as_str()))
            .collect();
        assert_eq!(listed, [("folder", "sub"), ("file", "sub/a.txt")]);
        assert!(page.end);

        files.open_in_folder(
            2,
            "folder",
            vec!["sub".to_owned(), "a.txt".to_owned()],
            "file",
        );
        assert_eq!(told(&receiver), Told::Opened(2, Ok(Some(12))));
        files.read(3, "file", 6, 100);
        assert_eq!(told(&receiver), Told::Read(3, Ok(b"folder".to_vec())));

        // The program lets the file go, then the folder.
        files.let_go(&["file".to_owned()]);
        files.read(4, "file", 0, 1);
        assert_eq!(told(&receiver), Told::Read(4, Err(FileError::Gone)));
        files.let_go(&["folder".to_owned(), "nothing".to_owned()]);
        assert_eq!(files.rows(), 0);
        files.list_folder(5, "folder", 1 << 19);
        assert_eq!(told(&receiver), Told::Listed(5, Err(ReadError::Gone)));
        files.open_in_folder(6, "folder", vec!["sub".to_owned()], "again");
        assert_eq!(told(&receiver), Told::Opened(6, Err(ReadError::Gone)));
    }

    #[test]
    fn a_file_is_read_a_piece_at_a_time_and_the_end_is_a_short_piece() {
        let dir = Dir::new("pieces");
        let (files, receiver, _) = files();
        let handle = given(&files, &dir, "a.txt", b"0123456789");
        files.read(1, &handle, 0, 4);
        files.read(2, &handle, 4, 4);
        files.read(3, &handle, 8, 4);
        files.read(4, &handle, 10, 4);
        assert_eq!(told(&receiver), Told::Read(1, Ok(b"0123".to_vec())));
        assert_eq!(told(&receiver), Told::Read(2, Ok(b"4567".to_vec())));
        assert_eq!(told(&receiver), Told::Read(3, Ok(b"89".to_vec())));
        assert_eq!(told(&receiver), Told::Read(4, Ok(Vec::new())));
    }

    #[test]
    fn a_file_that_changed_or_went_since_it_was_given_is_gone() {
        let dir = Dir::new("gone");
        let (files, receiver, _) = files();
        let changed = given(&files, &dir, "changed.txt", b"abcdef");
        let moved = given(&files, &dir, "moved.txt!", b"abcdef");
        // Another length.
        fs::write(dir.join("changed.txt"), b"abcdefg").unwrap();
        // Gone altogether.
        fs::remove_file(dir.join("moved.txt!")).unwrap();
        files.read(1, &changed, 0, 4);
        files.read(2, &moved, 0, 4);
        // A handle the table does not have.
        files.read(3, &"0".repeat(32), 0, 4);
        assert_eq!(told(&receiver), Told::Read(1, Err(FileError::Gone)));
        assert_eq!(told(&receiver), Told::Read(2, Err(FileError::Gone)));
        assert_eq!(told(&receiver), Told::Read(3, Err(FileError::Gone)));
    }

    #[test]
    fn a_file_of_the_same_length_that_was_written_again_is_gone() {
        let dir = Dir::new("mtime");
        let (files, receiver, _) = files();
        let handle = given(&files, &dir, "same.txt", b"abcdef");
        let path = dir.join("same.txt");
        fs::write(&path, b"ABCDEF").unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        files.read(1, &handle, 0, 6);
        assert_eq!(told(&receiver), Told::Read(1, Err(FileError::Gone)));
    }

    #[test]
    fn a_picture_is_the_whole_file_if_it_is_as_it_was_given_and_nothing_if_it_is_not() {
        let dir = Dir::new("picture");
        let (files, _receiver, _) = files();
        let handle = given(&files, &dir, "p.png", b"not really a png");
        assert_eq!(
            files.picture(&handle).as_deref(),
            Some(&b"not really a png"[..])
        );
        assert_eq!(files.picture(&"1".repeat(32)), None);
        fs::write(dir.join("p.png"), b"changed").unwrap();
        assert_eq!(files.picture(&handle), None);
        // A place to save in is not a picture.
        files.keep_save(&"2".repeat(32), dir.join("out.txt"));
        assert_eq!(files.picture(&"2".repeat(32)), None);
    }

    fn save(files: &ViewFiles, dir: &Dir, name: &str) -> String {
        let handle = format!("{:032x}", 0x5a5a_0000 + name.len());
        files.keep_save(&handle, dir.join(name));
        handle
    }

    fn part_of(dir: &Dir, name: &str) -> PathBuf {
        part_path(
            &dir.join(name),
            &format!("{:032x}", 0x5a5a_0000 + name.len()),
        )
        .unwrap()
    }

    #[test]
    fn a_save_is_written_to_a_part_and_given_its_places_name_when_the_last_of_it_is_in() {
        let dir = Dir::new("save");
        let (files, receiver, marked) = files();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"hello, ".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(part_of(&dir, "out.txt")).unwrap(), b"hello, ");
        assert!(!dir.join("out.txt").exists(), "the place has no file yet");
        files.write(2, &handle, 7, b"world".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"hello, world");
        assert!(
            !part_of(&dir, "out.txt").exists(),
            "the part is the file now"
        );
        assert_eq!(*lock(&marked), vec![dir.join("out.txt")]);
    }

    #[test]
    fn a_save_replaces_the_file_at_its_place_only_when_it_is_finished() {
        let dir = Dir::new("replace");
        let (files, receiver, _) = files();
        fs::write(dir.join("out.txt"), b"the old one").unwrap();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"new".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"the old one");
        files.write(2, &handle, 3, Vec::new(), true);
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"new");
    }

    #[test]
    fn a_file_of_no_bytes_is_saved() {
        let dir = Dir::new("empty");
        let (files, receiver, _) = files();
        let handle = save(&files, &dir, "empty.txt");
        files.write(1, &handle, 0, Vec::new(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(dir.join("empty.txt")).unwrap(), b"");
    }

    #[test]
    fn a_save_that_is_given_up_leaves_no_part_and_no_file() {
        let dir = Dir::new("abort");
        let (files, receiver, _) = files();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"half".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert!(part_of(&dir, "out.txt").exists());
        files.abort(&handle);
        // The queue is in order: a job after the abort is done after it.
        files.read(2, &"0".repeat(32), 0, 1);
        assert_eq!(told(&receiver), Told::Read(2, Err(FileError::Gone)));
        assert!(!part_of(&dir, "out.txt").exists());
        assert!(!dir.join("out.txt").exists());
    }

    #[test]
    fn a_save_the_view_ends_in_the_middle_of_leaves_no_part() {
        let dir = Dir::new("ends");
        let (files, receiver, _) = files();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"half".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert!(part_of(&dir, "out.txt").exists());
        // The pane drops the files with the view; the worker finishes its queue and goes.
        drop(files);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while part_of(&dir, "out.txt").exists() {
            assert!(std::time::Instant::now() < deadline, "the part was left");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!dir.join("out.txt").exists());
        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn two_saves_to_one_place_keep_a_part_each() {
        let dir = Dir::new("twice");
        let (files, receiver, _) = files();
        let (first, second) = ("1".repeat(32), "2".repeat(32));
        files.keep_save(&first, dir.join("out.txt"));
        files.keep_save(&second, dir.join("out.txt"));
        files.write(1, &first, 0, b"first".to_vec(), false);
        files.write(2, &second, 0, b"second".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        let parts = |dir: &Dir| {
            fs::read_dir(&dir.0)
                .unwrap()
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .ends_with(PART_SUFFIX)
                })
                .count()
        };
        assert_eq!(parts(&dir), 2, "one part for each save");
        files.write(3, &first, 5, Vec::new(), true);
        assert_eq!(told(&receiver), Told::Written(3, Ok(())));
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"first");
        assert_eq!(parts(&dir), 1, "the other save still has its part");
        files.write(4, &second, 6, Vec::new(), true);
        assert_eq!(told(&receiver), Told::Written(4, Ok(())));
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"second");
        assert_eq!(parts(&dir), 0);
    }

    #[test]
    fn a_place_with_the_longest_name_is_saved_to() {
        let dir = Dir::new("long");
        let (files, receiver, _) = files();
        // The place's own name fits; the part's would not if it were the name and more.
        let name = format!("{}.txt", "a".repeat(NAME_MAX - 4));
        let handle = save(&files, &dir, &name);
        files.write(1, &handle, 0, b"long".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(dir.join(&name)).unwrap(), b"long");
        let part = part_path(&dir.join(&name), &handle).unwrap();
        assert!(part.file_name().unwrap().len() <= NAME_MAX);
        // Cut inside a character is cut before it.
        let wide = dir.join(&format!("{}.txt", "é".repeat(120)));
        assert!(
            part_path(&wide, &handle)
                .unwrap()
                .file_name()
                .unwrap()
                .len()
                <= NAME_MAX
        );
    }

    #[test]
    fn a_save_that_is_given_its_name_closes_its_file() {
        let dir = Dir::new("closes");
        let (files, receiver, _) = files();
        let open = || fs::read_dir("/dev/fd").unwrap().count();
        let before = open();
        for n in 0..150u32 {
            let handle = format!("{n:032x}");
            files.keep_save(&handle, dir.join(&format!("out-{n}.txt")));
            files.write(n, &handle, 0, b"x".to_vec(), true);
            assert_eq!(told(&receiver), Told::Written(n, Ok(())));
        }
        // Other tests open and close files beside this one; a file left open by each save would
        // be a hundred and fifty.
        assert!(
            open() < before + 75,
            "{before} open before, {} after",
            open()
        );
    }

    #[test]
    fn a_link_put_where_the_part_goes_is_not_written_through() {
        let dir = Dir::new("link");
        let (files, receiver, _) = files();
        let victim = dir.join("victim.txt");
        fs::write(&victim, b"mine").unwrap();
        let handle = save(&files, &dir, "out.txt");
        // A part a killed process left, as a link: replaced, not followed.
        std::os::unix::fs::symlink(&victim, part_of(&dir, "out.txt")).unwrap();
        files.write(1, &handle, 0, b"theirs".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(&victim).unwrap(), b"mine");
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"theirs");
    }

    #[test]
    fn a_place_whose_folder_is_gone_fails_the_save_and_leaves_nothing() {
        let dir = Dir::new("nofolder");
        let (files, receiver, _) = files();
        let handle = "7".repeat(32);
        files.keep_save(&handle, dir.join("missing").join("out.txt"));
        files.write(1, &handle, 0, b"x".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        // A write for a handle that names no place is a failure too.
        files.write(2, &"8".repeat(32), 0, b"x".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
    }

    #[test]
    fn a_write_that_is_not_where_the_file_ends_fails_the_save_and_deletes_the_part() {
        let dir = Dir::new("gap");
        let (files, receiver, _) = files();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"ab".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        files.write(2, &handle, 9, b"cd".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
        assert!(!part_of(&dir, "out.txt").exists());
        assert!(!dir.join("out.txt").exists());
    }

    #[test]
    fn a_save_over_a_folder_fails_and_leaves_no_part() {
        let dir = Dir::new("folder");
        let (files, receiver, _) = files();
        fs::create_dir(dir.join("out.txt")).unwrap();
        let handle = save(&files, &dir, "out.txt");
        files.write(1, &handle, 0, b"x".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        assert!(!part_of(&dir, "out.txt").exists());
    }

    #[test]
    fn what_the_pane_makes_a_file_of_is_in_a_folder_of_its_own_that_goes_with_the_files() {
        use std::os::unix::fs::PermissionsExt;
        let (files, _receiver, _) = files();
        let first = files.scratch("image.png", b"one").unwrap();
        let second = files.scratch("image.png", b"two").unwrap();
        assert_ne!(first, second, "two of one name do not replace each other");
        assert_eq!(fs::read(&first).unwrap(), b"one");
        assert_eq!(fs::read(&second).unwrap(), b"two");
        let root = first.parent().unwrap().parent().unwrap().to_owned();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A name is a name: nothing a path could be made of.
        for bad in ["", "..", "a/b", "/etc/passwd", "../x"] {
            assert!(files.scratch(bad, b"x").is_err(), "{bad:?}");
        }
        drop(files);
        assert!(!root.exists(), "the folder goes with the files");
    }

    #[test]
    fn a_drop_is_taken_by_the_page_that_is_up_and_by_the_pane_when_none_is() {
        assert_eq!(drop_way(Some(true), false), DropWay::Handles);
        assert_eq!(drop_way(Some(true), true), DropWay::Handles);
        assert_eq!(drop_way(Some(false), false), DropWay::Paths);
        assert_eq!(drop_way(Some(false), true), DropWay::Paths);
        assert_eq!(drop_way(None, true), DropWay::Upload);
        assert_eq!(drop_way(None, false), DropWay::Paste);
    }

    #[test]
    fn a_source_is_a_regular_file() {
        let dir = Dir::new("source");
        assert!(GivenFile::of(&dir.0).is_err(), "a folder is no file");
        assert!(GivenFile::of(&dir.join("nothing")).is_err());
        fs::write(dir.join("f"), b"abc").unwrap();
        let source = GivenFile::of(&dir.join("f")).unwrap();
        assert_eq!(source.size, 3);
    }

    // --- The place an application asked for of a drag out of a view ---------------------------

    /// How the promises ended, in order, on a channel.
    fn settle() -> (Settle, Receiver<Ending>) {
        let (sender, receiver) = mpsc::channel();
        let settle = Settle::new(move |ending| {
            let _ = sender.send(ending);
        });
        (settle, receiver)
    }

    fn ended(receiver: &Receiver<Ending>) -> Ending {
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the promise ended")
    }

    fn no_more(receiver: &Receiver<Ending>) {
        // Nothing more comes: not on a channel whose sender went with the promise, either.
        assert!(
            receiver.recv_timeout(Duration::from_millis(50)).is_err(),
            "a promise ends once"
        );
    }

    /// A place an application asked for, `size` bytes long, under `name`.
    fn dropped(files: &ViewFiles, dir: &Dir, name: &str, size: u64) -> (String, Receiver<Ending>) {
        // A handle of its own for each, whatever the names' lengths are.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let handle = format!(
            "{:032x}",
            0xd0d0_0000 + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let (settle, receiver) = settle();
        files.keep_dropped(&handle, dir.join(name), size, settle);
        (handle, receiver)
    }

    fn parts(dir: &Dir) -> usize {
        fs::read_dir(&dir.0)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(PART_SUFFIX)
            })
            .count()
    }

    /// A file that would take the disk below the floor of free room is not written: its first piece is refused as a
    /// full disk is, the application is told so, and no part is left.
    #[test]
    fn a_file_that_would_take_the_disk_below_the_floor_is_not_written() {
        let dir = Dir::new("floor");
        let (files, receiver, _) = files();
        files.set_floor(u64::MAX / 2);
        let (handle, ending) = dropped(&files, &dir, "big.bin", 12);
        files.write(1, &handle, 0, b"hello".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Space)));
        assert_eq!(parts(&dir), 0, "no part is made");
        assert_eq!(
            ended(&ending),
            Ending::Failed("The disk is full on this Mac.".to_owned())
        );
        // Room enough where the floor is what a disk has: the same file is written.
        files.set_floor(0);
        let (handle, ending) = dropped(&files, &dir, "small.bin", 3);
        files.write(2, &handle, 0, b"abc".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        assert_eq!(ended(&ending), Ending::Done);
    }

    #[test]
    fn a_place_an_application_asked_for_is_named_once_and_the_promise_is_kept_then() {
        let dir = Dir::new("dropped");
        let (files, receiver, marked) = files();
        let (handle, ending) = dropped(&files, &dir, "report.pdf", 12);
        files.write(1, &handle, 0, b"hello, ".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert!(
            !dir.join("report.pdf").exists() && parts(&dir) == 1,
            "a part, until the last is in"
        );
        no_more(&ending);
        files.write(2, &handle, 7, b"world".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        assert_eq!(fs::read(dir.join("report.pdf")).unwrap(), b"hello, world");
        assert_eq!(parts(&dir), 0);
        assert_eq!(ended(&ending), Ending::Done);
        assert_eq!(*lock(&marked), vec![dir.join("report.pdf")]);
        // It is named and kept: it cannot be given up now, and nothing ends it twice.
        assert_eq!(files.stop_place(&handle, Ending::Cancelled), None);
        assert_eq!(files.watch(&handle, 0), Watch::Over);
        drop(files);
        no_more(&ending);
    }

    /// A file that is where the place is stays what it was; the file the program sends is given the
    /// next free name, and the program and the application are told it is there.
    #[test]
    fn a_file_that_is_where_the_place_is_is_never_replaced_and_the_new_one_takes_the_next_name() {
        let dir = Dir::new("exists");
        let (files, receiver, marked) = files();
        fs::write(dir.join("report.pdf"), b"the one the person had").unwrap();
        let (handle, ending) = dropped(&files, &dir, "report.pdf", 3);
        files.write(1, &handle, 0, b"new".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(
            fs::read(dir.join("report.pdf")).unwrap(),
            b"the one the person had"
        );
        assert_eq!(fs::read(dir.join("report 2.pdf")).unwrap(), b"new");
        assert_eq!(parts(&dir), 0, "no part is left");
        assert_eq!(ended(&ending), Ending::Done);
        assert_eq!(
            *lock(&marked),
            vec![dir.join("report 2.pdf")],
            "the file of ours is marked, not the one that was there"
        );
        // The place is named: what the program sends after is refused, not written.
        files.write(2, &handle, 0, b"again".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
        assert_eq!(parts(&dir), 0);
        assert!(!dir.join("report 3.pdf").exists());
        // The next one that is dropped there takes the next name after that.
        let (handle, ending) = dropped(&files, &dir, "report.pdf", 4);
        files.write(3, &handle, 0, b"newe".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(3, Ok(())));
        assert_eq!(fs::read(dir.join("report 3.pdf")).unwrap(), b"newe");
        assert_eq!(ended(&ending), Ending::Done);
        // A place the person chose in the Save panel is replaced, as the person was asked.
        let chosen = save(&files, &dir, "chosen.txt");
        fs::write(dir.join("chosen.txt"), b"old").unwrap();
        files.write(4, &chosen, 0, b"new".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(4, Ok(())));
        assert_eq!(fs::read(dir.join("chosen.txt")).unwrap(), b"new");
    }

    /// A name that is taken and cannot be numbered (it is the longest a name may be) is the one
    /// failure of naming after the last byte: the program is told, the promise fails, no part is left
    /// and what is there stays.
    #[test]
    fn a_taken_name_that_cannot_be_numbered_fails_the_promise_and_tells_the_program() {
        let dir = Dir::new("unnumbered");
        let (files, receiver, marked) = files();
        let name = format!("{}.txt", "a".repeat(251));
        assert!(name.len() <= NAME_MAX);
        fs::write(dir.join(&name), b"theirs").unwrap();
        let (handle, ending) = dropped(&files, &dir, &name, 3);
        files.write(1, &handle, 0, b"new".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        assert!(matches!(ended(&ending), Ending::Failed(_)));
        assert_eq!(fs::read(dir.join(&name)).unwrap(), b"theirs");
        assert_eq!(parts(&dir), 0);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        assert!(lock(&marked).is_empty());
    }

    #[test]
    fn a_file_that_is_not_as_long_as_the_view_said_is_not_named() {
        let dir = Dir::new("size");
        let (files, receiver, _) = files();
        let (short, short_ending) = dropped(&files, &dir, "short.bin", 10);
        files.write(1, &short, 0, b"12345".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        assert!(!dir.join("short.bin").exists());
        assert!(matches!(ended(&short_ending), Ending::Failed(_)));
        let (long, long_ending) = dropped(&files, &dir, "long.bin", 2);
        files.write(2, &long, 0, b"12345".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
        assert!(!dir.join("long.bin").exists());
        assert!(matches!(ended(&long_ending), Ending::Failed(_)));
        assert_eq!(parts(&dir), 0);
    }

    #[test]
    fn a_program_that_sends_more_than_the_file_was_said_to_be_is_refused_at_once() {
        let dir = Dir::new("more");
        let (files, receiver, _) = files();
        let (handle, ending) = dropped(&files, &dir, "big.bin", 2);
        // Not the last write: the disk is not filled while the program goes on.
        files.write(1, &handle, 0, b"12345".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        assert!(matches!(ended(&ending), Ending::Failed(_)));
        assert_eq!(parts(&dir), 0, "no part holds what was too much");
    }

    /// A place that is given up while a write for it waits for the parts is not given a part when the
    /// write has its turn: the part would be nobody's, in the person's folder, until the view ended.
    #[test]
    fn a_write_that_waits_while_its_place_is_given_up_makes_no_part() {
        let dir = Dir::new("waits");
        let (files, receiver, _) = files();
        let (handle, ending) = dropped(&files, &dir, "late.bin", 4);
        let held = lock(&files.parts);
        files.write(1, &handle, 0, b"ha".to_vec(), false);
        std::thread::sleep(Duration::from_millis(200));
        files
            .landing(&handle)
            .expect("a place")
            .close(Ending::Cancelled);
        drop(held);
        assert_eq!(told(&receiver), Told::Written(1, Err(FileError::Io)));
        assert_eq!(ended(&ending), Ending::Cancelled);
        assert_eq!(parts(&dir), 0);
    }

    #[test]
    fn a_place_given_up_before_it_is_named_is_never_named_and_leaves_no_part() {
        let dir = Dir::new("given-up");
        let (files, receiver, marked) = files();
        let (handle, ending) = dropped(&files, &dir, "a.txt", 4);
        files.write(1, &handle, 0, b"ha".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(parts(&dir), 1);
        assert_eq!(
            files.stop_place(&handle, Ending::Cancelled),
            Some(Vec::new()),
            "no fetch was under way"
        );
        assert_eq!(parts(&dir), 0, "what was written is thrown away at once");
        assert_eq!(ended(&ending), Ending::Cancelled);
        // The last of it comes late: the place is not named, whatever the bytes.
        files.write(2, &handle, 2, b"lf".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
        assert!(!dir.join("a.txt").exists());
        assert_eq!(parts(&dir), 0);
        assert!(lock(&marked).is_empty());
        // And it is given up once.
        assert_eq!(files.stop_place(&handle, Ending::Cancelled), None);
        no_more(&ending);
    }

    /// The time a program is given is for a program that sends nothing: one that goes on sending
    /// is not cut off by it, and a place that is over is not watched.
    #[test]
    fn a_place_the_program_sends_nothing_for_is_the_only_one_that_stalls() {
        let dir = Dir::new("idle");
        let (files, receiver, _) = files();
        let (handle, ending) = dropped(&files, &dir, "slow.txt", 6);
        assert_eq!(files.watch(&handle, 0), Watch::Stalled, "nothing was sent");
        files.write(1, &handle, 0, b"ab".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(files.watch(&handle, 0), Watch::Moving(1));
        assert_eq!(files.watch(&handle, 1), Watch::Stalled, "nothing since");
        files.write(2, &handle, 2, b"cd".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(2, Ok(())));
        assert_eq!(files.watch(&handle, 1), Watch::Moving(2));
        // The terminal gives a stalled place up: the promise fails, the part goes.
        let failed = Ending::Failed("stalled".to_owned());
        assert_eq!(files.stop_place(&handle, failed.clone()), Some(Vec::new()));
        assert_eq!(ended(&ending), failed);
        assert_eq!(parts(&dir), 0);
        assert_eq!(files.watch(&handle, 2), Watch::Over);
        // A handle that names no place of an application's is none to watch or give up.
        let chosen = save(&files, &dir, "chosen.txt");
        assert_eq!(files.stop_place(&chosen, Ending::Cancelled), None);
        assert_eq!(files.watch(&chosen, 0), Watch::Over);
        assert_eq!(files.stop_place(&"9".repeat(32), Ending::Cancelled), None);
    }

    #[test]
    fn the_promises_that_wait_are_cancelled_when_the_view_ends_or_the_files_are_let_go() {
        let dir = Dir::new("cancelled");
        let (files, receiver, _) = files();
        let (first, first_ending) = dropped(&files, &dir, "first.txt", 4);
        let (_second, second_ending) = dropped(&files, &dir, "second.txt!", 4);
        files.write(1, &first, 0, b"ab".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        files.end_places();
        assert_eq!(ended(&first_ending), Ending::Cancelled);
        assert_eq!(ended(&second_ending), Ending::Cancelled);
        assert_eq!(parts(&dir), 0);
        // The files let go of with a place waiting: the promise is cancelled, not left hanging.
        let (_third, third_ending) = dropped(&files, &dir, "third.txt!!", 4);
        drop(files);
        assert_eq!(ended(&third_ending), Ending::Cancelled);
        no_more(&third_ending);
    }

    #[test]
    fn a_session_that_aborts_the_write_of_a_place_ends_its_promise() {
        let dir = Dir::new("aborted");
        let (files, receiver, _) = files();
        let (handle, ending) = dropped(&files, &dir, "a.txt", 4);
        files.write(1, &handle, 0, b"ab".to_vec(), false);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        files.abort(&handle);
        assert_eq!(ended(&ending), Ending::Cancelled);
        assert_eq!(parts(&dir), 0);
    }

    #[test]
    fn a_promise_never_said_is_cancelled_when_it_is_dropped_and_said_once_when_it_is_said() {
        let (promise, ending) = settle();
        drop(promise);
        assert_eq!(ended(&ending), Ending::Cancelled);
        no_more(&ending);
        let (promise, ending) = settle();
        promise.end(Ending::Failed("no room".to_owned()));
        assert_eq!(ended(&ending), Ending::Failed("no room".to_owned()));
        no_more(&ending);
    }

    /// A file of no bytes is a file (an empty note, a lock file a browser lists): its place is named
    /// at the program's last write, which carries no bytes.
    #[test]
    fn a_file_of_no_bytes_is_written_and_named_like_any_other() {
        let dir = Dir::new("empty");
        let (files, receiver, marked) = files();
        let (handle, ending) = dropped(&files, &dir, "empty.txt", 0);
        files.write(1, &handle, 0, Vec::new(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(dir.join("empty.txt")).unwrap(), b"");
        assert_eq!(ended(&ending), Ending::Done);
        assert_eq!(*lock(&marked), vec![dir.join("empty.txt")]);
        assert_eq!(parts(&dir), 0);
        // And one that is said to have no bytes is not named by a write that has some.
        let (handle, ending) = dropped(&files, &dir, "not-empty.txt", 0);
        files.write(2, &handle, 0, b"x".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(2, Err(FileError::Io)));
        assert!(!dir.join("not-empty.txt").exists());
        assert!(matches!(ended(&ending), Ending::Failed(_)));
    }

    #[test]
    fn a_place_with_the_longest_name_an_application_asked_for_is_written_to() {
        let dir = Dir::new("dropped-long");
        let (files, receiver, _) = files();
        let name = format!("{}.txt", "é".repeat(125));
        assert!(name.len() <= NAME_MAX);
        let (handle, ending) = dropped(&files, &dir, &name, 4);
        files.write(1, &handle, 0, b"long".to_vec(), true);
        assert_eq!(told(&receiver), Told::Written(1, Ok(())));
        assert_eq!(fs::read(dir.join(&name)).unwrap(), b"long");
        assert_eq!(ended(&ending), Ending::Done);
        let part = part_path(&dir.join(&name), &handle).unwrap();
        assert!(part.file_name().unwrap().len() <= NAME_MAX);
        // The handle is in the part's name: two places under one name do not share a part.
        let other = "f".repeat(32);
        assert_ne!(part, part_path(&dir.join(&name), &other).unwrap());
    }

    // --- A file read by another pane's program as it is written -------------------------------

    use super::super::relay::{Readable, Stream, WINDOW};

    /// A file of `size` bytes that is written by `writer` into `dir/relay/name` and read through
    /// `reader`'s row for it: the two legs of a file that crosses from one pane to another.
    struct Crossing {
        writer: ViewFiles,
        written: Receiver<Told>,
        reader: ViewFiles,
        read: Receiver<Told>,
        stream: Arc<Stream>,
        handle: String,
        relay: PathBuf,
        ending: Receiver<Ending>,
        _dir: Dir,
    }

    fn crossing(name: &str, size: u64) -> Crossing {
        let dir = Dir::new(name);
        let relay = dir.join("relay");
        fs::create_dir_all(&relay).unwrap();
        let (writer, written, _) = files();
        let (reader, read, _) = files();
        let stream = Stream::new(size, Some(relay.clone()), || {});
        let (sender, ending) = mpsc::channel();
        let settle = Settle::streamed(Arc::clone(&stream), move |ending| {
            let _ = sender.send(ending);
        });
        let handle = "c0c0".repeat(8);
        writer.keep_dropped(&handle, relay.join("big.bin"), size, settle);
        reader.keep_relayed(&handle, Arc::clone(&stream));
        Crossing {
            writer,
            written,
            reader,
            read,
            stream,
            handle,
            relay,
            ending,
            _dir: dir,
        }
    }

    const PIECE_LEN: usize = 1024 * 1024;

    fn piece(n: usize) -> Vec<u8> {
        (0..PIECE_LEN).map(|i| ((i + n * 7) % 251) as u8).collect()
    }

    /// A file larger than the window crosses with the two legs overlapping: the reader has the
    /// first of it while the writer has not sent the last, what is kept is what was not read, and the
    /// file is deleted once it was read to its end.
    #[test]
    fn a_file_larger_than_the_window_is_read_while_it_is_written() {
        let pieces = usize::try_from(WINDOW).unwrap() / PIECE_LEN + 2;
        let size = (pieces * PIECE_LEN) as u64;
        assert!(size > WINDOW, "the file is larger than the window");
        let cross = crossing("relay-overlap", size);
        // The writer has sent three pieces and is not done.
        for n in 0..3 {
            cross.writer.write(
                n as u32,
                &cross.handle,
                (n * PIECE_LEN) as u64,
                piece(n),
                false,
            );
            assert_eq!(told(&cross.written), Told::Written(n as u32, Ok(())));
        }
        assert!(!cross.stream.is_whole(), "the writer is not done");
        assert_eq!(cross.stream.unread(), 3 * PIECE_LEN as u64);
        // The reader has the first two while the writer has the rest to send.
        cross.reader.read(1, &cross.handle, 0, PIECE_LEN as u64);
        assert_eq!(told(&cross.read), Told::Read(1, Ok(piece(0))));
        cross
            .reader
            .read(2, &cross.handle, PIECE_LEN as u64, PIECE_LEN as u64);
        assert_eq!(told(&cross.read), Told::Read(2, Ok(piece(1))));
        assert!(!cross.stream.is_whole(), "read while it is being written");
        assert_eq!(
            cross.stream.unread(),
            PIECE_LEN as u64,
            "what is kept is what was not read"
        );
        // What is not there yet is not given, and is not answered either.
        assert_eq!(
            cross
                .stream
                .readable(3 * PIECE_LEN as u64, PIECE_LEN as u64),
            Readable::Later
        );
        // The writer goes on; the last piece is the end of the file.
        for n in 3..pieces {
            cross.writer.write(
                n as u32,
                &cross.handle,
                (n * PIECE_LEN) as u64,
                piece(n),
                n == pieces - 1,
            );
            assert_eq!(told(&cross.written), Told::Written(n as u32, Ok(())));
        }
        assert_eq!(ended(&cross.ending), Ending::Done);
        assert!(cross.stream.is_whole());
        // The rest is read, in the pieces the program asks for: the file is deleted with the last.
        for n in 2..pieces {
            let ask = 100 + n as u32;
            cross
                .reader
                .read(ask, &cross.handle, (n * PIECE_LEN) as u64, PIECE_LEN as u64);
            assert_eq!(told(&cross.read), Told::Read(ask, Ok(piece(n))));
        }
        assert!(
            !cross.relay.exists(),
            "read to its end, it is no longer kept"
        );
        // The end of a file that was read is still its end, and nothing before it is there.
        cross.reader.read(200, &cross.handle, size, 4096);
        assert_eq!(told(&cross.read), Told::Read(200, Ok(Vec::new())));
        cross.reader.read(201, &cross.handle, 0, 4096);
        assert_eq!(told(&cross.read), Told::Read(201, Err(FileError::Gone)));
    }

    /// A file is deleted when it has been read from one end to the other, not when its last byte is
    /// asked for: a program that reads the end of a file first still reads the rest.
    #[test]
    fn a_file_whose_end_was_read_first_is_kept_until_it_is_read_in_order() {
        let cross = crossing("relay-tail-first", 3 * PIECE_LEN as u64);
        for n in 0..3 {
            let last = n == 2;
            cross.writer.write(
                n as u32,
                &cross.handle,
                (n * PIECE_LEN) as u64,
                piece(n),
                last,
            );
            assert_eq!(told(&cross.written), Told::Written(n as u32, Ok(())));
        }
        assert_eq!(ended(&cross.ending), Ending::Done);
        cross
            .reader
            .read(1, &cross.handle, 2 * PIECE_LEN as u64, PIECE_LEN as u64);
        assert_eq!(told(&cross.read), Told::Read(1, Ok(piece(2))));
        assert!(cross.relay.exists(), "the end is not the file");
        for n in 0..2 {
            cross.reader.read(
                10 + n as u32,
                &cross.handle,
                (n * PIECE_LEN) as u64,
                PIECE_LEN as u64,
            );
            assert_eq!(told(&cross.read), Told::Read(10 + n as u32, Ok(piece(n))));
        }
        // Read from its start to its end, in order: nothing is asked for again.
        cross
            .reader
            .read(20, &cross.handle, 2 * PIECE_LEN as u64, PIECE_LEN as u64);
        assert_eq!(told(&cross.read), Told::Read(20, Ok(piece(2))));
        assert!(!cross.relay.exists());
    }

    /// A file's last byte, and the end of it, are told only once the file is whole: a program is not
    /// told a file has ended that the place then refuses.
    #[test]
    fn the_end_of_a_file_waits_for_it_to_be_whole() {
        let cross = crossing("relay-end", 2 * PIECE_LEN as u64);
        // Every byte is written; the place is not named yet (the last write has not said `end`).
        cross.writer.write(1, &cross.handle, 0, piece(0), false);
        cross
            .writer
            .write(2, &cross.handle, PIECE_LEN as u64, piece(1), false);
        assert_eq!(told(&cross.written), Told::Written(1, Ok(())));
        assert_eq!(told(&cross.written), Told::Written(2, Ok(())));
        let size = cross.stream.size();
        assert_eq!(
            cross.stream.readable(0, PIECE_LEN as u64),
            Readable::Now,
            "what is before the last piece"
        );
        assert_eq!(
            cross.stream.readable(PIECE_LEN as u64, PIECE_LEN as u64),
            Readable::Later,
            "the last piece waits"
        );
        assert_eq!(cross.stream.readable(size, 1), Readable::Later);
        // Named now: the whole of it is there.
        cross.writer.write(3, &cross.handle, size, Vec::new(), true);
        assert_eq!(told(&cross.written), Told::Written(3, Ok(())));
        assert_eq!(ended(&cross.ending), Ending::Done);
        assert_eq!(
            cross.stream.readable(PIECE_LEN as u64, PIECE_LEN as u64),
            Readable::Now
        );
    }

    /// A file that does not come whole is gone to what read it: the place is given up, or the
    /// writer ended short.
    #[test]
    fn a_file_that_does_not_come_whole_is_gone_to_the_reader() {
        let cross = crossing("relay-broken", 3 * PIECE_LEN as u64);
        cross.writer.write(1, &cross.handle, 0, piece(0), false);
        assert_eq!(told(&cross.written), Told::Written(1, Ok(())));
        assert_eq!(cross.stream.readable(0, 4096), Readable::Now);
        // The terminal gives the place up (the source's view ends, the person stops).
        assert!(
            cross
                .writer
                .stop_place(&cross.handle, Ending::Cancelled)
                .is_some()
        );
        assert_eq!(ended(&cross.ending), Ending::Cancelled);
        assert_eq!(cross.stream.readable(0, 4096), Readable::Never);
        cross.reader.read(2, &cross.handle, 0, 4096);
        assert_eq!(told(&cross.read), Told::Read(2, Err(FileError::Gone)));
        // And one that is shorter than it said breaks it the same way.
        let short = crossing("relay-short", 3 * PIECE_LEN as u64);
        short.writer.write(1, &short.handle, 0, piece(0), true);
        assert_eq!(told(&short.written), Told::Written(1, Err(FileError::Io)));
        assert!(matches!(ended(&short.ending), Ending::Failed(_)));
        assert_eq!(short.stream.readable(0, 4096), Readable::Never);
    }

    /// The pane that reads is told whenever bytes come, so that it serves the reads it parked.
    #[test]
    fn the_reader_is_told_when_bytes_come_and_when_the_file_ends() {
        let dir = Dir::new("relay-told");
        let relay = dir.join("relay");
        fs::create_dir_all(&relay).unwrap();
        let (writer, written, _) = files();
        let told_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = Arc::clone(&told_count);
        let stream = Stream::new(4, Some(relay.clone()), move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let settle = Settle::streamed(Arc::clone(&stream), |_| {});
        let handle = "d1d1".repeat(8);
        writer.keep_dropped(&handle, relay.join("f"), 4, settle);
        writer.write(1, &handle, 0, b"ab".to_vec(), false);
        assert_eq!(told(&written), Told::Written(1, Ok(())));
        let after_first = told_count.load(std::sync::atomic::Ordering::SeqCst);
        assert!(after_first >= 1, "told that bytes came");
        writer.write(2, &handle, 2, b"cd".to_vec(), true);
        assert_eq!(told(&written), Told::Written(2, Ok(())));
        assert!(
            told_count.load(std::sync::atomic::Ordering::SeqCst) > after_first,
            "told that it is whole"
        );
        assert!(stream.is_whole());
    }
}
