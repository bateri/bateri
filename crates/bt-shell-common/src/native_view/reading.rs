//! The folders the person gave the view (specification §8.14): the program lists one a page at a
//! time and opens the files of it, by handles, and this reads the disk for it.
//!
//! The folder is kept as the place the person gave and as what was there then (its device and
//! inode): where it is not that any more, a listing and an opening say `gone`. It is walked by
//! descriptors, one part at a time, and a link is **listed and never followed**: no part of a path
//! the program says is looked up by a joined path that the system would follow, so a link put in a
//! folder cannot take the program anywhere the person did not give it. The walk is resumable, a
//! stack of the folders open on the way, so that a page is as many entries as fit and the next page
//! goes on from there; nothing of the folder's tree is held but that stack.

use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bt_core::pencere::{FolderPage, Left, Listed, ReadError};

use super::files::{GivenFile, lock};
use super::folders::{c_name, kind_at, open_dir_at};

/// The most bytes of a name the rule of a path takes (specification §8.12).
const MAX_PART: usize = 255;

/// The most bytes of a path (§8.12) and of the target of a link.
const MAX_PATH: usize = 1024;
const MAX_TARGET: usize = 4096;

/// The most entries a page has, whatever the budget: a page the program reads is a page the person
/// waits for.
pub(super) const MOST_ENTRIES: usize = 4000;

/// The most that is said of what was left out (§8.14), and how deep the walk goes before it takes a
/// folder for one it will not enter: a descriptor stays open for each level.
pub(super) const MOST_LEFT: usize = 1000;
const MOST_DEPTH: usize = 100;

/// A folder the person gave.
pub(super) struct GivenDir {
    path: PathBuf,
    /// What it was when the person gave it: device and inode.
    identity: (u64, u64),
    walk: Mutex<Option<Walk>>,
}

/// How far the listing of a folder has come.
struct Walk {
    /// The folders open on the way, the innermost last.
    stack: Vec<Frame>,
    /// What did not come, said with the last page.
    left: Vec<Left>,
}

struct Frame {
    dir: OwnedFd,
    /// The path of the folder inside the one given, with a `/` at its end; empty for it.
    prefix: String,
    names: Vec<Vec<u8>>,
    next: usize,
}

