//! A folder an application is promised of a drag out of a view (specification §8.12), on the
//! terminal's side: Finder asks for the folder, the terminal makes a place of it, the program says
//! the tree entry by entry (`make`) and sends each file's bytes to the place that came with it,
//! and the folder is given its name when the program says it is whole (`finish`).
//!
//! **The folder is built where the person cannot see it and is named once.** Beside the place
//! the application asked for there is a hidden folder of the terminal's own, `.<name>.<tag>.pencere-folder`,
//! with two folders in it that are siblings: `tree`, which is the folder the person will have, and
//! `parts`, where the bytes of each file are written before the file has its place in the tree.
//! The tree is given its name by one exclusive rename; whatever stops the folder (the person
//! gives it up, the view ends, the disk is full, the pane closes) removes the hidden folder with
//! everything in it, and nothing is left.
//!
//! **Nothing is ever written through a link, and the program names every path of the tree.**
//! Every entry is made relative to the descriptor of the folder `tree`, one part at a time
//! (`mkdirat`, `openat` with `O_NOFOLLOW`, `symlinkat`), never by a joined path that is followed
//! through whatever its parts have become (a path of 1024 bytes joined to where the folder is can
//! pass the system's `PATH_MAX`); a link that is in the way of a path is `link` whatever the
//! program called its parts, and what is made beneath a link is nothing. A file's part is outside
//! the tree, in `parts`, which no path of the program reaches: it is created with `O_CREAT |
//! O_EXCL | O_NOFOLLOW` and written by its descriptor, never by a path again, so a link the
//! program makes with the name its part is guessed to have leads nowhere. A file is given its
//! name when it lands — the next free one (`name 2`) by a rename or a hard link that fails where
//! anything is, never by the name that was free when it was asked for — and under the lock of the
//! folder's promise, so that a folder that is named or given up never has a file land in it after.
//! A link is made with the target as the program said it, which is never read.
//!
//! **A folder built for another pane** ([`Folder::relayed`]) is built the same way and named by no
//! one: each entry is told to the [`Tree`] the other pane's program lists it by, a file is a part in
//! the tree's own folder that the other pane reads as it is written ([`super::relay::Stream`]), and
//! when the program says the folder is whole the tree is told so, with what it left out. The
//! next file is not made until the others' unread bytes are less than [`super::WINDOW`]
//! ([`Folder::holds`]).

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bt_core::pencere::{EntryError, FileError, Left};

use super::files::{NAME_MAX, Part, Quarantine, lock, write_error};
use super::places::{Ending, Landing, MOST_NAMES, Naming, Settle, no_file_text};
use super::relay::{Stream, WINDOW};
use super::transfers::Transfers;
use super::tree::{MOST_PENDING, Tree};
use crate::download::{free_space_of, keep_both_names};

/// Whether a disk with `free` bytes (`None`: it could not be asked) takes `extra` more and still has `floor`.
pub(super) fn has_room(free: Option<u64>, extra: u64, floor: u64) -> bool {
    free.is_none_or(|free| free >= floor.saturating_add(extra))
}

/// What ends the name of the hidden folder.
const FOLDER_SUFFIX: &str = ".pencere-folder";

/// The folder of the terminal's own that a folder is built in, once it is needed.
enum Root {
    /// Nothing is made on the disk yet: the first thing that needs it makes it, on the worker's
    /// thread (the place is made on the main queue, which waits for no disk).
    Unmade,
    Made(Build),
    /// The folder is named or thrown away: nothing is made of it any more.
    Gone,
}

/// The hidden folder, as the terminal holds it open.
struct Build {
    /// Where it is: removed as a whole when the folder is given up.
    path: PathBuf,
    /// Where the parts are, for a file's own descriptor to be made by (`create_new`).
    parts_path: PathBuf,
    /// The hidden folder itself, which the tree is given its name from.
    root: OwnedFd,
    /// The folder that will be the person's: every entry is made relative to it.
    tree: OwnedFd,
}

/// One folder an application asked for.
pub(super) struct Folder {
    /// The promise of the whole folder, which a file of it never ends: it is touched by every
    /// `make`, write and fetch (the silence the terminal watches for is the folder's, not a file's), and
    /// it is named once, by `finish`. Its length is nothing.
    landing: Arc<Landing>,
    /// Where the application asked for the folder.
    target: PathBuf,
    /// The end of the folder's handle, which the hidden folder's name carries so that two
    /// folders asked for beside one another have each their own.
    tag: String,
    root: Mutex<Root>,
    /// The handles of the places of its files that are open: a fetch of any is the folder's
    /// program being patient.
    children: Mutex<HashSet<String>>,
    /// A disk with no room stopped the folder: the application is told that and not only that
    /// it was cancelled.
    full: AtomicBool,
    /// Where the folder is told to, as it is built, where it is built for another pane's program
    /// to list and read.
    relay: Option<Arc<Tree>>,
    /// How many of the program's `make`s of files are held, waiting for the others' bytes to be read.
    held: AtomicUsize,
}

/// What the place of a file is to know of where it goes: the folders it is in, its name, and the stream another
/// pane reads it by where the folder is built for one.
pub(super) type MadeFile = (Vec<String>, String, Option<Arc<Stream>>);

impl Folder {
    pub(super) fn new(handle: &str, target: PathBuf, settle: Settle) -> Arc<Self> {
        Self::with_relay(handle, target, settle, None)
    }

    /// A folder built for another pane's program, which reads it as it is built by `tree`.
    pub(super) fn relayed(
        handle: &str,
        target: PathBuf,
        settle: Settle,
        tree: Arc<Tree>,
    ) -> Arc<Self> {
        Self::with_relay(handle, target, settle, Some(tree))
    }

