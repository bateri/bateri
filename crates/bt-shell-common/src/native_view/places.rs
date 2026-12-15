//! The place an application makes of a drag out of a view: Finder or Mail asks for a file the
//! view said an element carries, the terminal makes a place of it (a handle the program writes
//! the file to, as it writes to the place the person chose in the Save panel) and the application's
//! promise is kept when the file is there.
//!
//! **A promise ends once**: [`Settle`] says how it ended ([`Ending`]) and, dropped before it has
//! said, says it was cancelled, so that no path (the pane closing, the files being let go of, a
//! thread that gave up) leaves an application waiting for a file that will never come.
//!
//! **The file is named once and it is never another's**: the program's bytes are written to a part
//! beside the place ([`super::files`]), and the part is given a name only if the place is still
//! wanted and the file is as long as the view said it would be. A file that is at the place's name
//! is not replaced (the person chose nothing here, an application did, and the person never saw
//! this name): the new file takes the next free one in Finder's form (`name 2.ext`), each name
//! tried as a step that fails where it is taken, and the one that fails after the last byte is
//! told to the program and to the application. The decision and the naming are one step
//! under one lock ([`Landing`]), so that **a terminal that has given a place up never names its
//! part, and one that has named it has kept its promise and cannot give the place up**.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::files::{Part, Quarantine, lock};
use super::folders::Folder;
use super::relay::Stream;
use crate::download::keep_both_names;

/// How the promise of an application that asked for a file ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The file is there: under the name the application was given or, where a file was at that
    /// name, the next free one (`name 2.ext`).
    Done,
    /// The file will not be: the reason, in words the person can read.
    Failed(String),
    /// Nobody wants it any more (the pane closed, the view ended, the program stopped).
    Cancelled,
}

/// The end of an application's promise, which is called **exactly once**: by [`Settle::end`] or,
/// where it is dropped without having said, with [`Ending::Cancelled`].
///
/// A promise whose file is read as it is written ([`Self::streamed`]) tells its [`Stream`] how it
/// ended, at the same moment and on the same two paths, so that no way for the promise to end leaves a
/// read waiting for a file that will not come.
pub struct Settle {
    end: Option<Box<dyn FnOnce(Ending) + Send>>,
    stream: Option<Arc<Stream>>,
}

impl Settle {
    /// A promise that `end` ends.
    pub fn new(end: impl FnOnce(Ending) + Send + 'static) -> Self {
        Self {
            end: Some(Box::new(end)),
            stream: None,
        }
    }

    /// A promise that `end` ends, whose file `stream` is read as it is written: the stream is told
    /// the file is whole when the promise is kept, and that it is not when it is not.
    pub fn streamed(stream: Arc<Stream>, end: impl FnOnce(Ending) + Send + 'static) -> Self {
        Self {
            end: Some(Box::new(end)),
            stream: Some(stream),
        }
    }

    /// Ends the promise as `ending` says.
    pub fn end(mut self, ending: Ending) {
        self.say(ending);
    }

    fn say(&mut self, ending: Ending) {
        if let Some(stream) = self.stream.take() {
            if ending == Ending::Done {
                stream.finish();
            } else {
                stream.fail();
            }
        }
        if let Some(end) = self.end.take() {
            end(ending);
        }
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        if self.end.is_some() {
            self.say(Ending::Cancelled);
        }
    }
}

/// Where a place stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The file is wanted and not there yet.
    Waiting,
    /// The part has been given the place's name: the promise is kept.
    Named,
    /// The place ended without a file: given up, failed or cancelled.
    Over,
}

#[derive(Debug)]
struct State {
    phase: Phase,
    /// How many writes and fetches the program has begun for the place.
    touches: u64,
}

/// Why a part was not given its place's name.
#[derive(Debug)]
pub(super) enum Naming {
    /// The disk would not (no room, no right, no name left: `AlreadyExists` is every one of the
    /// names tried being taken).
    Io(io::Error),
    /// The file is not as long as the view said it would be.
    Size,
    /// The place is no longer wanted: it was given up or has ended otherwise.
    Over,
}