impl GivenDir {
    /// The folder at `path` as it is now.
    ///
    /// # Errors
    ///
    /// It cannot be looked at, or is not a folder.
    pub(super) fn of(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        if !meta.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a folder"));
        }
        Ok(Self {
            path: path.to_owned(),
            identity: (meta.dev(), meta.ino()),
            walk: Mutex::new(None),
        })
    }

    /// The folder, open, if it is the one that was given.
    fn root(&self) -> Result<OwnedFd, ReadError> {
        let path = c_name_of(self.path.as_os_str()).map_err(|_| ReadError::Io)?;
        // SAFETY: a NUL-terminated path that lives through the call.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(read_error(&io::Error::last_os_error()));
        }
        // SAFETY: a descriptor the system just gave, which nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let meta = fs::File::from(fd.try_clone().map_err(|_| ReadError::Io)?)
            .metadata()
            .map_err(|error| read_error(&error))?;
        if (meta.dev(), meta.ino()) != self.identity {
            return Err(ReadError::Gone);
        }
        Ok(fd)
    }

    /// The next page of the entries, at most `budget` bytes of what the session writes of it.
    pub(super) fn list(&self, budget: usize) -> Result<FolderPage, ReadError> {
        let mut slot = lock(&self.walk);
        if slot.is_none() {
            let root = self.root()?;
            let names = read_names(&root).map_err(|error| read_error(&error))?;
            *slot = Some(Walk {
                stack: vec![Frame {
                    dir: root,
                    prefix: String::new(),
                    names,
                    next: 0,
                }],
                left: Vec::new(),
            });
        }
        let Some(walk) = slot.as_mut() else {
            return Err(ReadError::Io);
        };
        // What is said of left-out entries is kept a quarter of the page to itself.
        let room = budget.saturating_sub(budget / 4);
        let mut entries = Vec::new();
        let mut used = 0;
        let mut end = false;
        loop {
            if used >= room || entries.len() >= MOST_ENTRIES {
                break;
            }
            let Some(frame) = walk.stack.last_mut() else {
                end = true;
                break;
            };
            let Some(raw) = frame.names.get(frame.next).cloned() else {
                walk.stack.pop();
                continue;
            };
            frame.next += 1;
            let prefix = frame.prefix.clone();
            let at = frame.dir.as_raw_fd();
            let shown = format!("{prefix}{}", String::from_utf8_lossy(&raw));
            let Some(name) = sound_part(&raw) else {
                leave(&mut walk.left, shown, "name");
                continue;
            };
            let path = format!("{prefix}{name}");
            if path.len() > MAX_PATH {
                leave(&mut walk.left, shown, "name");
                continue;
            }
            let Ok(cname) = CString::new(raw) else {
                leave(&mut walk.left, shown, "name");
                continue;
            };
            match kind_at(at, &cname) {
                Err(_) => leave(&mut walk.left, path, "unreadable"),
                Ok(libc::S_IFLNK) => match target_at(at, &cname) {
                    Some(target) => {
                        used += cost(&path) + cost(&target);
                        entries.push(Listed {
                            path,
                            kind: "link".to_owned(),
                            size: None,
                            target: Some(target),
                        });
                    }
                    None => leave(&mut walk.left, path, "name"),
                },
                Ok(libc::S_IFDIR) => {
                    if walk.stack.len() >= MOST_DEPTH {
                        leave(&mut walk.left, path, "unreadable");
                        continue;
                    }
                    let opened = open_dir_at(at, &cname).and_then(|dir| {
                        let names = read_names(&dir)?;
                        Ok((dir, names))
                    });
                    match opened {
                        Ok((dir, names)) => {
                            used += cost(&path);
                            entries.push(Listed {
                                path: path.clone(),
                                kind: "folder".to_owned(),
                                size: None,
                                target: None,
                            });
                            walk.stack.push(Frame {
                                dir,
                                prefix: format!("{path}/"),
                                names,
                                next: 0,
                            });
                        }
                        Err(_) => leave(&mut walk.left, path, "unreadable"),
                    }
                }
                Ok(libc::S_IFREG) => match file_at(at, &cname) {
                    Ok(meta) => {
                        used += cost(&path);
                        entries.push(Listed {
                            path,
                            kind: "file".to_owned(),
                            size: Some(meta.len()),
                            target: None,
                        });
                    }
                    Err(_) => leave(&mut walk.left, path, "unreadable"),
                },
                Ok(_) => leave(&mut walk.left, path, "special"),
            }
        }
        let left = if end {
            let mut left = std::mem::take(&mut walk.left);
            let mut total = 0;
            left.retain(|each| {
                total += cost(&each.path) + each.reason.len();
                total <= budget / 4
            });
            left.truncate(MOST_LEFT);
            left
        } else {
            Vec::new()
        };
        Ok(FolderPage { entries, end, left })
    }

    /// The file at `parts` of the folder, open and looked at, without following a link: what it is
    /// to be read by (`path` joined from the folder as it was given, and its length and time).
    pub(super) fn open(&self, parts: &[String]) -> Result<GivenFile, ReadError> {
        let mut at = self.root()?;
        let mut path = self.path.clone();
        let Some((last, folders)) = parts.split_last() else {
            return Err(ReadError::Gone);
        };
        // The session refuses such parts first, and this is not the only thing that stands in the
        // way: a `..` is a folder above the one given, which no part of a path may lead to.
        if parts
            .iter()
            .any(|part| sound_part(part.as_bytes()).is_none())
        {
            return Err(ReadError::Gone);
        }
        for part in folders {
            let name = c_name(part).map_err(|_| ReadError::Gone)?;
            at = match open_dir_at(at.as_raw_fd(), &name) {
                Ok(next) => next,
                Err(error) => {
                    return Err(match kind_at(at.as_raw_fd(), &name) {
                        Ok(libc::S_IFLNK) => ReadError::Link,
                        Ok(_) => ReadError::Gone,
                        Err(_) => read_error(&error),
                    });
                }
            };
            path.push(part);
        }
        let name = c_name(last).map_err(|_| ReadError::Gone)?;
        let meta = match file_at(at.as_raw_fd(), &name) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(match kind_at(at.as_raw_fd(), &name) {
                    Ok(libc::S_IFLNK) => ReadError::Link,
                    Ok(libc::S_IFREG) | Err(_) => read_error(&error),
                    Ok(_) => ReadError::Kind,
                });
            }
        };
        path.push(last);
        Ok(GivenFile {
            path,
            size: meta.len(),
            modified: meta.modified().ok(),
            identity: Some((meta.dev(), meta.ino())),
        })
    }
}