    fn with_relay(
        handle: &str,
        target: PathBuf,
        settle: Settle,
        relay: Option<Arc<Tree>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            landing: Landing::new(0, settle),
            target,
            tag: handle[handle.len().saturating_sub(8)..].to_owned(),
            root: Mutex::new(Root::Unmade),
            children: Mutex::new(HashSet::new()),
            full: AtomicBool::new(false),
            relay,
            held: AtomicUsize::new(0),
        })
    }

    /// Whether the next file of the folder waits: the files before it have this much written and not
    /// yet read by the pane that reads them ([`WINDOW`]). A single file is never held.
    ///
    /// Any entry waits where the other pane has not been told of [`MOST_PENDING`] of them; a folder that
    /// is over (given up, whole) holds nothing.
    pub(super) fn holds(&self, file: bool) -> bool {
        self.relay.as_ref().is_some_and(|tree| {
            tree.is_open() && ((file && tree.unread() >= WINDOW) || tree.pending() >= MOST_PENDING)
        })
    }

    /// How many bytes the pane that reads the folder has read of it: the terminal watches that the
    /// program that waits for it is not waiting for nothing.
    pub(super) fn read(&self) -> u64 {
        self.relay.as_ref().map_or(0, |tree| tree.link().read())
    }

    /// How many `make`s of files wait for [`Self::holds`] to end.
    pub(super) fn held(&self) -> &AtomicUsize {
        &self.held
    }

    pub(super) fn landing(&self) -> Arc<Landing> {
        Arc::clone(&self.landing)
    }

    /// The program does something for the folder (`make`, a write, a fetch, `finish`): `true`
    /// where the folder is still wanted.
    pub(super) fn touch(&self) -> bool {
        self.landing.begin()
    }

    /// A disk with no room stopped the folder, or a file of it.
    pub(super) fn note_full(&self) {
        self.full.store(true, Ordering::Release);
    }

    pub(super) fn add_child(&self, handle: &str) {
        lock(&self.children).insert(handle.to_owned());
    }

    pub(super) fn forget_child(&self, handle: &str) {
        lock(&self.children).remove(handle);
    }

    /// The files the folder still holds the places of, and holds them no more.
    pub(super) fn take_children(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.children))
            .into_iter()
            .collect()
    }

    /// Whether a fetch of the place of any file of the folder is under way.
    pub(super) fn fetching(&self, transfers: &Transfers) -> bool {
        lock(&self.children)
            .iter()
            .any(|child| transfers.fetching(child))
    }

    /// Does `act` with the hidden folder, which is made first if it is not yet. `fail` says what
    /// a folder that cannot be made, or is gone, is for the caller.
    fn with_build<R, E>(
        &self,
        fail: impl FnOnce(io::Error) -> E,
        act: impl FnOnce(&Build) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut root = lock(&self.root);
        if matches!(*root, Root::Unmade) {
            match Build::create(&self.target, &self.tag) {
                Ok(build) => *root = Root::Made(build),
                Err(error) => return Err(fail(error)),
            }
        }
        match &*root {
            Root::Made(build) => act(build),
            _ => Err(fail(io::Error::other("the folder is over"))),
        }
    }

    // ---- what the program asks for ------------------------------------------------

    /// The folder `parts` is made, with the folders on the way.
    pub(super) fn make_folder(&self, parts: &[String]) -> Result<(), EntryError> {
        self.with_build(
            |error| entry_error(&error),
            |build| build.make_folder(parts),
        )?;
        match &self.relay {
            Some(tree) if !tree.add_folder(parts) => Err(EntryError::Io),
            _ => Ok(()),
        }
    }

    /// A link at `parts` that points at `target`, under the next free name where the name is
    /// taken: the name it landed under where it is not the one asked.
    pub(super) fn make_link(
        &self,
        parts: &[String],
        target: &str,
    ) -> Result<Option<String>, EntryError> {
        let landed = self.with_build(
            |error| entry_error(&error),
            |build| build.make_link(parts, target),
        )?;
        if let Some(tree) = &self.relay {
            // The link is told under the name it landed under.
            let mut at = parts.to_vec();
            if let (Some(last), Some(name)) = (at.last_mut(), &landed) {
                last.clone_from(name);
            }
            if !tree.add_link(&at, target) {
                return Err(EntryError::Io);
            }
        }
        Ok(landed)
    }

    /// The folders on the way to the file `parts` are made, and what the file's place is to know
    /// of where it goes: the folders it is in and its name.
    pub(super) fn make_file(&self, parts: &[String]) -> Result<MadeFile, EntryError> {
        let (parent, name) = self.with_build(
            |error| entry_error(&error),
            |build| build.prepare_file(parts),
        )?;
        let stream = match &self.relay {
            Some(tree) => Some(tree.add_file(parts).ok_or(EntryError::Io)?),
            None => None,
        };
        Ok((parent, name, stream))
    }

    /// Whether the disk the folder is built on can take `extra` more bytes and still have `floor`
    /// free (asked of the hidden folder's own descriptor). Where it cannot be asked, there is room:
    /// the write says otherwise.
    pub(super) fn has_room(&self, extra: u64, floor: u64) -> io::Result<bool> {
        self.with_build(
            |error| error,
            |build| {
                Ok(has_room(
                    free_space_of(build.root.as_raw_fd()),
                    extra,
                    floor,
                ))
            },
        )
    }

    /// The part of the file whose place `handle` names: made new, outside the tree; where the file is
    /// read by another pane as it is written, in the folder of the tree it is told to, where it stays
    /// when it is whole.
    pub(super) fn create_part(
        &self,
        handle: &str,
        stream: Option<&Arc<Stream>>,
    ) -> io::Result<Part> {
        if self.relay.is_some()
            && let Some(path) = stream.and_then(|stream| stream.path())
        {
            let path = path.to_path_buf();
            return self.with_build(|error| error, |_| Part::create_at(path));
        }
        self.with_build(
            |error| error,
            |build| Part::create_at(build.parts_path.join(handle)),
        )
    }

    /// The file whose part is `part` lands in the folders `parent` as `name` or the next free one,
    /// while the folder is wanted, and only then. The file is made durable first and marked as
    /// what came from a program (the part is the terminal's own, a regular file nobody else can
    /// reach), so that nothing is done to the name it lands under.
    pub(super) fn land(
        &self,
        mut part: Part,
        parent: &[String],
        name: &str,
        stream: Option<&Arc<Stream>>,
        quarantine: &Quarantine,
    ) -> Result<(), Naming> {
        // A file that another pane reads as it is written stays where it is: it is told whole, and
        // is deleted when it has been read.
        if let (Some(_), Some(stream)) = (&self.relay, stream) {
            return self
                .landing
                .while_waiting(|| {
                    part.mark_kept();
                    stream.finish_sized(part.length);
                })
                .ok_or(Naming::Over);
        }
        part.sync().map_err(Naming::Io)?;
        quarantine(part.path());
        let landed = self.landing.while_waiting(|| {
            self.with_build(|error| error, |build| build.land(&mut part, parent, name))
        });
        match landed {
            None => Err(Naming::Over),
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => {
                if matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
                    self.note_full();
                }
                Err(Naming::Io(error))
            }
        }
    }

    /// The program says the folder is whole: it is given its name, the person's or the next free
    /// one, in one step that fails where anything is, only while it is wanted, and the
    /// application hears it is there. What is not whole, or is not wanted, is thrown away and the
    /// program is told it did not get its name (`Err`; the session says `cancelled` of a folder the
    /// person gave up).
    pub(super) fn finish(&self, left: Vec<Left>) -> Result<(), FileError> {
        if !self.touch() {
            self.fail_relay();
            self.discard();
            return Err(FileError::Io);
        }
        if let Some(tree) = &self.relay {
            // Nothing is named: the folder is whole when the pane that lists it is told so, with
            // what the program could not send, before the promise says it is there.
            return match self.landing.name_with(|| Ok::<(), io::Error>(())) {
                Ok(()) => {
                    tree.finish(left);
                    self.landing.say(Ending::Done);
                    self.discard();
                    Ok(())
                }
                Err(_) => {
                    tree.fail();
                    self.discard();
                    Err(FileError::Io)
                }
            };
        }
        let named = self
            .landing
            .name_with(|| self.with_build(|error| error, |build| build.name_tree(&self.target)));
        match named {
            Ok(()) => {
                self.landing.say(Ending::Done);
                self.discard();
                Ok(())
            }
            Err(Naming::Over) => {
                self.discard();
                Err(FileError::Io)
            }
            Err(Naming::Io(error)) => {
                self.landing.close(Ending::Failed(no_file_text(&error)));
                self.discard();
                Err(write_error(error))
            }
            Err(Naming::Size) => {
                self.landing
                    .close(Ending::Failed("The folder could not be named.".to_owned()));
                self.discard();
                Err(FileError::Io)
            }
        }
    }

    /// The terminal or the program gave the folder up, or a disk with no room stopped it: the
    /// application hears it did not come, and nothing is left. A folder that has its name is
    /// not given up: its promise is kept and only what is left of the hidden folder goes.
    pub(super) fn abort(&self) {
        let ending = if self.full.load(Ordering::Acquire) {
            Ending::Failed("The disk is full on this Mac.".to_owned())
        } else {
            Ending::Cancelled
        };
        self.landing.close(ending);
        self.fail_relay();
        self.discard();
    }

    /// The folder will not be whole: the pane that lists it is told so.
    fn fail_relay(&self) {
        if let Some(tree) = &self.relay {
            tree.fail();
        }
    }

    /// The hidden folder, with everything in it, is removed. What was named had left it. It is
    /// gone when this returns, whichever thread began to remove it: the one that finds the removal
    /// under way waits for it (the pane that closes may be the process's last act).
    pub(super) fn discard(&self) {
        let mut root = lock(&self.root);
        let gone = std::mem::replace(&mut *root, Root::Gone);
        if let Root::Made(build) = gone {
            let path = build.path.clone();
            drop(build);
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // A folder that was built for another pane and ended before it was whole (the view ended)
        // breaks the tree, which a whole one is not.
        self.fail_relay();
        self.discard();
    }
}