/// One place an application asked for: the length the file must have, how far it has come and the
/// promise to keep.
pub(super) struct Landing {
    /// The length the view said, which the file must have to be named.
    size: u64,
    state: Mutex<State>,
    settle: Mutex<Option<Settle>>,
    /// The stream of a file that is read as it is written, which the writes of the place tell.
    stream: Option<Arc<Stream>>,
}

impl Landing {
    pub(super) fn new(size: u64, settle: Settle) -> Arc<Self> {
        let stream = settle.stream.clone();
        Arc::new(Self {
            size,
            state: Mutex::new(State {
                phase: Phase::Waiting,
                touches: 0,
            }),
            settle: Mutex::new(Some(settle)),
            stream,
        })
    }

    /// The stream of the file, where it is read as it is written.
    pub(super) fn stream(&self) -> Option<&Arc<Stream>> {
        self.stream.as_ref()
    }

    /// The length the file must have.
    pub(super) fn size(&self) -> u64 {
        self.size
    }

    /// The program writes something for the place (a write, or a fetch that is to begin): `true`
    /// where the place is still wanted. What the program sends after the place is over is
    /// refused.
    pub(super) fn begin(&self) -> bool {
        let mut state = lock(&self.state);
        if state.phase != Phase::Waiting {
            return false;
        }
        state.touches += 1;
        true
    }

    /// How many writes and fetches the program has begun for the place, while it is waited for;
    /// `None` once it is over or named.
    pub(super) fn touches(&self) -> Option<u64> {
        let state = lock(&self.state);
        (state.phase == Phase::Waiting).then_some(state.touches)
    }

    /// The place is over without a file, with `ending`: `false` where it was over already or the
    /// part has its name (it is too late to give it up: the promise is kept).
    pub(super) fn close(&self, ending: Ending) -> bool {
        {
            let mut state = lock(&self.state);
            if state.phase != Phase::Waiting {
                return false;
            }
            state.phase = Phase::Over;
        }
        self.say(ending);
        true
    }

    /// Whether the place is over without a file.
    #[cfg(test)]
    pub(super) fn is_over(&self) -> bool {
        lock(&self.state).phase == Phase::Over
    }

    pub(super) fn say(&self, ending: Ending) {
        // The promise is called with no lock held: what it does is the system's.
        let settle = lock(&self.settle).take();
        if let Some(settle) = settle {
            settle.end(ending);
        }
    }

    /// Gives `part` the name `target` or the next free one ([`keep_next_free`]), and says the
    /// name it has: only while the place is wanted, only if the file has the length the view said,
    /// and never over a file that is there. The decision and the naming are one step under the
    /// state's lock, so that [`Self::close`] is before it or after it; the names tried are a
    /// handful of steps in the file system, with nothing else waited for.
    fn name(&self, mut part: Part, target: &Path) -> Result<PathBuf, Naming> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Waiting {
            return Err(Naming::Over);
        }
        if part.length != self.size {
            return Err(Naming::Size);
        }
        let landed = keep_next_free(&mut part, target, MOST_NAMES).map_err(Naming::Io)?;
        state.phase = Phase::Named;
        Ok(landed)
    }

    /// Does `name`, which gives the thing the place promised its name, only while the place is
    /// wanted, and under the state's lock, so that [`Self::close`] is before it or after it; the
    /// place is named when it succeeds. What a folder is given its name by (the file system's
    /// exclusive rename of its tree) is the one step.
    pub(super) fn name_with<R>(&self, name: impl FnOnce() -> io::Result<R>) -> Result<R, Naming> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Waiting {
            return Err(Naming::Over);
        }
        let named = name().map_err(Naming::Io)?;
        state.phase = Phase::Named;
        Ok(named)
    }

    /// Does `act` only while the place is wanted, under the state's lock, as [`Self::name_with`]
    /// does: `None` where the place is over or named. A file of a folder is given its name this
    /// way, so that the folder that is given up or named never has a file land in it after.
    pub(super) fn while_waiting<R>(&self, act: impl FnOnce() -> R) -> Option<R> {
        let state = lock(&self.state);
        (state.phase == Phase::Waiting).then(act)
    }
}

/// How many names are tried for one file: the place's own and the numbered ones after it.
pub(super) const MOST_NAMES: usize = 1000;

