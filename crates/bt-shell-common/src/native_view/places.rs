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
//! beside the place ([`super::files`]), and the part is given the place's name only if the place
//! is still wanted, the file is as long as the view said it would be, and nothing is at the
//! place's name: a file that is there is not replaced (the person chose nothing here, an
//! application did, and the person never saw this name). The decision and the naming are one step
//! under one lock ([`Landing`]), so that **a terminal that has given a place up never names its
//! part, and one that has named it has kept its promise and cannot give the place up**.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::files::{Part, Quarantine, lock};

/// How the promise of an application that asked for a file ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The file is there, under the name the application was given.
    Done,
    /// The file will not be: the reason, in words the person can read.
    Failed(String),
    /// Nobody wants it any more (the pane closed, the view ended, the program stopped).
    Cancelled,
}

/// The end of an application's promise, which is called **exactly once**: by [`Settle::end`] or,
/// where it is dropped without having said, with [`Ending::Cancelled`].
pub struct Settle(Option<Box<dyn FnOnce(Ending) + Send>>);

impl Settle {
    /// A promise that `end` ends.
    pub fn new(end: impl FnOnce(Ending) + Send + 'static) -> Self {
        Self(Some(Box::new(end)))
    }

    /// Ends the promise as `ending` says.
    pub fn end(mut self, ending: Ending) {
        if let Some(end) = self.0.take() {
            end(ending);
        }
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        if let Some(end) = self.0.take() {
            end(Ending::Cancelled);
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
    /// The disk would not (no room, a file is there already, no right).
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
}

impl Landing {
    pub(super) fn new(size: u64, settle: Settle) -> Arc<Self> {
        Arc::new(Self {
            size,
            state: Mutex::new(State {
                phase: Phase::Waiting,
                touches: 0,
            }),
            settle: Mutex::new(Some(settle)),
        })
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

    fn say(&self, ending: Ending) {
        // The promise is called with no lock held: what it does is the system's.
        let settle = lock(&self.settle).take();
        if let Some(settle) = settle {
            settle.end(ending);
        }
    }

    /// Gives `part` the name `target`: only while the place is wanted, only if the file has the
    /// length the view said, and never over a file that is there. The decision and the naming are
    /// one step under the state's lock, so that [`Self::close`] is before it or after it.
    fn name(&self, part: Part, target: &Path) -> Result<(), Naming> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Waiting {
            return Err(Naming::Over);
        }
        if part.length != self.size {
            return Err(Naming::Size);
        }
        part.keep_new(target).map_err(Naming::Io)?;
        state.phase = Phase::Named;
        Ok(())
    }
}

/// What a handle that names a place to write to leads to: where the file goes and, for the place
/// an application asked for, what its promise is.
#[derive(Clone)]
pub(super) struct Place {
    pub(super) target: std::path::PathBuf,
    /// The place an application asked for of a drag out of a view; none for one the person chose
    /// in the Save panel.
    pub(super) landing: Option<Arc<Landing>>,
}

impl Place {
    /// A place the person chose in the Save panel: the person has said it may be replaced.
    pub(super) fn chosen(target: std::path::PathBuf) -> Self {
        Self {
            target,
            landing: None,
        }
    }

    /// The place an application asked for, which promises the file when it is named.
    pub(super) fn asked(target: std::path::PathBuf, landing: Arc<Landing>) -> Self {
        Self {
            target,
            landing: Some(landing),
        }
    }

    /// Gives `part` its place's name and marks the file: a place the person chose is replaced
    /// as it always was, one an application asked for is named once ([`Landing`]) and its promise
    /// is kept when the name is there. What is not named ends the promise, with what the person
    /// can read.
    pub(super) fn keep(&self, part: Part, quarantine: &Quarantine) -> Result<(), Naming> {
        let Some(landing) = &self.landing else {
            part.keep(&self.target).map_err(Naming::Io)?;
            quarantine(&self.target);
            return Ok(());
        };
        // The file is made durable before the place is looked at under its lock, which a big file takes a while to be.
        let named = match part.sync() {
            Ok(()) => landing.name(part, &self.target),
            Err(error) => Err(Naming::Io(error)),
        };
        match named {
            Ok(()) => {
                quarantine(&self.target);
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
    use std::path::PathBuf;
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

    /// Where the part is not as long as the view said it would be, nothing is named, and a
    /// file already at the name stays what it was.
    #[test]
    fn a_part_that_is_not_the_length_said_or_a_name_that_is_taken_is_not_named() {
        let dir = Dir::new("refused");
        let target = dir.0.join("a.txt");
        let (short, _ending) = landing(5);
        assert!(matches!(
            short.name(part(&target, b"abc"), &target),
            Err(Naming::Size)
        ));
        assert!(!target.exists());
        fs::write(&target, b"theirs").expect("a file");
        let (taken, _ending) = landing(3);
        match taken.name(part(&target, b"abc"), &target) {
            Err(Naming::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read(&target).expect("the file"), b"theirs");
        assert!(
            !taken.is_over(),
            "the place is over when the one who named it says so (`Place::keep`)"
        );
        assert_eq!(
            fs::read_dir(&dir.0).expect("a folder").count(),
            1,
            "no part is left"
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