impl Build {
    /// Makes the hidden folder beside `target`, and `tree` and `parts` in it.
    fn create(target: &Path, tag: &str) -> io::Result<Self> {
        let parent = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let name = target
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a place with no name"))?
            .to_string_lossy();
        let room = NAME_MAX - ".".len() - ".".len() - tag.len() - FOLDER_SUFFIX.len();
        let mut end = name.len().min(room);
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        let path = parent.join(format!(".{}.{tag}{FOLDER_SUFFIX}", &name[..end]));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Self::open(path.clone()).inspect_err(|_| {
            let _ = fs::remove_dir_all(&path);
        })
    }

    fn open(path: PathBuf) -> io::Result<Self> {
        let root = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)
            .map(OwnedFd::from)?;
        let tree = c_name("tree")?;
        let parts = c_name("parts")?;
        mkdir_at(root.as_raw_fd(), &tree, 0o777)?;
        mkdir_at(root.as_raw_fd(), &parts, 0o700)?;
        let tree = open_dir_at(root.as_raw_fd(), &tree)?;
        Ok(Self {
            parts_path: path.join("parts"),
            path,
            root,
            tree,
        })
    }

    /// The folder at `parts` below the tree, opened one part at a time and none followed. With
    /// `make` the folders that are not there are made.
    fn walk(&self, parts: &[String], make: bool) -> Result<OwnedFd, EntryError> {
        // Every part is looked at before anything is made, so that a path that is not names makes
        // nothing on the way to the part that is not.
        let names = parts
            .iter()
            .map(|part| part_name(part))
            .collect::<Result<Vec<_>, _>>()?;
        let mut here = self.tree.try_clone().map_err(|error| entry_error(&error))?;
        for name in names {
            let mut made = false;
            here = loop {
                match open_dir_at(here.as_raw_fd(), &name) {
                    Ok(next) => break next,
                    Err(error) if make && !made && error.raw_os_error() == Some(libc::ENOENT) => {
                        made = true;
                        match mkdir_at(here.as_raw_fd(), &name, 0o777) {
                            Ok(()) => {}
                            // Made meanwhile: it is looked at again.
                            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {}
                            Err(error) => return Err(entry_error(&error)),
                        }
                    }
                    Err(error) => return Err(in_the_way(here.as_raw_fd(), &name, &error)),
                }
            };
        }
        Ok(here)
    }

    fn make_folder(&self, parts: &[String]) -> Result<(), EntryError> {
        let (last, on_the_way) = parts.split_last().ok_or(EntryError::Io)?;
        let name = part_name(last)?;
        let dir = self.walk(on_the_way, true)?;
        match mkdir_at(dir.as_raw_fd(), &name, 0o777) {
            Ok(()) => Ok(()),
            // A folder that is there is the folder; anything else, a link included, is in the way.
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {
                match kind_at(dir.as_raw_fd(), &name) {
                    Ok(libc::S_IFDIR) => Ok(()),
                    Ok(_) => Err(EntryError::Exists),
                    Err(error) => Err(entry_error(&error)),
                }
            }
            Err(error) => Err(entry_error(&error)),
        }
    }

    fn make_link(&self, parts: &[String], target: &str) -> Result<Option<String>, EntryError> {
        let (last, on_the_way) = parts.split_last().ok_or(EntryError::Io)?;
        part_name(last)?;
        let target = CString::new(target).map_err(|_| EntryError::Io)?;
        let dir = self.walk(on_the_way, true)?;
        for name in names(last, false).take(MOST_NAMES) {
            let named = c_name(&name).map_err(|_| EntryError::Io)?;
            match symlink_at(&target, dir.as_raw_fd(), &named) {
                Ok(()) => return Ok((name != *last).then_some(name)),
                Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {}
                Err(error) => {
                    return Err(match error.raw_os_error() {
                        Some(libc::ENOTSUP | libc::ENOSYS | libc::EPERM) => EntryError::Unsupported,
                        _ => entry_error(&error),
                    });
                }
            }
        }
        Err(EntryError::Io)
    }

    fn prepare_file(&self, parts: &[String]) -> Result<(Vec<String>, String), EntryError> {
        let (last, on_the_way) = parts.split_last().ok_or(EntryError::Io)?;
        part_name(last)?;
        self.walk(on_the_way, true)?;
        Ok((on_the_way.to_vec(), last.clone()))
    }

    /// Gives `part` the name `name` in the folders `parent`, or the next free one.
    fn land(&self, part: &mut Part, parent: &[String], name: &str) -> io::Result<()> {
        let dir = self.walk(parent, false).map_err(|error| match error {
            EntryError::Space => io::Error::from_raw_os_error(libc::ENOSPC),
            _ => io::Error::other("a folder on the way is not a folder"),
        })?;
        let from = part
            .path()
            .file_name()
            .and_then(|name| CString::new(name.as_bytes()).ok())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let parts = open_dir_at(self.root.as_raw_fd(), &c_name("parts")?)?;
        let mut taken = io::Error::from(io::ErrorKind::AlreadyExists);
        for name in names(name, false).take(MOST_NAMES) {
            let to = c_name(&name)?;
            match rename_new_at(parts.as_raw_fd(), &from, dir.as_raw_fd(), &to) {
                Ok(()) => {
                    part.mark_kept();
                    return Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = error,
                Err(error) => return Err(error),
            }
        }
        Err(taken)
    }

    /// Gives the tree the name `target` has or the next free one, beside where it was asked for.
    fn name_tree(&self, target: &Path) -> io::Result<()> {
        let parent = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let name = target
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a place with no name"))?
            .to_string_lossy();
        let beside = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(parent)
            .map(OwnedFd::from)?;
        let tree = c_name("tree")?;
        let mut taken = io::Error::from(io::ErrorKind::AlreadyExists);
        for name in names(&name, true).take(MOST_NAMES) {
            let to = c_name(&name)?;
            match rename_folder_new(self.root.as_raw_fd(), &tree, beside.as_raw_fd(), &to) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = error,
                Err(error) => return Err(error),
            }
        }
        Err(taken)
    }
}

/// The names a thing of `name` is given in turn: its own and the numbered ones after it
/// (`name 2.ext`, [`keep_both_names`]).
fn names(name: &str, folder: bool) -> impl Iterator<Item = String> {
    keep_both_names(Path::new(name), folder).map(|path| path.to_string_lossy().into_owned())
}

/// What the terminal answers of a failure to make an entry.
fn entry_error(error: &io::Error) -> EntryError {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => EntryError::Space,
        _ => EntryError::Io,
    }
}