/// The file `name` of `at`, open for reading and looked at, a link not followed: what it is, or why
/// not a file that can be read.
fn file_at(at: std::os::fd::RawFd, name: &CStr) -> io::Result<fs::Metadata> {
    // SAFETY: an open descriptor and a NUL-terminated name that lives through the call.
    let fd = unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor the system just gave, which nothing else owns.
    let file = fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let meta = file.metadata()?;
    if meta.is_file() {
        Ok(meta)
    } else {
        Err(io::Error::from_raw_os_error(libc::EISDIR))
    }
}

/// What a failure to look at the folder or a file in it comes to for the program.
fn read_error(error: &io::Error) -> ReadError {
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => ReadError::Gone,
        Some(libc::ELOOP) => ReadError::Link,
        Some(libc::EISDIR) => ReadError::Kind,
        _ => ReadError::Io,
    }
}

/// A name the path rule takes (§8.12): at most 255 bytes of UTF-8 with no `/`, `\`, control
/// character, or one that makes a name look other than it is, and not `.`, `..` or empty.
fn sound_part(raw: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(raw).ok()?;
    let bad = |c: char| {
        c.is_control()
            || matches!(c, '/' | '\\' | '\u{2028}' | '\u{2029}' | '\u{feff}')
            || ('\u{202a}'..='\u{202e}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c)
    };
    (!name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= MAX_PART
        && !name.contains(bad))
    .then_some(name)
}

/// The target of the link `name` of `at`, as the link says it, if the rule takes it (§8.12: 1 to
/// 4096 bytes of UTF-8, no control character).
fn target_at(at: std::os::fd::RawFd, name: &CStr) -> Option<String> {
    let mut buffer = vec![0u8; MAX_TARGET + 1];
    // SAFETY: an open descriptor, a NUL-terminated name and a buffer of the length given.
    let length = unsafe {
        libc::readlinkat(
            at,
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<libc::c_char>(),
            buffer.len(),
        )
    };
    let length = usize::try_from(length)
        .ok()
        .filter(|length| (1..=MAX_TARGET).contains(length))?;
    buffer.truncate(length);
    let target = String::from_utf8(buffer).ok()?;
    (!target.chars().any(char::is_control)).then_some(target)
}

/// The names in the folder `dir`, but for `.` and `..`, in byte order.
fn read_names(dir: &OwnedFd) -> io::Result<Vec<Vec<u8>>> {
    let copy = dir.try_clone()?;
    // SAFETY: a descriptor of ours, which `fdopendir` takes over (and `closedir` closes).
    let stream = unsafe { libc::fdopendir(std::os::fd::IntoRawFd::into_raw_fd(copy)) };
    if stream.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: an open directory stream.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `readdir` gives an entry whose name is NUL-terminated, valid until the next call.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(name.to_vec());
        }
    }
    // SAFETY: an open directory stream, closed once.
    unsafe { libc::closedir(stream) };
    names.sort_unstable();
    Ok(names)
}

fn leave(left: &mut Vec<Left>, path: String, reason: &str) {
    // A folder that has too much left out says so no louder: what is past the most is not kept.
    if left.len() < MOST_LEFT * 4 {
        left.push(Left {
            path,
            reason: reason.to_owned(),
        });
    }
}

/// What an entry costs of a page, over-counted: its words and the field names around them.
pub(super) fn cost(text: &str) -> usize {
    96 + 2 * text.len()
}

