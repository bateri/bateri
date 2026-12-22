//! Downloading a remote item to this Mac: `upload`'s mirror. The
//! remote side `tar c`s one item to its standard output
//! ([`crate::remote_files::download_script`]), the bytes pass through us
//! ([`crate::upload`]'s `TarWatcher`, so progress is exact) and a local
//! `/usr/bin/tar x` unpacks them.
//!
//! **Nothing half-written ever takes the item's name.** The archive unpacks into a
//! hidden temporary folder next to the destination (same folder, same volume) and
//! only the finished item is moved out with one `rename`; cancel, failure and a full
//! disk delete the temporary folder. Only the expected item leaves it, and only
//! as a file or a folder ([`land`]) — anything else a hostile archive carries is
//! deleted with the folder (local tar already refuses `..`, absolute paths and
//! extracting through a link). tar keeps the remote mtime.
//!
//! On a background thread, like the upload; the queue is `upload::Transfers`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use kablo_proto::v1::Exit;

use crate::kablo::remote::RemoteCommand;
use crate::kablo::served::Served;
use crate::remote_files::{download_script, split_remote};
use crate::ssh_route::Ask;
use crate::upload::{
    NO_DIRECTORY, OPEN_WAIT, Outcome, Shared, TICK, TarWatcher, collect_stderr, last_line,
    wait_untracked,
};

/// What happens when the landing name is taken (`download_conflict`):
/// keep both — the new item takes the next free `name 2` — or replace the old one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conflict {
    #[default]
    KeepBoth,
    Replace,
}

/// The temporary folders' counter: unique within this process, the pid makes it
/// unique across processes.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// The prefix of the hidden temporary folder an item unpacks into (such a folder is a
/// stream in flight).
pub const TEMP_PREFIX: &str = ".bateri-download-";

/// Downloads the remote absolute path `remote` to `landing`: `tar c` on the server,
/// `tar x` locally into a temporary folder next to `landing` (its folder is
/// created here, when the stream starts — nothing is made on disk before the
/// user confirmed), then `seal` (the
/// caller's last word on the finished item — the quarantine mark, while it is still
/// hidden) and one `rename` to `landing`, or by `conflict` to its next free name.
/// **On a background thread**; `tick` posts the progress report to the main queue (at
/// most once per [`TICK`]).
///
/// Returns the outcome and where the item landed (`Done` only).
pub fn transfer(
    served: &Served,
    remote: &str,
    landing: &Path,
    conflict: Conflict,
    shared: &Arc<Shared>,
    tick: impl Fn(),
    seal: impl FnOnce(&Path),
) -> (Outcome, Option<PathBuf>) {
    let (Some(script), Some((_, name))) = (download_script(remote), split_remote(remote)) else {
        return (
            Outcome::Failed(format!("{remote} can't be downloaded safely")),
            None,
        );
    };
    let Some(parent) = landing.parent().filter(|_| landing.file_name().is_some()) else {
        return (
            Outcome::Failed(format!("{} is not a file name", landing.display())),
            None,
        );
    };
    if let Err(error) = fs::create_dir_all(parent) {
        return (
            Outcome::Failed(format!("{} can't be written: {error}", parent.display())),
            None,
        );
    }
    let temp = match make_temp(parent) {
        Ok(temp) => temp,
        Err(error) => {
            return (
                Outcome::Failed(format!("{} can't be written: {error}", parent.display())),
                None,
            );
        }
    };
    let result = match stream(served, &script, &temp, shared, tick) {
        Outcome::Done => match land(&temp.join(name), landing, conflict, seal) {
            Ok(landed) => (Outcome::Done, Some(landed)),
            Err(reason) => (Outcome::Failed(reason), None),
        },
        outcome => (outcome, None),
    };
    let _ = fs::remove_dir_all(&temp);
    result
}