/// A part of a path the program said that is not a name: nothing of the sort is made (the
/// session refuses them first, and this is not the only thing that stands in the way).
fn part_name(part: &str) -> Result<CString, EntryError> {
    if part.is_empty() || part == "." || part == ".." || part.contains(['/', '\0']) {
        return Err(EntryError::Io);
    }
    c_name(part).map_err(|_| EntryError::Io)
}

/// What is at `name` in `at`, when it could not be opened as a folder: a link on the way, or
/// something that is not a folder, or the failure the system gave.
fn in_the_way(at: RawFd, name: &CStr, error: &io::Error) -> EntryError {
    match kind_at(at, name) {
        Ok(libc::S_IFLNK) => EntryError::Link,
        Ok(libc::S_IFDIR) | Err(_) => entry_error(error),
        Ok(_) => EntryError::Exists,
    }
}

pub(super) fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// What is at `name` in `at`, a link itself and not what it leads to: its type (`S_IFDIR` and the
/// others).
pub(super) fn kind_at(at: RawFd, name: &CStr) -> io::Result<libc::mode_t> {
    // SAFETY: an all-zero `stat` is a valid value for the system to fill in.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: an open descriptor, a NUL-terminated name that lives through the call, and a `stat`
    // of ours to be filled.
    let done =
        unsafe { libc::fstatat(at, name.as_ptr(), &raw mut stat, libc::AT_SYMLINK_NOFOLLOW) };
    if done == 0 {
        Ok(stat.st_mode & libc::S_IFMT)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The folder `name` of `at`, opened and not a link: where a link is the call fails.
pub(super) fn open_dir_at(at: RawFd, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: an open descriptor and a NUL-terminated name that lives through the call.
    let fd = unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a descriptor the system just gave, which nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn mkdir_at(at: RawFd, name: &CStr, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: an open descriptor and a NUL-terminated name that lives through the call.
    let done = unsafe { libc::mkdirat(at, name.as_ptr(), mode) };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A link `name` in `at` that leads to `target`, which is never read; fails where anything is.
fn symlink_at(target: &CStr, at: RawFd, name: &CStr) -> io::Result<()> {
    // SAFETY: two NUL-terminated strings that live through the call and an open descriptor.
    let done = unsafe { libc::symlinkat(target.as_ptr(), at, name.as_ptr()) };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Gives the folder `from` of `from_dir` the name `to` in `to_dir` if nothing is there, as one
/// step in the file system that fails where anything is (`RENAME_EXCL`), and where the file system
/// has no such rename by a folder made at the name, which is a reservation that a folder is renamed
/// over.
fn rename_folder_new(from_dir: RawFd, from: &CStr, to_dir: RawFd, to: &CStr) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: open descriptors and NUL-terminated names that live through the call.
        let done = unsafe {
            libc::renameatx_np(
                from_dir,
                from.as_ptr(),
                to_dir,
                to.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        if done == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Not every file system has the rename; the others have said what they think.
        if !matches!(
            error.raw_os_error(),
            Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL)
        ) {
            return Err(error);
        }
    }
    mkdir_at(to_dir, to, 0o700)?;
    // SAFETY: open descriptors and NUL-terminated names that live through the call.
    let done = unsafe { libc::renameat(from_dir, from.as_ptr(), to_dir, to.as_ptr()) };
    if done == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // SAFETY: as above; the reservation is ours, and an empty folder.
    unsafe { libc::unlinkat(to_dir, to.as_ptr(), libc::AT_REMOVEDIR) };
    Err(error)
}

/// Gives the file `from` of `from_dir` the name `to` in `to_dir` only if nothing is there: a
/// rename that fails where the name is taken, a hard link (which does too) and then the part's
/// own name is let go, and then the name reserved by a file of its own that the part is renamed
/// over. Every way is made of a name and a descriptor, none of a path.
fn rename_new_at(from_dir: RawFd, from: &CStr, to_dir: RawFd, to: &CStr) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: open descriptors and NUL-terminated names that live through the call.
        let done = unsafe {
            libc::renameatx_np(
                from_dir,
                from.as_ptr(),
                to_dir,
                to.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        if done == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error(),
            Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL)
        ) {
            return Err(error);
        }
    }
    // SAFETY: open descriptors and NUL-terminated names that live through the call.
    let linked = unsafe { libc::linkat(from_dir, from.as_ptr(), to_dir, to.as_ptr(), 0) };
    if linked == 0 {
        // The name is the file's now: the part's own is let go (it is the part's to remove again
        // if that fails).
        // SAFETY: as above.
        unsafe { libc::unlinkat(from_dir, from.as_ptr(), 0) };
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // A disk with no hard links (FAT, exFAT, some network shares) says so in one of these.
    if !matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::ENOSYS | libc::EPERM)
    ) {
        return Err(error);
    }
    // SAFETY: an open descriptor and a NUL-terminated name that lives through the call.
    let reserved = unsafe {
        libc::openat(
            to_dir,
            to.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o666 as libc::c_uint,
        )
    };
    if reserved < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor the system just gave, which nothing else owns.
    drop(unsafe { OwnedFd::from_raw_fd(reserved) });
    // SAFETY: open descriptors and NUL-terminated names that live through the call.
    let done = unsafe { libc::renameat(from_dir, from.as_ptr(), to_dir, to.as_ptr()) };
    if done == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // SAFETY: as above; the reservation is ours.
    unsafe { libc::unlinkat(to_dir, to.as_ptr(), 0) };
    Err(error)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use bt_core::pencere::{Entry, FetchError, StageError};

    use super::super::files::{Outcomes, ViewFiles, Watch};
    use super::*;
    use crate::child::wait_until;

    const FOLDER: &str = "0123456789abcdef0123456789abcdef";
    /// The handle the program that reads a folder built for it lists it by.
    const TARGET: &str = "fedcba9876543210fedcba9876543210";

    #[derive(Debug, PartialEq)]
    enum Told {
        Read(u32, Result<Vec<u8>, FileError>),
        Listed(
            u32,
            Result<bt_core::pencere::FolderPage, bt_core::pencere::ReadError>,
        ),
        Opened(u32, Result<Option<u64>, bt_core::pencere::ReadError>),
        Written(u32, Result<(), FileError>),
        Made(u32, Result<Option<String>, EntryError>),
        Finished(u32, Result<(), FileError>),
    }

    struct Tell(Mutex<Sender<Told>>);

    impl Outcomes for Tell {
        fn file_read(&self, read: u32, result: Result<Vec<u8>, FileError>) {
            let _ = lock(&self.0).send(Told::Read(read, result));
        }
        fn file_written(&self, write: u32, result: Result<(), FileError>) {
            let _ = lock(&self.0).send(Told::Written(write, result));
        }
        fn entry_made(&self, make: u32, result: Result<Option<String>, EntryError>) {
            let _ = lock(&self.0).send(Told::Made(make, result));
        }
        fn folder_finished(&self, finish: u32, result: Result<(), FileError>) {
            let _ = lock(&self.0).send(Told::Finished(finish, result));
        }
        fn pipe_ready(&self, _: u32) {}
        fn staged(&self, _: u32, _: Result<u64, StageError>) {}
        fn fetched(&self, _: u32, _: Result<u64, FetchError>) {}
        fn folder_listed(
            &self,
            list: u32,
            result: Result<bt_core::pencere::FolderPage, bt_core::pencere::ReadError>,
        ) {
            let _ = lock(&self.0).send(Told::Listed(list, result));
        }
        fn folder_opened(
            &self,
            open: u32,
            result: Result<Option<u64>, bt_core::pencere::ReadError>,
        ) {
            let _ = lock(&self.0).send(Told::Opened(open, result));
        }
    }

    /// A folder is not let take the disk below the floor of free room: the write that would is refused as a full disk
    /// is, the application hears the disk is full, and nothing is left.
    #[test]
    fn a_folder_that_would_take_the_disk_below_the_floor_stops_as_a_full_disk_does() {
        let rig = Rig::new("photos");
        rig.put("a/one.txt", "c001", b"one");
        // A floor no disk has: what the next write finds is a disk with no room to spare.
        rig.files().set_floor(u64::MAX / 2);
        assert_eq!(rig.file("a/two.txt", "c002"), Ok(None));
        assert_eq!(rig.write("c002", 0, b"two", false), Err(FileError::Space));
        // The session stops the folder at `space`, as it does at a disk that is full.
        rig.files().abort_folder(FOLDER);
        assert_eq!(
            rig.ended(),
            Ending::Failed("The disk is full on this Mac.".to_owned())
        );
        wait_until("the hidden folder to be gone", || rig.hidden().is_none());
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    /// A file of a folder is asked about before each write, not once: room that was there at the first piece is
    /// not room at the last.
    #[test]
    fn the_floor_is_asked_before_each_write_of_a_file_of_a_folder() {
        let rig = Rig::new("photos");
        assert_eq!(rig.file("big.bin", "c001"), Ok(None));
        assert_eq!(rig.write("c001", 0, b"first", false), Ok(()));
        rig.files().set_floor(u64::MAX / 2);
        assert_eq!(rig.write("c001", 5, b"second", true), Err(FileError::Space));
    }

    /// A file the program was let make and never wrote is a place the folder holds until the folder is
    /// over, and not for as long as the view: a program that makes a file and gives it up (the terminal
    /// hears nothing of a place that was never written) cannot grow the table by doing it again.
    #[test]
    fn the_places_of_files_a_folder_never_got_are_let_go_of_when_the_folder_is_over() {
        let rig = Rig::new("photos");
        let alone = rig.files().rows();
        for index in 0..8 {
            assert_eq!(
                rig.file(&format!("never {index}"), &format!("c10{index}")),
                Ok(None)
            );
        }
        assert_eq!(rig.files().rows(), alone + 8);
        rig.files().abort_folder(FOLDER);
        wait_until("the places to be let go of", || rig.files().rows() == alone);
        // A folder that is named holds none either.
        let rig = Rig::new("photos");
        let alone = rig.files().rows();
        rig.put("one.txt", "c001", b"one");
        assert_eq!(rig.file("never.txt", "c002"), Ok(None));
        assert_eq!(rig.finish(), Ok(()));
        wait_until("the places to be let go of", || rig.files().rows() == alone);
    }

    /// A folder the program is asked to build in a folder of the test's, and what the terminal
    /// told of each thing the program asked.
    struct Rig {
        files: Option<ViewFiles>,
        told: Receiver<Told>,
        ends: Receiver<Ending>,
        marked: Arc<Mutex<Vec<PathBuf>>>,
        dir: PathBuf,
        ids: AtomicU32,
    }

    impl Rig {
        /// A folder called `name` asked for in a folder of its own; nothing is made on the disk.
        fn new(name: &str) -> Self {
            Self::build(name, None)
        }

        /// A folder another pane reads as it is built: the files are the tree's, which the handle
        /// `TARGET` names for the program that reads them.
        fn relayed(name: &str) -> (Self, Arc<Tree>) {
            static STORES: AtomicU32 = AtomicU32::new(0);
            let store = std::env::temp_dir().join(format!(
                "bateri-folders-store-{}-{}",
                std::process::id(),
                STORES.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&store).expect("a folder");
            let tree = Tree::new(store);
            let rig = Self::build(name, Some(Arc::clone(&tree)));
            rig.files().keep_relay_dir(TARGET, Arc::clone(&tree));
            (rig, tree)
        }

        fn build(name: &str, tree: Option<Arc<Tree>>) -> Self {
            static RIGS: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "bateri-folders-{}-{}",
                std::process::id(),
                RIGS.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).expect("a folder");
            let (sender, told) = mpsc::channel();
            let marked = Arc::new(Mutex::new(Vec::new()));
            let mark = Arc::clone(&marked);
            let files = ViewFiles::new(
                Arc::new(Tell(Mutex::new(sender))),
                Arc::new(move |path: &Path| lock(&mark).push(path.to_owned())),
            );
            let (end, ends) = mpsc::channel();
            let settle = Settle::new(move |ending| {
                let _ = end.send(ending);
            });
            match tree {
                Some(tree) => files.keep_relayed_folder(FOLDER, dir.join(name), settle, tree),
                None => files.keep_dropped_folder(FOLDER, dir.join(name), settle),
            }
            Self {
                files: Some(files),
                told,
                ends,
                marked,
                dir,
                ids: AtomicU32::new(1),
            }
        }

        fn files(&self) -> &ViewFiles {
            self.files.as_ref().expect("the files are there")
        }

        fn id(&self) -> u32 {
            self.ids.fetch_add(1, Ordering::Relaxed)
        }

        fn told(&self) -> Told {
            self.told
                .recv_timeout(Duration::from_secs(10))
                .expect("the worker told what came of the job")
        }

        fn make(&self, path: &str, entry: Entry) -> Result<Option<String>, EntryError> {
            let id = self.id();
            let parts = path.split('/').map(str::to_owned).collect();
            self.files().make_entry(id, FOLDER, parts, entry);
            match self.told() {
                Told::Made(made, result) if made == id => result,
                other => panic!("{other:?}"),
            }
        }

        fn file(&self, path: &str, handle: &str) -> Result<Option<String>, EntryError> {
            self.make(
                path,
                Entry::File {
                    handle: handle.to_owned(),
                },
            )
        }

        fn write(
            &self,
            handle: &str,
            offset: u64,
            bytes: &[u8],
            end: bool,
        ) -> Result<(), FileError> {
            let id = self.id();
            self.files().write(id, handle, offset, bytes.to_vec(), end);
            match self.told() {
                Told::Written(written, result) if written == id => result,
                other => panic!("{other:?}"),
            }
        }

        /// A file of the folder is made, written whole, and is there once this returns.
        fn put(&self, path: &str, handle: &str, bytes: &[u8]) {
            assert_eq!(self.file(path, handle), Ok(None));
            assert_eq!(self.write(handle, 0, bytes, true), Ok(()));
        }

        fn finish(&self) -> Result<(), FileError> {
            let id = self.id();
            self.files().finish_folder(id, FOLDER, Vec::new());
            match self.told() {
                Told::Finished(finished, result) if finished == id => result,
                other => panic!("{other:?}"),
            }
        }

        fn ended(&self) -> Ending {
            self.ends
                .recv_timeout(Duration::from_secs(10))
                .expect("the promise ended")
        }

        /// What is in the folder the test was given, by name.
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.dir)
                .expect("the folder")
                .map(|entry| {
                    entry
                        .expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            names.sort();
            names
        }

        /// The hidden folder the tree is built in, while there is one.
        fn hidden(&self) -> Option<PathBuf> {
            fs::read_dir(&self.dir)
                .expect("the folder")
                .map(|entry| entry.expect("an entry").path())
                .find(|path| path.to_string_lossy().ends_with(FOLDER_SUFFIX))
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            drop(self.files.take());
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn read(path: &Path) -> String {
        String::from_utf8(fs::read(path).expect("a file")).expect("text")
    }

    /// The tree the program says is the tree there is, and it is named once: files, an empty
    /// folder, a name that starts with a dot, and a link that points where it was told, which is
    /// not read.
    #[test]
    fn a_tree_a_program_builds_lands_whole_and_the_application_hears_it_once() {
        let rig = Rig::new("photos");
        assert_eq!(rig.make("a/empty", Entry::Folder), Ok(None));
        rig.put("a/one.txt", "c001", b"one");
        rig.put(".git/config", "c002", b"[core]");
        assert_eq!(
            rig.make(
                "to-nowhere",
                Entry::Link {
                    target: "../../a/path/that/is/not/there".to_owned()
                }
            ),
            Ok(None)
        );
        assert!(rig.hidden().is_some(), "built where nobody sees it");
        assert!(
            !rig.names().contains(&"photos".to_owned()),
            "and not named before the program says it is whole"
        );
        assert_eq!(rig.finish(), Ok(()));
        assert_eq!(rig.ended(), Ending::Done);
        let photos = rig.dir.join("photos");
        assert_eq!(read(&photos.join("a/one.txt")), "one");
        assert_eq!(read(&photos.join(".git/config")), "[core]");
        assert!(photos.join("a/empty").is_dir());
        assert_eq!(
            fs::read_link(photos.join("to-nowhere")).expect("a link"),
            Path::new("../../a/path/that/is/not/there")
        );
        assert_eq!(rig.names(), ["photos"], "nothing is left beside it");
        // The files are marked as what a program wrote, before they have their place; a link is
        // no file.
        let marked = lock(&rig.marked).clone();
        assert_eq!(marked.len(), 2, "{marked:?}");
        assert!(
            marked.iter().all(|path| !path.starts_with(&photos)),
            "{marked:?}"
        );
    }

    /// A name that is taken is never replaced, whatever it is: the file takes the next free one in
    /// its folder when it lands, and the folder takes the next free one when it is named — an empty
    /// folder that is there included, which a plain rename replaces without a word.
    #[test]
    fn a_name_that_is_taken_gives_the_next_free_one_and_what_is_there_stays() {
        let rig = Rig::new("photos");
        fs::create_dir(rig.dir.join("photos")).expect("an empty folder is there");
        fs::create_dir(rig.dir.join("photos 2")).expect("and its number");
        assert_eq!(rig.make("a", Entry::Folder), Ok(None));
        // A file whose name is a folder's that the program made: it lands beside it.
        rig.put("a", "c001", b"a file");
        // Two files of one name: the second lands as `x 2.txt`.
        rig.put("x.txt", "c002", b"first");
        rig.put("x.txt", "c003", b"second");
        // A link of a name that is taken: it is told where it landed.
        assert_eq!(
            rig.make(
                "x.txt",
                Entry::Link {
                    target: "x".to_owned()
                }
            ),
            Ok(Some("x 3.txt".to_owned()))
        );
        assert_eq!(rig.finish(), Ok(()));
        assert_eq!(rig.ended(), Ending::Done);
        assert_eq!(
            fs::read_dir(rig.dir.join("photos")).expect("kept").count(),
            0,
            "what was there is as it was"
        );
        assert_eq!(
            fs::read_dir(rig.dir.join("photos 2"))
                .expect("kept")
                .count(),
            0
        );
        let named = rig.dir.join("photos 3");
        assert!(named.join("a").is_dir());
        assert_eq!(read(&named.join("a 2")), "a file");
        assert_eq!(read(&named.join("x.txt")), "first");
        assert_eq!(read(&named.join("x 2.txt")), "second");
        assert!(
            named
                .join("x 3.txt")
                .symlink_metadata()
                .expect("a link")
                .is_symlink()
        );
        assert_eq!(rig.names(), ["photos", "photos 2", "photos 3"]);
    }

    /// The program names every path of the tree, and nothing is ever written through a link:
    /// not by a path under a link it made, not by the name its part would have if the part were in
    /// the tree, not by a link another process planted, and not by a name that is another's on a
    /// disk that does not tell upper case from lower.
    #[test]
    fn nothing_is_written_through_a_link_by_any_name() {
        let outside = Rig::new("outside");
        let victim = outside.dir.join("victim.txt");
        fs::write(&victim, "safe").expect("a file");
        let rig = Rig::new("photos");
        // A link to a folder, and entries beneath it, by the name and by another case of it.
        assert_eq!(
            rig.make(
                "d",
                Entry::Link {
                    target: outside.dir.to_string_lossy().into_owned()
                }
            ),
            Ok(None)
        );
        assert_eq!(rig.make("d/x", Entry::Folder), Err(EntryError::Link));
        assert_eq!(rig.file("d/x", "c001"), Err(EntryError::Link));
        let upper = rig.make("D/x", Entry::Folder);
        assert!(
            matches!(upper, Err(EntryError::Link) | Ok(None)),
            "a disk that tells the cases apart makes a folder of its own: {upper:?}"
        );
        // A link at the name a file's part would have: the part is not in the tree, so the file's
        // bytes go where the descriptor was made, and the link is a link.
        let part_name = "c0ffee";
        assert_eq!(rig.file("f.txt", part_name), Ok(None));
        assert_eq!(
            rig.make(
                part_name,
                Entry::Link {
                    target: victim.to_string_lossy().into_owned()
                }
            ),
            Ok(None)
        );
        assert_eq!(rig.write(part_name, 0, b"evil", true), Ok(()));
        // A link planted in the tree by something else, which a later entry would walk through.
        let hidden = rig.hidden().expect("the hidden folder");
        symlink(&outside.dir, hidden.join("tree/planted")).expect("a link");
        assert_eq!(rig.file("planted/y", "c002"), Err(EntryError::Link));
        assert_eq!(rig.make("planted/z", Entry::Folder), Err(EntryError::Link));
        // Something that is not a folder on the way is in the way, and no more.
        assert_eq!(
            rig.make("f.txt/inside", Entry::Folder),
            Err(EntryError::Exists)
        );
        assert_eq!(rig.finish(), Ok(()));
        assert_eq!(read(&victim), "safe", "what a link led to is not written");
        assert_eq!(
            outside.names(),
            ["victim.txt"],
            "and nothing was made where a link led"
        );
        assert_eq!(read(&rig.dir.join("photos/f.txt")), "evil");
        assert!(
            rig.dir
                .join("photos")
                .join(part_name)
                .symlink_metadata()
                .expect("a link")
                .is_symlink()
        );
    }

    /// A path of parts that are not names is made nothing of, whatever the session let by.
    #[test]
    fn a_path_that_is_not_names_makes_nothing() {
        let rig = Rig::new("photos");
        for path in ["../x", "a/../../x", "a//b", "./x", ".."] {
            assert_eq!(rig.make(path, Entry::Folder), Err(EntryError::Io), "{path}");
        }
        assert_eq!(rig.finish(), Ok(()));
        assert_eq!(rig.names(), ["photos"]);
        assert_eq!(
            fs::read_dir(rig.dir.join("photos"))
                .expect("a folder")
                .count(),
            0
        );
    }

    /// A folder given up leaves nothing: not the tree, not the parts, not the hidden folder, and
    /// the application hears it did not come. What the program sends after is refused.
    #[test]
    fn a_folder_given_up_leaves_nothing_and_what_comes_after_is_refused() {
        let rig = Rig::new("photos");
        rig.put("a/done.txt", "c001", b"whole");
        assert_eq!(rig.file("a/half.txt", "c002"), Ok(None));
        assert_eq!(rig.write("c002", 0, b"half", false), Ok(()));
        assert!(rig.hidden().is_some());
        // The person gives it up: the promise is cancelled at once, and the session's word to the
        // terminal (the writes thrown away, the folder thrown away) takes what is left.
        assert_eq!(
            rig.files().stop_place(FOLDER, Ending::Cancelled),
            Some(Vec::new())
        );
        assert_eq!(rig.ended(), Ending::Cancelled);
        rig.files().abort("c002");
        rig.files().abort_folder(FOLDER);
        wait_until("the hidden folder to be gone", || rig.hidden().is_none());
        assert!(rig.names().is_empty(), "{:?}", rig.names());
        // The program that has not heard yet goes on: nothing is made, nothing is written.
        assert_eq!(rig.make("b", Entry::Folder), Err(EntryError::Io));
        assert_eq!(rig.file("b/late.txt", "c003"), Err(EntryError::Io));
        assert_eq!(rig.finish(), Err(FileError::Io));
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    /// The folder whose pane is closed, or whose view ended, with no word from the session: the
    /// files are let go of and nothing is left of it.
    #[test]
    fn a_folder_whose_files_are_let_go_of_leaves_nothing() {
        let mut rig = Rig::new("photos");
        rig.put("a/one.txt", "c001", b"whole");
        assert_eq!(rig.file("a/two.txt", "c002"), Ok(None));
        assert_eq!(rig.write("c002", 0, b"half", false), Ok(()));
        assert!(rig.hidden().is_some());
        drop(rig.files.take());
        assert_eq!(rig.ended(), Ending::Cancelled);
        // Gone when the files are, not some time after: the pane that closed may be the process's last act.
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    /// The person gives the folder up while the terminal has been asked to name it: the program is
    /// told by what came of it. A folder that was named is there, and its promise is kept; one
    /// that was not is not, and nothing is left.
    #[test]
    fn a_folder_given_up_around_its_naming_is_what_the_naming_says() {
        // Named first: giving up is too late, and the abort that follows throws nothing away.
        let rig = Rig::new("photos");
        rig.put("one.txt", "c001", b"one");
        assert_eq!(rig.finish(), Ok(()));
        assert_eq!(rig.ended(), Ending::Done);
        assert_eq!(rig.files().stop_place(FOLDER, Ending::Cancelled), None);
        rig.files().abort_folder(FOLDER);
        rig.files().abort_folder(FOLDER);
        assert_eq!(read(&rig.dir.join("photos/one.txt")), "one");
        assert_eq!(rig.names(), ["photos"]);
        // Given up first: the naming is refused and the folder is not there.
        let rig = Rig::new("photos");
        rig.put("one.txt", "c001", b"one");
        assert!(rig.files().stop_place(FOLDER, Ending::Cancelled).is_some());
        assert_eq!(rig.finish(), Err(FileError::Io));
        assert_eq!(rig.ended(), Ending::Cancelled);
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    /// What the program does for a folder is what the terminal watches for: every entry, and every
    /// write, is the folder's, not only a file's.
    #[test]
    fn the_silence_the_terminal_watches_is_the_folders_and_not_a_files() {
        let rig = Rig::new("photos");
        let watch = |seen| rig.files().watch(FOLDER, seen);
        assert_eq!(watch(0), super::super::files::Watch::Stalled);
        assert_eq!(rig.make("a", Entry::Folder), Ok(None));
        assert_eq!(watch(0), super::super::files::Watch::Moving(1));
        assert_eq!(rig.file("a/x.txt", "c001"), Ok(None));
        assert_eq!(rig.write("c001", 0, b"x", false), Ok(()));
        assert_eq!(watch(1), super::super::files::Watch::Moving(3));
        assert_eq!(watch(3), super::super::files::Watch::Stalled);
    }

    /// What the worker told, left for the test to look through: the answers of a folder that is read as
    /// it is built come in the order the two programs make them, which a test does not decide.
    fn pick(told: &mut Vec<Told>, wanted: impl Fn(&Told) -> bool) -> Told {
        let at = told
            .iter()
            .position(wanted)
            .unwrap_or_else(|| panic!("not told: {told:?}"));
        told.remove(at)
    }

    impl Rig {
        /// Nothing is told for a while: what was asked is waiting.
        fn quiet(&self) {
            assert!(
                matches!(
                    self.told.recv_timeout(Duration::from_millis(300)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ),
                "something was told"
            );
        }

        fn gather(&self, count: usize) -> Vec<Told> {
            (0..count).map(|_| self.told()).collect()
        }
    }

    /// The program that reads a folder as it is built lists it, opens its files and reads them while the
    /// program that builds it still sends: a page that has nothing to give waits for the builder, a read
    /// of bytes not written yet waits for them, and the end is told with what the builder left out, as the
    /// folder's last page.
    #[test]
    fn a_folder_built_for_another_pane_is_listed_and_read_as_the_program_builds_it() {
        let (rig, tree) = Rig::relayed("photos");
        let files = rig.files();
        // Nothing is made yet: the page waits, and nobody is told.
        files.list_folder(1, TARGET, 1 << 19);
        rig.quiet();
        let made = rig.id();
        files.make_entry(made, FOLDER, vec!["a".to_owned()], Entry::Folder);
        let mut told = rig.gather(2);
        assert_eq!(
            pick(
                &mut told,
                |told| matches!(told, Told::Made(id, _) if *id == made)
            ),
            Told::Made(made, Ok(None))
        );
        let Told::Listed(1, Ok(page)) = pick(&mut told, |told| matches!(told, Told::Listed(1, _)))
        else {
            panic!("a page");
        };
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].path, "a");
        assert!(!page.end);

        // A file, which the page tells before a byte of it is written, with no length.
        assert_eq!(rig.file("a/one.txt", "c001"), Ok(None));
        files.list_folder(2, TARGET, 1 << 19);
        let Told::Listed(2, Ok(page)) = rig.told() else {
            panic!("a page");
        };
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            (page.entries[0].kind.as_str(), page.entries[0].size),
            ("file", None)
        );
        files.open_in_folder(3, TARGET, vec!["a".to_owned(), "one.txt".to_owned()], "one");
        assert_eq!(rig.told(), Told::Opened(3, Ok(None)));

        // The read waits for the bytes, and is answered when the program writes them.
        files.read(4, "one", 0, 3);
        rig.quiet();
        let written = rig.id();
        files.write(written, "c001", 0, b"one".to_vec(), true);
        let mut told = rig.gather(2);
        assert_eq!(
            pick(
                &mut told,
                |told| matches!(told, Told::Written(id, _) if *id == written)
            ),
            Told::Written(written, Ok(()))
        );
        assert_eq!(
            pick(&mut told, |told| matches!(told, Told::Read(4, _))),
            Told::Read(4, Ok(b"one".to_vec()))
        );
        // The end of the file is nothing, and the file is deleted when it was read.
        files.read(5, "one", 3, 100);
        assert_eq!(rig.told(), Told::Read(5, Ok(Vec::new())));
        assert!(!tree.store().join("f0").exists());

        // The last page is asked for before the program is done, and is answered when it is.
        files.list_folder(6, TARGET, 1 << 19);
        rig.quiet();
        let finished = rig.id();
        files.finish_folder(
            finished,
            FOLDER,
            vec![Left {
                path: "a/secret".to_owned(),
                reason: "unreadable".to_owned(),
            }],
        );
        let mut told = rig.gather(2);
        assert_eq!(
            pick(
                &mut told,
                |told| matches!(told, Told::Finished(id, _) if *id == finished)
            ),
            Told::Finished(finished, Ok(()))
        );
        let Told::Listed(6, Ok(page)) = pick(&mut told, |told| matches!(told, Told::Listed(6, _)))
        else {
            panic!("the last page");
        };
        assert!(page.end && page.entries.is_empty());
        assert_eq!(page.left.len(), 1);
        assert_eq!(page.left[0].path, "a/secret");
        assert_eq!(rig.ended(), Ending::Done);
        // What the folder was built in is gone: nothing is left beside the place.
        wait_until("the hidden folder to be gone", || rig.hidden().is_none());
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    /// A folder is sent a file at a time at the pace of the pane that reads it: while a window's worth of what
    /// was written has not been read, the next file is not made (the program waits for the terminal, which the
    /// watch says is no silence), and it is made when the other pane has read what it needs to. The first file is
    /// never held, however large.
    #[test]
    fn the_next_file_of_a_folder_for_another_pane_waits_for_what_that_pane_has_not_read() {
        let (rig, _tree) = Rig::relayed("photos");
        let files = rig.files();
        assert_eq!(rig.file("big.bin", "c001"), Ok(None));
        let chunk = vec![7_u8; 1 << 20];
        let pieces = WINDOW >> 20;
        for index in 0..pieces {
            assert_eq!(
                rig.write("c001", index << 20, &chunk, index + 1 == pieces),
                Ok(())
            );
        }
        let second = rig.id();
        files.make_entry(
            second,
            FOLDER,
            vec!["two.bin".to_owned()],
            Entry::File {
                handle: "c002".to_owned(),
            },
        );
        rig.quiet();
        let Watch::Moving(seen) = files.watch(FOLDER, 0) else {
            panic!("the program has sent");
        };
        // The pane that reads has read nothing: the program waits for a pane that does nothing, and is the
        // silent one (it is given up after a while, and not waited on for ever).
        assert_eq!(files.watch(FOLDER, seen), Watch::Stalled);

        // The other pane lists and opens the first file, and reads a piece of it: the program waits for a pane
        // that goes on, and is not silent.
        files.list_folder(1, TARGET, 1 << 19);
        let Told::Listed(1, Ok(page)) = rig.told() else {
            panic!("a page");
        };
        assert_eq!(page.entries.len(), 1, "the held file is not made");
        files.open_in_folder(2, TARGET, vec!["big.bin".to_owned()], "big");
        assert_eq!(rig.told(), Told::Opened(2, Ok(Some(WINDOW))));
        files.read(3, "big", 0, 1 << 20);
        assert!(matches!(rig.told(), Told::Read(3, Ok(_))));
        let Watch::Moving(now) = files.watch(FOLDER, seen) else {
            panic!("the pane that reads went on");
        };
        assert_eq!(files.watch(FOLDER, now), Watch::Stalled);
        // It reads the rest: the next file is made.
        files.read(4, "big", 1 << 20, WINDOW);
        let mut told = rig.gather(2);
        assert_eq!(
            pick(
                &mut told,
                |told| matches!(told, Told::Made(id, _) if *id == second)
            ),
            Told::Made(second, Ok(None))
        );
        let Told::Read(4, Ok(bytes)) = pick(&mut told, |told| matches!(told, Told::Read(4, _)))
        else {
            panic!("the bytes");
        };
        assert_eq!(
            u64::try_from(bytes.len()).expect("a length"),
            WINDOW - (1 << 20)
        );
    }

    /// A folder the program gives up while its next file is held answers what was held (as for a folder that
    /// is over) and is held no more: nothing waits on a folder that is gone.
    #[test]
    fn a_folder_given_up_answers_the_file_that_waited_for_the_other_pane() {
        let (rig, _tree) = Rig::relayed("photos");
        let files = rig.files();
        assert_eq!(rig.file("big.bin", "c001"), Ok(None));
        let chunk = vec![7_u8; 1 << 20];
        let pieces = WINDOW >> 20;
        for index in 0..pieces {
            assert_eq!(
                rig.write("c001", index << 20, &chunk, index + 1 == pieces),
                Ok(())
            );
        }
        let second = rig.id();
        files.make_entry(
            second,
            FOLDER,
            vec!["two.bin".to_owned()],
            Entry::File {
                handle: "c002".to_owned(),
            },
        );
        rig.quiet();
        files.abort_folder(FOLDER);
        assert_eq!(rig.told(), Told::Made(second, Err(EntryError::Io)));
        assert_eq!(files.watch(FOLDER, 0), Watch::Over);
    }

    /// A folder the program gives up is a folder that will not be whole: what waits for it (a page, a read) is
    /// told it will not be, and the promise ends as a failure.
    #[test]
    fn a_folder_the_program_gives_up_breaks_what_the_other_pane_waits_on() {
        let (rig, _tree) = Rig::relayed("photos");
        let files = rig.files();
        assert_eq!(rig.file("a.bin", "c001"), Ok(None));
        files.list_folder(1, TARGET, 1 << 19);
        assert!(matches!(rig.told(), Told::Listed(1, Ok(_))));
        files.open_in_folder(2, TARGET, vec!["a.bin".to_owned()], "a");
        assert_eq!(rig.told(), Told::Opened(2, Ok(None)));
        files.read(3, "a", 0, 100);
        files.list_folder(4, TARGET, 1 << 19);
        rig.quiet();
        files.abort_folder(FOLDER);
        let mut told = rig.gather(2);
        assert_eq!(
            pick(&mut told, |told| matches!(told, Told::Read(3, _))),
            Told::Read(3, Err(FileError::Gone))
        );
        assert_eq!(
            pick(&mut told, |told| matches!(told, Told::Listed(4, _))),
            Told::Listed(4, Err(bt_core::pencere::ReadError::Io))
        );
        assert!(matches!(rig.ended(), Ending::Failed(_) | Ending::Cancelled));
    }

    /// The program that reads a folder lets go of it and of its files: what is kept for them is deleted, and a page
    /// or a read of them is `gone`.
    #[test]
    fn what_the_reading_program_lets_go_of_is_deleted_and_is_gone() {
        let (rig, tree) = Rig::relayed("photos");
        let files = rig.files();
        rig.put("a.bin", "c001", b"abc");
        files.list_folder(1, TARGET, 1 << 19);
        assert!(matches!(rig.told(), Told::Listed(1, Ok(_))));
        files.open_in_folder(2, TARGET, vec!["a.bin".to_owned()], "a");
        assert_eq!(rig.told(), Told::Opened(2, Ok(Some(3))));
        let part = tree.store().join("f0");
        assert!(part.exists());
        files.let_go(&["a".to_owned()]);
        files.read(3, "a", 0, 3);
        assert_eq!(rig.told(), Told::Read(3, Err(FileError::Gone)));
        assert!(!part.exists());
        assert_eq!(tree.unread(), 0);
        files.let_go(&[TARGET.to_owned()]);
        files.list_folder(4, TARGET, 1 << 19);
        assert_eq!(
            rig.told(),
            Told::Listed(4, Err(bt_core::pencere::ReadError::Gone))
        );
        assert!(!tree.store().exists());
    }
}