fn c_name_of(name: &OsStr) -> Result<CString, std::ffi::NulError> {
    CString::new(name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A directory of the test's own, deleted at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "bateri-reading-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("a directory");
            Self(path)
        }

        fn put(&self, path: &str, bytes: &[u8]) {
            let at = self.0.join(path);
            if let Some(parent) = at.parent() {
                fs::create_dir_all(parent).expect("a parent");
            }
            fs::write(at, bytes).expect("a file");
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Every page of the folder, entries as `kind path`, and what was left.
    fn all(dir: &GivenDir, budget: usize) -> (Vec<String>, Vec<(String, String)>, usize) {
        let (mut entries, mut left, mut pages) = (Vec::new(), Vec::new(), 0);
        loop {
            let page = dir.list(budget).expect("a page");
            pages += 1;
            entries.extend(page.entries.iter().map(|each| {
                let size = each.size.map(|size| format!(" {size}")).unwrap_or_default();
                let target = each
                    .target
                    .as_ref()
                    .map(|target| format!(" -> {target}"))
                    .unwrap_or_default();
                format!("{} {}{size}{target}", each.kind, each.path)
            }));
            left.extend(
                page.left
                    .iter()
                    .map(|each| (each.path.clone(), each.reason.clone())),
            );
            if page.end {
                return (entries, left, pages);
            }
        }
    }

    /// The folder's tree is listed folder before what is in it, a file with its size, a link as the
    /// link says it and never entered.
    #[test]
    fn a_folder_is_listed_parent_before_child_and_a_link_is_listed_and_not_entered() {
        let dir = Dir::new("tree");
        dir.put("a.txt", b"hello");
        dir.put("sub/deep/b.txt", b"bb");
        dir.put("sub/c.txt", b"");
        let outside = Dir::new("outside");
        outside.put("secret.txt", b"secret");
        symlink(&outside.0, dir.0.join("sub/out")).expect("a link");
        symlink("a.txt", dir.0.join("alias")).expect("a link");
        let given = GivenDir::of(&dir.0).expect("a folder");
        let (entries, left, _) = all(&given, 1 << 19);
        assert_eq!(
            entries,
            [
                "file a.txt 5".to_owned(),
                "link alias -> a.txt".to_owned(),
                "folder sub".to_owned(),
                "file sub/c.txt 0".to_owned(),
                "folder sub/deep".to_owned(),
                "file sub/deep/b.txt 2".to_owned(),
                format!("link sub/out -> {}", outside.0.display()),
            ]
        );
        assert!(left.is_empty(), "{left:?}");
    }

    /// A page is as many entries as its budget holds and the next goes on from there, none twice.
    #[test]
    fn a_small_budget_makes_more_pages_and_none_of_them_repeats_an_entry() {
        let dir = Dir::new("pages");
        for index in 0..60 {
            dir.put(&format!("f/{index:03}.txt"), b"x");
        }
        let given = GivenDir::of(&dir.0).expect("a folder");
        let (entries, _, pages) = all(&given, 2000);
        assert!(pages > 3, "{pages}");
        assert_eq!(entries.len(), 61);
        let mut sorted = entries.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 61);
        assert_eq!(entries[0], "folder f");
    }

    /// What is neither file, folder nor link, a name the path rule refuses and a file that cannot be
    /// read are said to be left, with why, and the rest comes.
    #[test]
    fn what_cannot_be_given_is_left_with_a_reason_and_the_rest_comes() {
        let dir = Dir::new("left");
        dir.put("good.txt", b"g");
        dir.put("locked.txt", b"l");
        fs::set_permissions(
            dir.0.join("locked.txt"),
            std::os::unix::fs::PermissionsExt::from_mode(0o000),
        )
        .expect("permissions");
        let fifo = CString::new(dir.0.join("pipe").as_os_str().as_bytes()).expect("a name");
        // SAFETY: a NUL-terminated path that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        dir.put("tab\tname.txt", b"t");
        dir.put("bad\u{202e}name.txt", b"r");
        let given = GivenDir::of(&dir.0).expect("a folder");
        let (entries, mut left, _) = all(&given, 1 << 19);
        assert_eq!(entries, ["file good.txt 1".to_owned()]);
        left.sort();
        let reasons: Vec<(&str, &str)> = left
            .iter()
            .map(|(path, reason)| (path.as_str(), reason.as_str()))
            .collect();
        assert!(reasons.contains(&("pipe", "special")), "{reasons:?}");
        assert!(
            reasons.contains(&("locked.txt", "unreadable")),
            "{reasons:?}"
        );
        assert_eq!(
            reasons
                .iter()
                .filter(|(_, reason)| *reason == "name")
                .count(),
            2,
            "{reasons:?}"
        );
        fs::set_permissions(
            dir.0.join("locked.txt"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("permissions");
    }

    /// A folder that is another when it is first listed is gone, and one that is not there.
    #[test]
    fn a_folder_that_is_replaced_or_removed_is_gone() {
        let dir = Dir::new("gone");
        dir.put("x/a.txt", b"a");
        let given = GivenDir::of(&dir.0.join("x")).expect("a folder");
        fs::rename(dir.0.join("x"), dir.0.join("y")).expect("moved");
        fs::create_dir(dir.0.join("x")).expect("another");
        assert_eq!(given.list(1 << 19).err(), Some(ReadError::Gone));
        assert_eq!(
            given.open(&["a.txt".to_owned()]).err(),
            Some(ReadError::Gone)
        );
        fs::remove_dir_all(dir.0.join("x")).expect("removed");
        assert_eq!(given.list(1 << 19).err(), Some(ReadError::Gone));
    }

    /// The file that was opened is read by its path again: a folder of the path that is a link to
    /// another folder since, with a file of the same name, length and time, is not the file given.
    #[test]
    fn a_path_that_leads_to_another_file_since_is_not_the_file_that_was_opened() {
        let dir = Dir::new("swap");
        dir.put("sub/a.txt", b"abc");
        let outside = Dir::new("swap-outside");
        outside.put("a.txt", b"xyz");
        let given = GivenDir::of(&dir.0).expect("a folder");
        let opened = given
            .open(&["sub".to_owned(), "a.txt".to_owned()])
            .expect("the file");
        let meta_of = |path: &Path| fs::File::open(path).and_then(|file| file.metadata());
        assert!(opened.is_as_given(&meta_of(&opened.path).expect("the file as it is")));
        // The same length and the same time, in another folder the folder is then made a link to.
        let modified = fs::metadata(&opened.path)
            .and_then(|meta| meta.modified())
            .expect("a time");
        fs::File::options()
            .write(true)
            .open(outside.0.join("a.txt"))
            .and_then(|file| file.set_modified(modified))
            .expect("the time");
        fs::remove_dir_all(dir.0.join("sub")).expect("removed");
        symlink(&outside.0, dir.0.join("sub")).expect("a link");
        let now = meta_of(&opened.path).expect("what the path leads to");
        assert_eq!(now.len(), opened.size);
        assert_eq!(now.modified().ok(), opened.modified);
        assert!(
            !opened.is_as_given(&now),
            "it is another file, whatever its length and time"
        );
    }

    /// A file is opened by its parts without a link followed: a link, or one among the parts, is
    /// `link`, a folder is `kind`, what is not there is `gone`.
    #[test]
    fn an_opening_follows_no_link_and_says_why_it_refused() {
        let dir = Dir::new("open");
        dir.put("sub/a.txt", b"abc");
        let outside = Dir::new("open-outside");
        outside.put("secret.txt", b"secret");
        symlink(outside.0.join("secret.txt"), dir.0.join("sub/leak.txt")).expect("a link");
        symlink(&outside.0, dir.0.join("door")).expect("a link");
        let given = GivenDir::of(&dir.0).expect("a folder");
        let parts = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
        let opened = given.open(&parts("sub/a.txt")).expect("the file");
        assert_eq!(opened.size, 3);
        assert_eq!(opened.path, dir.0.join("sub").join("a.txt"));
        assert_eq!(
            given.open(&parts("sub/leak.txt")).err(),
            Some(ReadError::Link)
        );
        assert_eq!(
            given.open(&parts("door/secret.txt")).err(),
            Some(ReadError::Link)
        );
        assert_eq!(given.open(&parts("sub")).err(), Some(ReadError::Kind));
        assert_eq!(
            given.open(&parts("sub/none.txt")).err(),
            Some(ReadError::Gone)
        );
        assert_eq!(
            given.open(&parts("none/a.txt")).err(),
            Some(ReadError::Gone)
        );
        assert_eq!(given.open(&[]).err(), Some(ReadError::Gone));
        assert_eq!(
            given.open(&parts("sub/../sub/a.txt")).err(),
            Some(ReadError::Gone)
        );
    }

    /// What is said of what was left is bounded by the page, so that no page the host would refuse
    /// goes out.
    #[test]
    fn what_is_left_never_makes_a_page_larger_than_its_budget() {
        let dir = Dir::new("budget");
        for index in 0..400 {
            dir.put(&format!("n{index:03}\tx"), b"x");
        }
        let given = GivenDir::of(&dir.0).expect("a folder");
        let page = given.list(4096).expect("a page");
        assert!(page.end);
        let said: usize = page
            .left
            .iter()
            .map(|each| cost(&each.path) + each.reason.len())
            .sum();
        assert!(said <= 4096 / 4, "{said}");
        assert!(!page.left.is_empty());
    }
}