/// Creates the hidden temporary folder in `parent`; a name left behind by an earlier
/// process is skipped.
fn make_temp(parent: &Path) -> std::io::Result<PathBuf> {
    loop {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!("{TEMP_PREFIX}{}-{serial}", std::process::id()));
        match fs::create_dir(&temp) {
            Ok(()) => return Ok(temp),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// The stream: the remote `tar c`'s output through [`TarWatcher`] into the local
/// `tar x`. Cancel and disk full kill both processes ([`Shared`]).
fn stream(
    served: &Served,
    script: &str,
    temp: &Path,
    shared: &Arc<Shared>,
    tick: impl Fn(),
) -> Outcome {
    let local_tar = Command::new("/usr/bin/tar")
        .args(["-x", "-f", "-", "-C"])
        .arg(temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut local_tar = match local_tar {
        Ok(child) => child,
        Err(error) => return Outcome::Failed(format!("tar could not be started: {error}")),
    };
    let RemoteCommand {
        stdin,
        stdout,
        stderr,
        end,
    } = match served.sh(script, Ask::Never, OPEN_WAIT) {
        Ok(command) => command,
        Err(text) => {
            let _ = local_tar.kill();
            let _ = local_tar.wait();
            return Outcome::Failed(text);
        }
    };
    // The program on the server reads nothing.
    drop(stdin);
    shared.track(&[&local_tar]);
    shared.track_remote(&end);

    let remote_err = collect_stderr(Some(stderr), None, None);
    // The full disk is this Mac's: the local tar says so.
    let local_err = collect_stderr(local_tar.stderr.take(), Some(Arc::clone(shared)), None);
    let mut watcher = TarWatcher::default();
    let mut local_status = None;
    if let (mut source, Some(mut sink)) = (stdout, local_tar.stdin.take()) {
        let mut buffer = vec![0; 64 * 1024];
        let mut last = Instant::now();
        loop {
            let read = match source.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            watcher.feed(&buffer[..read]);
            if sink.write_all(&buffer[..read]).is_err() {
                // The local tar stopped. It does when it has read the end of the archive, and
                // does not wait for padding that comes late: all of it is here, and how the
                // program on the server ends is still the answer. Stopped by anything else, that
                // program is not to go on for a reader that is gone.
                drop(sink);
                let status = wait_untracked(&mut local_tar, shared);
                let all_here = status.as_ref().is_ok_and(|status| status.success());
                local_status = Some(status);
                if !(all_here && only_padding_is_left(&mut source)) {
                    end.kill();
                }
                break;
            }
            shared.bytes.store(watcher.bytes, Ordering::Release);
            shared.files.store(watcher.files, Ordering::Release);
            if last.elapsed() >= TICK {
                last = Instant::now();
                tick();
            }
        }
        // Both ends close here: the local tar sees the end of the stream, and if it
        // stopped early the server's next write finds the stream closed instead of waiting
        // for a reader that is gone.
    }
    let remote_status = end.wait();
    let local_status = local_status.unwrap_or_else(|| wait_untracked(&mut local_tar, shared));
    let remote_err = remote_err.join().unwrap_or_default();
    let local_err = local_err.join().unwrap_or_default();

    if shared.disk_full.load(Ordering::Acquire) {
        return Outcome::DiskFull;
    }
    if shared.cancel.load(Ordering::Acquire) {
        return Outcome::Cancelled;
    }
    // The remote side is the cause when it says why; a silent remote failure after a
    // local one is the consequence (the broken pipe).
    let remote_failed = match &remote_status {
        Ok(Exit::Code(0)) => None,
        Ok(Exit::Code(NO_DIRECTORY)) => {
            Some("the remote folder can no longer be opened".to_owned())
        }
        Ok(Exit::Code(code)) => {
            let line = last_line(&remote_err);
            Some(if line.is_empty() {
                format!("tar on the server exited with {code}")
            } else {
                line.to_owned()
            })
        }
        Ok(Exit::Signal(signal)) => Some(format!("tar on the server was ended by signal {signal}")),
        Err(reason) => Some(reason.clone()),
    };
    let local_failed = (!local_status.is_ok_and(|status| status.success())).then(|| {
        let line = last_line(&local_err);
        if line.is_empty() {
            "the local tar failed".to_owned()
        } else {
            line.to_owned()
        }
    });
    let remote_spoke =
        !last_line(&remote_err).is_empty() || matches!(remote_status, Ok(Exit::Code(NO_DIRECTORY)));
    match (remote_failed, local_failed) {
        (Some(reason), _) if remote_spoke => Outcome::Failed(reason),
        (_, Some(reason)) | (Some(reason), None) => Outcome::Failed(reason),
        (None, None) => Outcome::Done,
    }
}

/// The most a tar writes behind the end of an archive: it fills its last record, which is 10 KiB
/// unless it was told otherwise.
const PADDING: u64 = 1 << 20;

/// Reads `source` to its end: whether it came within [`PADDING`].
fn only_padding_is_left(source: &mut impl Read) -> bool {
    std::io::copy(&mut source.take(PADDING), &mut std::io::sink()).is_ok_and(|read| read < PADDING)
}

/// Moves the unpacked `item` to `landing` (or its next free name), after `seal`.
///
/// **Only a regular file or a folder lands.** The stream is the remote's: a
/// correct server dereferences a linked item (`download_script`'s `tar -h`), but
/// a hostile one can send the item as a link with an absolute target — whatever
/// acts on the landed path afterwards (a `chmod`, the quarantine mark, an open)
/// would then act on a path of this Mac the server chose, `~` or `~/.ssh`. A link,
/// a FIFO, a socket or a device is refused before anything sees it, and the temporary folder takes it
/// away. A folder's inner links stay links: the local tar refuses to extract
/// through one, so nothing lands outside the folder by them.
fn land(
    item: &Path,
    landing: &Path,
    conflict: Conflict,
    seal: impl FnOnce(&Path),
) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(item)
        .map_err(|_| "the remote item did not arrive in the archive".to_owned())?;
    if !meta.is_file() && !meta.is_dir() {
        let kind = if meta.file_type().is_symlink() {
            "a link"
        } else {
            "a special file"
        };
        return Err(format!(
            "the remote item arrived as {kind}, not a file or a folder"
        ));
    }
    seal(item);
    let target = match conflict {
        Conflict::KeepBoth => keep_both_name(landing, meta.is_dir(), |path| {
            fs::symlink_metadata(path).is_ok()
        }),
        Conflict::Replace => {
            // A file over a file: `rename` replaces it atomically. Anything else
            // (a folder on either side) cannot be renamed over: the old item is
            // moved aside first and removed only once the new one is in place.
            if let Ok(old) = fs::symlink_metadata(landing)
                && (old.is_dir() || meta.is_dir())
            {
                // A file never replaces a folder: "Replace" was asked about a
                // name, and a whole folder of the user's must not go silently
                // under `download_conflict = "replace"`.
                if old.is_dir() && !meta.is_dir() {
                    return Err(format!(
                        "{} is a folder; a file does not replace it",
                        landing.display()
                    ));
                }
                return replace_aside(item, landing, old.is_dir());
            }
            landing.to_owned()
        }
    };
    fs::rename(item, &target)
        .map_err(|error| format!("{} can't be written: {error}", target.display()))?;
    Ok(target)
}

/// Replaces `landing` with `item` when a `rename` cannot do it in one step: the
/// old item goes to a hidden sibling (the download's temporary prefix),
/// the new one takes its name, then the old one is
/// removed. If the new one cannot take the name the old one comes back — a
/// failure never leaves the user with neither.
fn replace_aside(item: &Path, landing: &Path, old_dir: bool) -> Result<PathBuf, String> {
    let parent = landing.parent().unwrap_or(Path::new("."));
    let aside = parent.join(format!("{TEMP_PREFIX}replaced-{}", std::process::id()));
    fs::rename(landing, &aside)
        .map_err(|error| format!("{} can't be replaced: {error}", landing.display()))?;
    if let Err(error) = fs::rename(item, landing) {
        let _ = fs::rename(&aside, landing);
        return Err(format!("{} can't be written: {error}", landing.display()));
    }
    let _ = if old_dir {
        fs::remove_dir_all(&aside)
    } else {
        fs::remove_file(&aside)
    };
    Ok(landing.to_owned())
}

/// "Keep both": `path` if it is free, otherwise the first free `name 2`,
/// `name 3` … — Finder's form, the number before the **last** extension
/// (`a.tar 2.gz`). A folder and a dot file (`.bashrc`) have no extension.
pub fn keep_both_name(path: &Path, dir: bool, taken: impl Fn(&Path) -> bool) -> PathBuf {
    keep_both_names(path, dir)
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| path.to_owned())
}

/// The names "keep both" goes through, in its order and without end: `path` itself, then `name 2`,
/// `name 3` … The one numbering there is: whoever names a file beside one that is there (a
/// download, a file an application asked for) takes this sequence and says for itself what makes
/// a name free and how far it goes.
pub fn keep_both_names(path: &Path, dir: bool) -> impl Iterator<Item = PathBuf> {
    let parent = path.parent().unwrap_or(Path::new("")).to_owned();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 && !dir => name.split_at(at),
        _ => (name.as_str(), ""),
    };
    let (stem, extension) = (stem.to_owned(), extension.to_owned());
    std::iter::once(path.to_owned())
        .chain((2u64..).map(move |number| parent.join(format!("{stem} {number}{extension}"))))
}