/// Gives `part` the name `target` or, where something is there, the next free one in Finder's form
/// (`name 2.ext`, `name 3.ext`: [`keep_both_names`], the numbering a download is given too). Each
/// name is tried as the one step that fails where it is taken, with no look beforehand, so that a
/// name another process takes meanwhile is gone on from, and never replaced. Only a name taken goes
/// on to the next: any other failure is the file's. Where none of the first `most` is free the
/// error says the name is taken.
fn keep_next_free(part: &mut Part, target: &Path, most: usize) -> io::Result<PathBuf> {
    let mut taken = io::Error::from(io::ErrorKind::AlreadyExists);
    for name in keep_both_names(target, false).take(most) {
        match part.keep_new(&name) {
            Ok(()) => return Ok(name),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = error,
            Err(error) => return Err(error),
        }
    }
    Err(taken)
}

/// What a handle that names a place to write to leads to: where the file goes and, for the place
/// an application asked for, what its promise is.
#[derive(Clone)]
pub(super) struct Place {
    pub(super) target: std::path::PathBuf,
    /// The place an application asked for of a drag out of a view; none for one the person chose
    /// in the Save panel.
    pub(super) landing: Option<Arc<Landing>>,
    /// The place of a file of a folder the application asked for (§8.12): the folder it goes in
    /// and where in it. It has **no landing of its own**: the promise is the folder's, which the
    /// file may touch and ask whether it is still wanted, and never end.
    pub(super) child: Option<Child>,
}

/// Where a file of a folder goes: the folder, the folders on the way to it and the name it asks for.
#[derive(Clone)]
pub(super) struct Child {
    pub(super) folder: Arc<Folder>,
    pub(super) parent: Vec<String>,
    pub(super) name: String,
    /// The stream of the file where the folder is read as it is built (another pane's program reads
    /// it as this one's writes it).
    pub(super) stream: Option<Arc<Stream>>,
}

impl Place {
    /// A place the person chose in the Save panel: the person has said it may be replaced.
    pub(super) fn chosen(target: std::path::PathBuf) -> Self {
        Self {
            target,
            landing: None,
            child: None,
        }
    }

    /// The place of the file `name` of the folders `parent` of `folder`.
    pub(super) fn of_folder(
        folder: Arc<Folder>,
        parent: Vec<String>,
        name: String,
        stream: Option<Arc<Stream>>,
    ) -> Self {
        Self {
            target: std::path::PathBuf::new(),
            landing: None,
            child: Some(Child {
                folder,
                parent,
                name,
                stream,
            }),
        }
    }

    /// The stream of the file, where it is read as it is written: the promise's, or the folder's for
    /// a file of one that is read as it is built.
    pub(super) fn stream(&self) -> Option<&Arc<Stream>> {
        self.landing
            .as_ref()
            .and_then(|landing| landing.stream())
            .or_else(|| self.child.as_ref().and_then(|child| child.stream.as_ref()))
    }

    /// The place an application asked for, which promises the file when it is named.
    pub(super) fn asked(target: std::path::PathBuf, landing: Arc<Landing>) -> Self {
        Self {
            target,
            landing: Some(landing),
            child: None,
        }
    }

    /// Gives `part` its place's name and marks the file: a place the person chose is replaced
    /// as it always was, one an application asked for is named once ([`Landing`], under the next
    /// free name where a file is at its own) and its promise is kept when the name is there. What is not named ends the promise, with what the person
    /// can read.
    pub(super) fn keep(&self, part: Part, quarantine: &Quarantine) -> Result<(), Naming> {
        // A file of a folder is named by the folder, in the folder, when it lands: never by a path
        // (and never a place the person chose, which is replaced).
        if let Some(child) = &self.child {
            return child.folder.land(
                part,
                &child.parent,
                &child.name,
                child.stream.as_ref(),
                quarantine,
            );
        }
        let Some(landing) = &self.landing else {
            part.keep(&self.target).map_err(Naming::Io)?;
            quarantine(&self.target);
            return Ok(());
        };
        // The file is made durable before the place is looked at under its lock, which a big file takes a while to be.
        // A file that is read as it is written is bateri's own and kept only until it is read: it is not made
        // durable, and the reader that waits for its end does not wait for the disk.
        let synced = if landing.stream().is_some() {
            Ok(())
        } else {
            part.sync()
        };
        let named = match synced {
            Ok(()) => landing.name(part, &self.target),
            Err(error) => Err(Naming::Io(error)),
        };
        match named {
            Ok(landed) => {
                quarantine(&landed);
                landing.say(Ending::Done);
                Ok(())
            }
            Err(error) => {
                if let Some(reason) = self.reason(&error) {
                    landing.close(Ending::Failed(reason));
                }
                Err(error)
            }
        }
    }