/// Free bytes on the volume that holds `dir` (`statvfs`: the blocks an
/// unprivileged process may use) — the download sheet's "not enough space"
/// A folder that does not exist yet (it is created when the stream
/// starts) is asked through its nearest existing ancestor. `None` if it cannot be
/// asked; blocking (a network volume), so off the main thread.
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = dir.ancestors().find(|at| at.exists())?;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a NUL-terminated string that outlives the call and
    // `stat` is a writable `statvfs` the call fills on success.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0, so it filled `stat`.
    bytes_free(&unsafe { stat.assume_init() })
}

/// Free bytes on the volume an open descriptor (of a file or a folder on it) is on: `None` if
/// it cannot be asked. For a place the terminal holds open, whose path is not to be followed again.
pub(crate) fn free_space_of(fd: std::os::fd::RawFd) -> Option<u64> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `stat` is a writable `statvfs` the call fills on success; `fd` is only asked about.
    if unsafe { libc::fstatvfs(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstatvfs` returned 0, so it filled `stat`.
    bytes_free(&unsafe { stat.assume_init() })
}

fn bytes_free(stat: &libc::statvfs) -> Option<u64> {
    // `fsblkcnt_t` is `u32` on macOS and `u64` on Linux, `c_ulong` is `u64` on
    // both: a conversion is the identity on some target.
    #[allow(clippy::useless_conversion)]
    let (blocks, size) = (u64::from(stat.f_bavail), u64::from(stat.f_frsize));
    blocks.checked_mul(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bt-download-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp directory");
        dir
    }

    /// A local shell in place of ssh: `sh -c "<remote command>"` — the very script and
    /// stream that would run remotely, without a connection (`upload`'s precedent).
    fn local_ssh() -> Served {
        Served::fake(vec!["/bin/sh".to_owned(), "-c".to_owned()])
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn seconds(time: SystemTime) -> u64 {
        time.duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    #[test]
    fn a_file_lands_whole_through_a_hidden_temporary_with_its_remote_mtime() {
        let root = scratch("file");
        let remote = root.join("it's remote");
        let downloads = root.join("Downloads");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        let source = remote.join("report.txt");
        fs::write(&source, vec![b'r'; 3000]).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let shared = Arc::new(Shared::default());
        let sealed = std::cell::RefCell::new(None);
        let (outcome, landed) = transfer(
            &local_ssh(),
            source.to_str().unwrap(),
            &downloads.join("report.txt"),
            Conflict::KeepBoth,
            &shared,
            || {},
            |item| *sealed.borrow_mut() = Some(item.to_owned()),
        );
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(landed, Some(downloads.join("report.txt")));
        assert_eq!(fs::read(downloads.join("report.txt")).unwrap().len(), 3000);
        assert_eq!(
            seconds(
                fs::metadata(downloads.join("report.txt"))
                    .unwrap()
                    .modified()
                    .unwrap()
            ),
            seconds(old),
            "tar keeps the remote mtime"
        );
        assert!(shared.progress().0 >= 3000, "{:?}", shared.progress());
        // The seal saw the item while it was still hidden, and the temporary is gone.
        let sealed = sealed.into_inner().expect("sealed");
        let hidden = sealed.parent().unwrap().file_name().unwrap();
        assert!(
            hidden.to_string_lossy().starts_with(TEMP_PREFIX),
            "{sealed:?}"
        );
        assert_eq!(names(&downloads), ["report.txt"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// The Mac's tar ends at the end of the archive, whatever is still to come: what the program
    /// on the server says of itself after that is the answer.
    #[test]
    fn a_tar_that_ended_before_the_padding_came_is_not_a_download_that_failed() {
        let root = scratch("padding");
        fs::create_dir_all(root.join("remote")).unwrap();
        fs::write(root.join("remote/file"), "whole").unwrap();
        let late = |name: &str, rest: &str| {
            let temp = root.join(name);
            fs::create_dir_all(&temp).unwrap();
            let script = format!(
                "tar -C '{}' -cf - remote; sleep 0.5; {rest}",
                root.display()
            );
            let shared = Arc::new(Shared::default());
            let outcome = stream(&local_ssh(), &script, &temp, &shared, || {});
            assert_eq!(fs::read(temp.join("remote/file")).unwrap(), b"whole");
            outcome
        };
        let padding = "head -c 65536 /dev/zero";
        assert_eq!(late("done", padding), Outcome::Done);
        assert_eq!(
            late("failed", &format!("{padding}; exit 1")),
            Outcome::Failed("tar on the server exited with 1".to_owned())
        );
        // One that never ends is ended.
        assert!(matches!(
            late("endless", "cat /dev/zero"),
            Outcome::Failed(_)
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_linked_item_lands_as_its_target() {
        // The helper answered for the target (`stat -L`).
        let root = scratch("link");
        let remote = root.join("remote");
        let downloads = root.join("Downloads");
        fs::create_dir_all(remote.join("available")).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        fs::write(remote.join("available/default"), b"server {}").unwrap();
        std::os::unix::fs::symlink("available/default", remote.join("default")).unwrap();
        let (outcome, landed) = transfer(
            &local_ssh(),
            remote.join("default").to_str().unwrap(),
            &downloads.join("default"),
            Conflict::KeepBoth,
            &Arc::new(Shared::default()),
            || {},
            |_| {},
        );
        assert_eq!(outcome, Outcome::Done);
        let landed = landed.expect("landed");
        assert!(fs::symlink_metadata(&landed).unwrap().is_file());
        assert_eq!(fs::read(&landed).unwrap(), b"server {}");
        let _ = fs::remove_dir_all(&root);
    }

    /// A hostile server in place of ssh: it ignores the download script and
    /// `tar c`s whatever `operands` name from `dir` — a link as the item, a FIFO,
    /// a folder whose own link points out of it. The remote command arrives as
    /// `$0` and is never run.
    fn hostile_ssh(operands: &str) -> Served {
        Served::fake(vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!("exec /usr/bin/tar -c -f - {operands}"),
        ])
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_link_or_a_special_file_sent_as_the_item_never_lands_and_is_never_sealed() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("hostile-item");
        let server = root.join("server");
        let downloads = root.join("Downloads");
        fs::create_dir_all(&server).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        // The user's own file, outside the download.
        let victim = root.join("victim");
        fs::write(&victim, b"mine").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
        // `notes.txt` is a link with an absolute target: a correct server
        // dereferences a linked item (`tar -h`), this one does not.
        std::os::unix::fs::symlink(&victim, server.join("notes.txt")).unwrap();
        let fifo = std::ffi::CString::new(server.join("pipe").to_str().unwrap()).unwrap();
        // SAFETY: `fifo` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0, "mkfifo");

        for name in ["notes.txt", "pipe"] {
            let sealed = std::cell::Cell::new(false);
            let (outcome, landed) = transfer(
                &hostile_ssh(&format!("-C '{}' ./{name}", server.display())),
                &format!("/srv/{name}"),
                &downloads.join(name),
                Conflict::Replace,
                &Arc::new(Shared::default()),
                || {},
                // What a step run on the landed path does (the quarantine mark).
                |item| {
                    sealed.set(true);
                    let _ = fs::set_permissions(item, fs::Permissions::from_mode(0o444));
                },
            );
            assert!(matches!(outcome, Outcome::Failed(_)), "{name}: {outcome:?}");
            assert_eq!(landed, None, "{name}");
            assert!(!sealed.get(), "{name} was sealed");
            assert!(names(&downloads).is_empty(), "{:?}", names(&downloads));
        }
        assert_eq!(mode(&victim), 0o644, "the link's target was changed");
        assert_eq!(fs::read(&victim).unwrap(), b"mine");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_cannot_write_through_its_own_link_out_of_the_download() {
        // The folder's inner links stay links (only the item itself is
        // dereferenced); the local tar refuses to extract **through** one, so the
        // entry after the link never reaches the folder it points to.
        let root = scratch("hostile-folder");
        let (first, second) = (root.join("first"), root.join("second"));
        let downloads = root.join("Downloads");
        let victim = root.join("victim");
        fs::create_dir_all(first.join("site")).unwrap();
        fs::create_dir_all(second.join("site/link")).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        fs::create_dir_all(&victim).unwrap();
        std::os::unix::fs::symlink(&victim, first.join("site/link")).unwrap();
        fs::write(second.join("site/link/planted"), b"evil").unwrap();
        let (outcome, landed) = transfer(
            &hostile_ssh(&format!(
                "-C '{}' ./site -C '{}' ./site/link/planted",
                first.display(),
                second.display()
            )),
            "/srv/site",
            &downloads.join("site"),
            Conflict::KeepBoth,
            &Arc::new(Shared::default()),
            || {},
            |_| {},
        );
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert_eq!(landed, None);
        assert!(names(&victim).is_empty(), "{:?}", names(&victim));
        assert!(names(&downloads).is_empty(), "{:?}", names(&downloads));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_taken_name_is_kept_beside_or_replaced() {
        let root = scratch("conflict");
        let remote = root.join("remote");
        let downloads = root.join("Downloads");
        fs::create_dir_all(remote.join("static/css")).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        fs::write(remote.join("report.txt"), b"new").unwrap();
        fs::write(remote.join("static/css/site.css"), b"body{}").unwrap();
        let get = |path: &str, conflict| {
            transfer(
                &local_ssh(),
                remote.join(path).to_str().unwrap(),
                &downloads.join(path),
                conflict,
                &Arc::new(Shared::default()),
                || {},
                |_| {},
            )
        };

        fs::write(downloads.join("report.txt"), b"old").unwrap();
        let (outcome, landed) = get("report.txt", Conflict::KeepBoth);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(landed, Some(downloads.join("report 2.txt")));
        assert_eq!(fs::read(downloads.join("report.txt")).unwrap(), b"old");
        assert_eq!(fs::read(downloads.join("report 2.txt")).unwrap(), b"new");

        let (_, landed) = get("report.txt", Conflict::Replace);
        assert_eq!(landed, Some(downloads.join("report.txt")));
        assert_eq!(fs::read(downloads.join("report.txt")).unwrap(), b"new");

        // A folder: kept beside as `static 2`, replaced whole.
        let (_, landed) = get("static", Conflict::KeepBoth);
        assert_eq!(landed, Some(downloads.join("static")));
        fs::write(downloads.join("static/stale"), b"x").unwrap();
        let (_, landed) = get("static", Conflict::KeepBoth);
        assert_eq!(landed, Some(downloads.join("static 2")));
        assert_eq!(
            fs::read(downloads.join("static 2/css/site.css")).unwrap(),
            b"body{}"
        );
        let (_, landed) = get("static", Conflict::Replace);
        assert_eq!(landed, Some(downloads.join("static")));
        assert!(!downloads.join("static/stale").exists(), "replaced whole");
        assert_eq!(
            names(&downloads),
            ["report 2.txt", "report.txt", "static", "static 2"],
            "no temporary left"
        );

        // A file never replaces a folder of the same name: the folder stays whole.
        fs::write(remote.join("notes"), b"remote").unwrap();
        fs::create_dir_all(downloads.join("notes")).unwrap();
        fs::write(downloads.join("notes/mine.txt"), b"keep").unwrap();
        let (outcome, landed) = get("notes", Conflict::Replace);
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert_eq!(landed, None);
        assert_eq!(fs::read(downloads.join("notes/mine.txt")).unwrap(), b"keep");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cancel_or_a_failure_leaves_nothing_behind() {
        let root = scratch("cancel");
        let remote = root.join("remote");
        let downloads = root.join("Downloads");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        fs::write(remote.join("big.bin"), vec![0u8; 200_000]).unwrap();

        // Cancelled before its turn came: both processes die at once.
        let shared = Arc::new(Shared::default());
        shared.cancel();
        let (outcome, landed) = transfer(
            &local_ssh(),
            remote.join("big.bin").to_str().unwrap(),
            &downloads.join("big.bin"),
            Conflict::KeepBoth,
            &shared,
            || {},
            |_| panic!("a cancelled item is never sealed"),
        );
        assert_eq!((outcome, landed), (Outcome::Cancelled, None));
        assert!(names(&downloads).is_empty(), "{:?}", names(&downloads));

        // The remote folder is gone: its own reason, nothing left.
        let (outcome, landed) = transfer(
            &local_ssh(),
            root.join("gone/big.bin").to_str().unwrap(),
            &downloads.join("big.bin"),
            Conflict::KeepBoth,
            &Arc::new(Shared::default()),
            || {},
            |_| {},
        );
        assert_eq!(
            (outcome, landed),
            (
                Outcome::Failed("the remote folder can no longer be opened".into()),
                None
            )
        );
        // The file is missing in a folder that exists: the remote tar's line.
        let (outcome, _) = transfer(
            &local_ssh(),
            remote.join("missing.bin").to_str().unwrap(),
            &downloads.join("missing.bin"),
            Conflict::KeepBoth,
            &Arc::new(Shared::default()),
            || {},
            |_| {},
        );
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(names(&downloads).is_empty(), "{:?}", names(&downloads));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keep_both_numbers_before_the_last_extension_like_finder() {
        let taken = |names: &'static [&'static str]| {
            move |path: &Path| names.iter().any(|name| path == Path::new("/d").join(name))
        };
        let free = taken(&[]);
        assert_eq!(
            keep_both_name(Path::new("/d/a.txt"), false, free),
            Path::new("/d/a.txt")
        );
        let names = taken(&["a.tar.gz", "a.tar 2.gz", ".bashrc", "my.folder", "static"]);
        assert_eq!(
            keep_both_name(Path::new("/d/a.tar.gz"), false, names),
            Path::new("/d/a.tar 3.gz")
        );
        assert_eq!(
            keep_both_name(Path::new("/d/.bashrc"), false, names),
            Path::new("/d/.bashrc 2")
        );
        assert_eq!(
            keep_both_name(Path::new("/d/my.folder"), true, names),
            Path::new("/d/my.folder 2")
        );
        assert_eq!(
            keep_both_name(Path::new("/d/static"), true, names),
            Path::new("/d/static 2")
        );
    }

    #[test]
    fn free_space_answers_for_a_folder_and_for_one_not_made_yet() {
        let root = scratch("free");
        assert!(free_space(&root).is_some_and(|free| free > 0));
        // The download's folder is created when the stream starts: before that
        // its nearest existing ancestor's volume answers.
        assert!(free_space(&root.join("missing/deeper")).is_some_and(|free| free > 0));
        assert!(!root.join("missing").exists(), "asking makes nothing");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_landing_folder_is_made_when_the_stream_starts() {
        let root = scratch("deep");
        let remote = root.join("remote");
        fs::create_dir_all(&remote).unwrap();
        let source = remote.join("app.log");
        fs::write(&source, b"line\n").unwrap();
        // A landing place several folders deep: none of it exists yet.
        let landing = root.join("Downloads/prod/var/log/app.log");
        let (outcome, landed) = transfer(
            &local_ssh(),
            source.to_str().unwrap(),
            &landing,
            Conflict::Replace,
            &Arc::new(Shared::default()),
            || {},
            |_| {},
        );
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(landed, Some(landing.clone()));
        assert_eq!(fs::read(&landing).unwrap(), b"line\n");
        assert_eq!(
            names(landing.parent().unwrap()),
            ["app.log"],
            "no temporary left"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