    /// What the person reads when the file was not named.
    fn reason(&self, error: &Naming) -> Option<String> {
        match error {
            Naming::Over => None,
            Naming::Size => Some("The file is not as long as it was said to be.".to_owned()),
            Naming::Io(error) => Some(match error.kind() {
                io::ErrorKind::AlreadyExists => format!(
                    "A file called {} is already there.",
                    self.target
                        .file_name()
                        .map(|name| name.to_string_lossy())
                        .unwrap_or_default()
                ),
                _ => no_file_text(error),
            }),
        }
    }
}

/// What the person reads of a disk that would not take the file.
pub(super) fn no_file_text(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => "The disk is full on this Mac.".to_owned(),
        _ => "The file could not be written.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::sync::mpsc;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "bateri-view-places-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("a directory");
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn landing(size: u64) -> (Arc<Landing>, mpsc::Receiver<Ending>) {
        let (sender, receiver) = mpsc::channel();
        let settle = Settle::new(move |ending| {
            let _ = sender.send(ending);
        });
        (Landing::new(size, settle), receiver)
    }

    /// A part of `bytes` beside `target`.
    fn part(target: &Path, bytes: &[u8]) -> Part {
        let mut part = Part::create(target, &"e".repeat(32)).expect("a part");
        part.file.write_all(bytes).expect("bytes");
        part.length = bytes.len() as u64;
        part
    }

    /// The step the decision and the naming are: given up before it, the part is not named; named
    /// before it, the place cannot be given up. Never both.
    #[test]
    fn a_place_given_up_is_never_named_and_one_that_is_named_cannot_be_given_up() {
        let dir = Dir::new("order");
        let target = dir.0.join("a.txt");
        let (given_up, ending) = landing(3);
        assert!(given_up.close(Ending::Cancelled));
        assert!(matches!(
            given_up.name(part(&target, b"abc"), &target),
            Err(Naming::Over)
        ));
        assert!(!target.exists(), "a place that was given up is not named");
        assert_eq!(ending.try_recv(), Ok(Ending::Cancelled));
        assert!(!given_up.begin(), "and takes nothing more");

        let (named, ending) = landing(3);
        assert!(named.name(part(&target, b"abc"), &target).is_ok());
        assert_eq!(fs::read(&target).expect("the file"), b"abc");
        assert!(!named.close(Ending::Cancelled), "kept: too late to give up");
        assert!(
            ending.try_recv().is_err(),
            "nothing ended it yet: the caller says Done"
        );
        named.say(Ending::Done);
        assert_eq!(ending.try_recv(), Ok(Ending::Done));
    }

    /// Where the part is not as long as the view said it would be, nothing is named, and no part
    /// is left.
    #[test]
    fn a_part_that_is_not_the_length_said_is_not_named() {
        let dir = Dir::new("refused");
        let target = dir.0.join("a.txt");
        let (short, _ending) = landing(5);
        assert!(matches!(
            short.name(part(&target, b"abc"), &target),
            Err(Naming::Size)
        ));
        assert!(!target.exists());
        assert_eq!(
            fs::read_dir(&dir.0).expect("a folder").count(),
            0,
            "no part is left"
        );
    }

    /// A name that is taken is never replaced: the file is given the next free one, in Finder's form
    /// (`a 2.txt`, `a 3.txt`), each tried as the one step that fails where the name is taken, and
    /// what is there stays what it was.
    #[test]
    fn a_name_that_is_taken_is_given_the_next_free_one_and_what_is_there_stays() {
        let dir = Dir::new("taken");
        let target = dir.0.join("a.txt");
        fs::write(&target, b"theirs").expect("a file");
        fs::write(dir.0.join("a 2.txt"), b"theirs too").expect("a file");
        let (taken, _ending) = landing(3);
        let landed = taken
            .name(part(&target, b"abc"), &target)
            .expect("the next free name");
        assert_eq!(landed, dir.0.join("a 3.txt"));
        assert_eq!(fs::read(&landed).expect("the file"), b"abc");
        assert_eq!(fs::read(&target).expect("the file"), b"theirs");
        assert_eq!(
            fs::read(dir.0.join("a 2.txt")).expect("the file"),
            b"theirs too"
        );
        assert!(
            !taken.is_over(),
            "the place is over when the one who named it says so (`Place::keep`)"
        );
        assert_eq!(
            fs::read_dir(&dir.0).expect("a folder").count(),
            3,
            "no part is left"
        );
        // A name that is free is the one given, and one with no extension is numbered at its end.
        let (free, _ending) = landing(3);
        let own = dir.0.join("b");
        assert_eq!(free.name(part(&own, b"abc"), &own).expect("a name"), own);
        let (again, _ending) = landing(3);
        assert_eq!(
            again.name(part(&own, b"xyz"), &own).expect("a name"),
            dir.0.join("b 2")
        );
    }

    /// The names tried are not without end: where none of the first `most` is free the file is not
    /// named, the error says the name is taken, and no part is left.
    #[test]
    fn the_names_tried_have_an_end() {
        let dir = Dir::new("most");
        let target = dir.0.join("a.txt");
        for name in ["a.txt", "a 2.txt", "a 3.txt"] {
            fs::write(dir.0.join(name), name).expect("a file");
        }
        let mut kept = part(&target, b"abc");
        match keep_next_free(&mut kept, &target, 3) {
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
            other => panic!("{other:?}"),
        }
        assert!(!dir.0.join("a 4.txt").exists(), "no more than `most`");
        drop(kept);
        assert_eq!(fs::read_dir(&dir.0).expect("a folder").count(), 3);
        let mut kept = part(&target, b"abc");
        assert_eq!(
            keep_next_free(&mut kept, &target, 4).expect("the fourth"),
            dir.0.join("a 4.txt")
        );
    }

    /// A file system that has no exclusive rename is given the hard link's: the name that is
    /// taken is not replaced there either.
    #[test]
    fn the_name_that_is_taken_is_never_replaced_by_the_fallback_either() {
        use super::super::files::{link_rename, rename_new_through};
        let dir = Dir::new("link");
        let (from, to) = (dir.0.join("from"), dir.0.join("to"));
        fs::write(&from, b"new").expect("a file");
        fs::write(&to, b"old").expect("a file");
        assert!(rename_new_through(&from, &to, &[link_rename]).is_err());
        assert_eq!(fs::read(&to).expect("the file"), b"old");
        fs::remove_file(&to).expect("removed");
        rename_new_through(&from, &to, &[link_rename]).expect("a free name");
        assert_eq!(fs::read(&to).expect("the file"), b"new");
        assert!(!from.exists());
    }

    /// A disk that has neither (FAT, exFAT and some shares do not link) is given a name by reserving
    /// it with a file of its own, which fails where the name is taken.
    #[test]
    fn a_disk_with_no_exclusive_rename_and_no_link_names_the_file_by_reserving_the_name() {
        use super::super::files::rename_new_through;
        fn unsupported(_: &Path, _: &Path) -> io::Result<bool> {
            Ok(false)
        }
        let dir = Dir::new("reserve");
        let (from, to) = (dir.0.join("from"), dir.0.join("to"));
        fs::write(&from, b"new").expect("a file");
        fs::write(&to, b"old").expect("a file");
        let taken = rename_new_through(&from, &to, &[unsupported, unsupported])
            .expect_err("a name that is taken");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).expect("the file"), b"old");
        assert!(from.exists(), "the part is the caller's to throw away");
        fs::remove_file(&to).expect("removed");
        rename_new_through(&from, &to, &[unsupported, unsupported]).expect("a free name");
        assert_eq!(fs::read(&to).expect("the file"), b"new");
        assert!(!from.exists());
    }
}
