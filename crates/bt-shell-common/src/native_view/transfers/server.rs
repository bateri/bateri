//! The transfers of a program that runs on a server: the pipe is made there, by a script that
//! runs over the account's main connection ([`crate::kablo::install::pipe_script`]), and the
//! bytes ride that connection: a person's file is written to the script's standard input and the
//! script pours it into the pipe, a program's file is read from the script's standard output
//! after the two words the script says first.
//!
//! The script says **ready** when the pipe is there and **open** when the program has opened its
//! end. Nothing is sent before the second: a program that never opens the pipe (a container, a
//! mount that does not share it) must not have a file's first megabytes in the connection's
//! buffers counted as sent. The script ends when the transfer does, and takes the pipe with it.
//!
//! **What the script's end means.** The script is the one who knows what became of the transfer:
//! its exit status is `cat`'s (0 for a file that went through, the signal's 128 and more for a
//! program that closed its end early), and no status at all is the connection that went. The
//! second is `route`, the one answer that says "ask again from where you are": a stage starts
//! again at the program's offset, and a fetch's part is kept for the offset it ended at.

use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use bt_core::pencere::{FetchError, StageError};
use kablo_proto::v1::Exit;

use super::super::files::Part;
use super::{Ground, PIECE, Waits, fetch_error, lock, naming_error, open_source, take_part};
use crate::kablo::install::{self, Cross, PIPE_OPEN, PIPE_READY};
use crate::kablo::remote::{End, Reader, RemoteCommand, Writer};
use crate::stage::Server;

/// The most that the tail of a stage is waited for: the last of the file is in the connection's
/// buffers when the pouring is done, and the script ends when the program has taken it, at the
/// program's pace. A program that stops taking it gives the transfer up itself, and the transfer
/// is then taken back; this is only a bound for a program that does neither.
const TAIL: Duration = Duration::from_secs(600);

/// How a transfer on a server ended when the script did not end it well.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lost {
    /// The connection went: ask again.
    Route,
    /// The script failed, or the program closed its end.
    Io,
}

/// What the status of the script says of a transfer that did not end well. No status is a
/// script that was ended, which is a connection that was.
fn lost(code: Option<i32>) -> Lost {
    match code {
        None => Lost::Route,
        Some(_) => Lost::Io,
    }
}

impl Lost {
    /// How a stage that ended so is told to the session.
    fn stage(self) -> StageError {
        match self {
            Self::Route => StageError::Route,
            Self::Io => StageError::Io,
        }
    }
}

/// How long the script waits for the program to open its end: the Mac's own wait and room to
/// spare, so that it is the Mac that gives up first, and says what it saw (the program never came:
/// `io`), and not the script, whose ending the Mac reads as a connection that went.
fn script_waits(waits: Waits) -> u32 {
    u32::try_from(waits.opened_within.as_secs())
        .unwrap_or(u32::MAX)
        .saturating_add(5)
}

/// What waiting for a word of the script came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wait {
    /// The word came.
    Said,
    /// The transfer was taken back.
    Cancelled,
    /// The word did not come in time.
    Late,
    /// The script's output ended: the script is going or gone.
    Ended,
}

/// The script that runs a pipe on the server, what it says and the way to say something to it.
/// It is ended, with the processes it started, when this is dropped.
struct Remote {
    end: Arc<End>,
    out: Receiver<Vec<u8>>,
    input: Option<Writer>,
    /// What was read from the script and is not used yet: lines to look at, and after the second
    /// word, the first bytes of a file.
    seen: Vec<u8>,
}

impl Remote {
    /// Runs `script` on `server`, waiting up to `wait` for the connection and its answer. The
    /// script's input is open to write when `feeds`, and is nothing otherwise.
    fn start(server: &Server, script: &str, feeds: bool, wait: Duration) -> Result<Self, String> {
        let RemoteCommand {
            stdin,
            stdout,
            stderr,
            end,
        } = server.run(script, wait)?;
        // What the script says on its error output is not looked at; it is not left unread.
        drop(stderr);
        Ok(Self {
            end,
            out: forward(stdout),
            input: stdin.filter(|_| feeds),
            seen: Vec::new(),
        })
    }

    /// Takes the next whole line of what the script said, if there is one.
    fn line(&mut self) -> Option<String> {
        let end = self.seen.iter().position(|&byte| byte == b'\n')?;
        let line: Vec<u8> = self.seen.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line).trim().to_owned())
    }

    /// Waits for the script to say `word` on a line of its own, for as long as `within`.
    fn word(
        &mut self,
        word: &str,
        within: Duration,
        look_again: Duration,
        cancel: &AtomicBool,
    ) -> Wait {
        let began = Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Wait::Cancelled;
            }
            while let Some(line) = self.line() {
                if line == word {
                    return Wait::Said;
                }
            }
            let left = within.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Wait::Late;
            }
            match self.out.recv_timeout(left.min(look_again)) {
                Ok(chunk) => self.seen.extend_from_slice(&chunk),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Wait::Ended,
            }
        }
    }

    /// Waits for the script to have ended, for as long as `within`, and says with what status;
    /// one that is still there after that is ended and has none. `None` when the transfer was
    /// taken back first.
    fn exited(
        &mut self,
        within: Duration,
        look_again: Duration,
        cancel: &AtomicBool,
    ) -> Option<Option<i32>> {
        let began = Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            match self.end.try_wait() {
                Some(Ok(Exit::Code(code))) => return Some(Some(code)),
                Some(Ok(Exit::Signal(_)) | Err(_)) => return Some(None),
                None if began.elapsed() < within => thread::sleep(look_again),
                None => {
                    self.end.kill();
                    return Some(None);
                }
            }
        }
    }

    /// Whether the script said more than it was taken for, once it is over: what the program
    /// wrote last is in what the stream left.
    fn more(&mut self, within: Duration) -> bool {
        if !self.seen.is_empty() {
            return true;
        }
        loop {
            match self.out.recv_timeout(within) {
                Ok(chunk) if !chunk.is_empty() => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.end.kill();
    }
}

/// What the script writes, chunk by chunk, from a thread that reads it: a read that waits can
/// then be given up when the transfer is taken back. The thread ends with the stream.
fn forward(mut stdout: Reader) -> Receiver<Vec<u8>> {
    let (tx, chunks) = mpsc::sync_channel(8);
    thread::spawn(move || {
        let mut buffer = vec![0u8; PIECE];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if tx
                        .send(buffer.get(..read).unwrap_or_default().to_vec())
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    chunks
}

/// How a stage that could not go on ended, once the script is asked what became of it. `None` when the
/// transfer was taken back while it waited.
fn stage_lost(remote: &mut Remote, ground: &Ground, cancel: &AtomicBool) -> Option<StageError> {
    let waits = ground.waits;
    let code = remote.exited(waits.tidy_within, waits.look_again, cancel)?;
    Some(lost(code).stage())
}

/// Pours the file `handle` names, from `offset` to its end, into the pipe `name` on the server,
/// once the program has opened it. `None` when the transfer was taken back.
pub(super) fn run_stage(
    ground: &Ground,
    server: &Server,
    transfer: u32,
    handle: &str,
    offset: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Option<Result<u64, StageError>> {
    let source = match open_source(ground, handle, offset) {
        Ok(opened) => opened,
        Err(error) => return Some(Err(error)),
    };
    let waits = ground.waits;
    // The pipe is not made before the file has begun to come, as for a pipe of this Mac's.
    if let Err(error) = source.ready(offset, cancel, waits.look_again)? {
        return Some(Err(error));
    }
    let Some(script) =
        install::pipe_script_waiting(server.dir(), name, Cross::ToProgram, script_waits(waits))
    else {
        return Some(Err(StageError::Io));
    };
    // No connection to be had without asking a person is a connection that is not there.
    let Ok(mut remote) = Remote::start(server, &script, true, waits.silent_for) else {
        return Some(Err(StageError::Route));
    };
    match remote.word(PIPE_READY, waits.silent_for, waits.look_again, cancel) {
        Wait::Said => {}
        Wait::Cancelled => return None,
        Wait::Late => return Some(Err(StageError::Route)),
        Wait::Ended => return stage_lost(&mut remote, ground, cancel).map(Err),
    }
    ground.outcomes.pipe_ready(transfer);
    match remote.word(PIPE_OPEN, waits.opened_within, waits.look_again, cancel) {
        Wait::Said => {}
        Wait::Cancelled => return None,
        Wait::Late => return Some(Err(StageError::Io)),
        Wait::Ended => return stage_lost(&mut remote, ground, cancel).map(Err),
    }
    let Some(mut input) = remote.input.take() else {
        return Some(Err(StageError::Io));
    };
    let mut buffer = vec![0u8; PIECE];
    let mut at = offset;
    // The file ends where nothing more is ready, as it does for a pipe of this Mac's: one that another
    // pane's program is writing has no length until it is whole (`size` is then not a number to stop at).
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let ready = match source.ready(at, cancel, waits.look_again)? {
            Ok(ready) => ready,
            Err(error) => return Some(Err(error)),
        };
        if ready == 0 {
            break;
        }
        let wanted = usize::try_from(ready).map_or(PIECE, |left| left.min(PIECE));
        let read = match source.read_at(&mut buffer[..wanted], at) {
            // A file that ends sooner than it said has changed.
            Ok(0) => return Some(Err(StageError::Gone)),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Some(Err(StageError::Io)),
        };
        match input.write_all_within(&buffer[..read], waits.silent_for, waits.look_again, cancel) {
            Ok(true) => {
                source.poured(at, at + read as u64);
                at += read as u64;
            }
            Ok(false) => return None,
            // The connection went, or the program closed its end and the script with it.
            Err(_) => return stage_lost(&mut remote, ground, cancel).map(Err),
        }
    }
    if let Err(error) = source.check() {
        return Some(Err(error));
    }
    // The script ends when its input does, and its status is whether the pipe took it all.
    drop(input);
    let code = remote.exited(TAIL, waits.look_again, cancel)?;
    Some(match code {
        Some(0) => Ok(source.length().unwrap_or(at)),
        other => Err(lost(other).stage()),
    })
}

/// A fetch that is cut by the connection: the part stays, for the offset it ended at, and the
/// program is told where that is.
fn route(ground: &Ground, handle: &str, part: Part) -> FetchError {
    let at = part.length;
    lock(&ground.parts).insert(handle.to_owned(), part);
    FetchError::Route { at }
}

/// A fetch whose script ended without the file being whole, once its status says how: the connection that
/// went keeps the part ([`route`]), the rest is a failure.
fn fetch_lost(ground: &Ground, handle: &str, part: Part, code: Option<i32>) -> FetchError {
    match lost(code) {
        Lost::Route => route(ground, handle, part),
        Lost::Io => FetchError::Io,
    }
}

/// Reads the pipe `name` on the server into the part of the save `handle` names until the file is
/// `size` long, then gives the part the place's name. `None` when the transfer was taken back.
#[allow(
    clippy::too_many_arguments,
    reason = "the words the session gives a transfer (id, handle, offset, size, pipe name) with \
              the ground, the server and the cancel flag; a struct would only rename them"
)]
pub(super) fn run_fetch(
    ground: &Ground,
    server: &Server,
    transfer: u32,
    handle: &str,
    offset: u64,
    size: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Option<Result<u64, FetchError>> {
    let (place, mut part) = match take_part(ground, handle, offset, size) {
        Ok(taken) => taken,
        Err(error) => return Some(Err(error)),
    };
    let waits = ground.waits;
    let Some(script) =
        install::pipe_script_waiting(server.dir(), name, Cross::FromProgram, script_waits(waits))
    else {
        return Some(Err(FetchError::Io));
    };
    let Ok(mut remote) = Remote::start(server, &script, false, waits.silent_for) else {
        return Some(Err(route(ground, handle, part)));
    };
    for (word, within, told) in [
        (PIPE_READY, waits.silent_for, false),
        (PIPE_OPEN, waits.opened_within, true),
    ] {
        match remote.word(word, within, waits.look_again, cancel) {
            Wait::Said => {}
            Wait::Cancelled => return None,
            Wait::Late if told => return Some(Err(FetchError::Io)),
            Wait::Late => return Some(Err(route(ground, handle, part))),
            Wait::Ended => {
                let code = remote.exited(waits.tidy_within, waits.look_again, cancel)?;
                return Some(Err(fetch_lost(ground, handle, part, code)));
            }
        }
        if !told {
            ground.outcomes.pipe_ready(transfer);
        }
    }
    let want = size - offset;
    let mut buffer = vec![0u8; PIECE];
    let mut got = 0u64;
    let mut last = Instant::now();
    while got < want {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let step = usize::try_from(want - got).map_or(PIECE, |left| left.min(PIECE));
        // What came with the second word is the file's first bytes.
        let read = if remote.seen.is_empty() {
            match remote.out.recv_timeout(waits.look_again) {
                Ok(chunk) => {
                    let taken = chunk.len().min(step);
                    buffer[..taken].copy_from_slice(&chunk[..taken]);
                    remote.seen.extend_from_slice(&chunk[taken..]);
                    taken
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Nothing for this long is a connection that is not carrying anything, as
                    // a stage reads it (the part stays, the program asks again from `at`);
                    // `remote` ends the script when it is dropped.
                    if last.elapsed() > waits.silent_for {
                        return Some(Err(route(ground, handle, part)));
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // The script ended before the file did: the program closed its end after
                    // fewer bytes (status 0), or the connection went.
                    let code = remote.exited(waits.tidy_within, waits.look_again, cancel)?;
                    return Some(Err(match code {
                        Some(0) => FetchError::Size,
                        other => fetch_lost(ground, handle, part, other),
                    }));
                }
            }
        } else {
            let taken = remote.seen.len().min(step);
            buffer[..taken].copy_from_slice(&remote.seen[..taken]);
            remote.seen.drain(..taken);
            taken
        };
        if let Err(error) = part.file.write_all_at(&buffer[..read], part.length) {
            return Some(Err(fetch_error(error)));
        }
        part.length += read as u64;
        got += read as u64;
        last = Instant::now();
        super::advance_stream(&place, &part);
    }
    // The program has closed its end when it has written the file; the script ends with it, and
    // takes the pipe with it before the program hears that the file is saved.
    remote.exited(waits.tidy_within, waits.look_again, cancel)?;
    // A pipe from which more came than the file has: the bytes are not the file's. Looked at once
    // the script is over, so that what the program wrote last is in what the stream left.
    if remote.more(waits.tidy_within) {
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
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::time::Duration;

    use super::super::tests::{PIPE, Rig, Told, bytes, fill, read_pipe};
    use super::super::{FetchError, StageError, Waits, lock};
    use crate::child::wait_until;

    /// A second pipe, for the attempt after a connection that went: the pipe of the first is
    /// gone with the script, when the script had the time.
    const AGAIN: &str = "1f2e3d4c5b6a79880a1b2c3d4e5f6071";

    fn quick() -> Waits {
        Waits {
            opened_within: Duration::from_millis(600),
            tidy_within: Duration::from_secs(2),
            ..Waits::default()
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_file_is_poured_through_the_connection_into_the_pipe_on_the_server() {
        let rig = Rig::server("server-pour", Waits::default());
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
        assert_eq!(
            rig.left_in_folder(),
            Vec::<String>::new(),
            "the script took its pipe with it before the program heard"
        );
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
        rig.nothing_more();
    }

    /// The same over the real kablo: the script runs as a program kablo starts for the stream, not
    /// as the child of a stand-in for ssh.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_file_is_poured_and_a_file_comes_through_a_real_kablo() {
        let Some(here) = crate::kablo::local::tests::Here::new("transfer-real") else {
            return;
        };
        let rig = Rig::server_over("server-real", Waits::default(), |_| here.served());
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
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());

        let file = bytes(3 * 1024 * 1024 + 5);
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(2, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(2));
        let program = fill(&rig, file.clone());
        assert_eq!(rig.next(), Told::Fetched(2, Ok(file.len() as u64)));
        program.join().expect("the program");
        assert!(fs::read(&target).expect("the saved file") == file);
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert_eq!(rig.left_in_folder(), Vec::<String>::new());
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_stage_that_begins_at_an_offset_pours_the_rest_of_the_file() {
        let rig = Rig::server("server-offset", Waits::default());
        let file = bytes(300_000);
        let handle = rig.give(&file);
        rig.files.stage(1, &handle, 123_456, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(1, Ok(file.len() as u64)));
        assert!(program.join().expect("the program") == file[123_456..]);
    }

    /// A program that does not open the pipe is waited for a while and then `io`; and none of the
    /// file has gone into the connection by then, so that nothing is counted sent that a buffer
    /// holds.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_pipe_the_program_never_opens_is_io_and_not_a_byte_of_the_file_was_sent() {
        let rig = Rig::server("server-never", quick());
        rig.mode("tee");
        let handle = rig.give(&bytes(1_000_000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Io)));
        let sent = fs::read(rig.home.join("stdin-log")).unwrap_or_default();
        assert_eq!(sent.len(), 0, "nothing was sent before the program opened");
        wait_until("the transfer to be over", || {
            rig.files.open_transfers() == 0
        });
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_connection_that_cannot_be_made_is_the_route_gone_with_no_pipe() {
        let rig = Rig::server("server-refused", Waits::default());
        rig.mode("refuse");
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Route)));
        let (save, _) = rig.place("out.bin");
        rig.files.fetch(2, &save, 0, 10, PIPE);
        assert_eq!(
            rig.next(),
            Told::Fetched(2, Err(FetchError::Route { at: 0 }))
        );

        let rig = Rig::unreachable("server-nobody-asks", Waits::default());
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(
            rig.next(),
            Told::Staged(1, Err(StageError::Route)),
            "no connection without asking a person is no connection"
        );
    }

    /// The connection goes while the file is being poured: `route`, and the program asks again
    /// from the offset it has got to.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_connection_that_goes_in_the_middle_of_a_stage_is_the_route_and_the_rest_goes_after() {
        let rig = Rig::server("server-route-stage", Waits::default());
        let file = bytes(2 * 1024 * 1024);
        let handle = rig.give(&file);
        rig.mode("leave-after:100000");
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let first = read_pipe(rig.pipe());
        assert_eq!(rig.next(), Told::Staged(1, Err(StageError::Route)));
        let got = first.join().expect("the program");
        assert_eq!(got.len(), 100_000);
        assert!(got == file[..100_000]);

        // The program asks again from where it is.
        rig.mode("");
        rig.files.stage(2, &handle, 100_000, AGAIN);
        assert_eq!(rig.next(), Told::PipeReady(2));
        let path = rig.folder.dir().join(AGAIN);
        let second = super::super::tests::read_pipe(path);
        assert_eq!(rig.next(), Told::Staged(2, Ok(file.len() as u64)));
        assert!(second.join().expect("the program") == file[100_000..]);
    }

    /// A file of a folder another pane's program is sending has no length until it is whole: it is
    /// poured through the connection as it comes and ends where it does, whether it is a few bytes
    /// that are whole a moment after they came or more than a piece that is still being written
    /// when the pour begins (it was `gone`, the end of the file read as a file that is short).
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_file_of_unknown_length_that_is_being_written_is_poured_through_the_connection_to_its_end()
    {
        use std::os::unix::fs::FileExt as _;
        use std::sync::Arc;

        use crate::native_view::{Link, Stream};

        let rig = Rig::server("server-unknown-length", Waits::default());
        for (at, file) in [bytes(2), bytes(300_017)].into_iter().enumerate() {
            let part = rig.home.join(format!("relayed-{at}.part"));
            let stream = Stream::of_unknown_size(part.clone(), Link::new());
            let handle = format!("{at}").repeat(32);
            rig.files.keep_relayed(&handle, Arc::clone(&stream));
            let transfer = u32::try_from(at).expect("a small number") + 1;
            rig.files.stage(transfer, &handle, 0, PIPE);
            let writing = fs::File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&part)
                .expect("a part");
            stream.begin(writing.try_clone().expect("a descriptor"));
            let first = file.len().min(100_000);
            writing.write_all_at(&file[..first], 0).expect("written");
            stream.advance(first as u64);
            assert_eq!(rig.next(), Told::PipeReady(transfer));
            let program = read_pipe(rig.pipe());
            // The rest comes while the program reads, and the end after it.
            std::thread::sleep(Duration::from_millis(100));
            writing
                .write_all_at(&file[first..], first as u64)
                .expect("written");
            stream.advance(file.len() as u64);
            std::thread::sleep(Duration::from_millis(100));
            stream.finish_sized(file.len() as u64);
            assert_eq!(
                rig.next(),
                Told::Staged(transfer, Ok(file.len() as u64)),
                "file {at}"
            );
            assert!(
                program.join().expect("the program") == file,
                "the same bytes of file {at}"
            );
            wait_until("the transfer to be over", || {
                rig.files.open_transfers() == 0
            });
            assert!(
                !part.exists(),
                "the part of file {at} is deleted when the file is whole and was read, not when the stream is let go"
            );
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_stage_taken_back_ends_the_connection_and_tells_nothing() {
        let rig = Rig::server("server-unstage", Waits::default());
        let handle = rig.give(&bytes(1000));
        rig.files.stage(1, &handle, 0, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        rig.files.unstage(1);
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
        rig.nothing_more();
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_pipe_the_program_fills_on_the_server_is_saved_whole_under_the_places_name() {
        let rig = Rig::server("server-fetch", Waits::default());
        let file = bytes(3 * 1024 * 1024 + 5);
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, file.clone());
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

    /// The connection goes while a file is coming: the part is kept, the program is told where it
    /// ended, and the next fetch from there completes the file.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_connection_that_goes_while_a_file_comes_keeps_the_part_and_the_rest_completes_it() {
        let rig = Rig::server("server-route-fetch", Waits::default());
        let file = bytes(2 * 1024 * 1024);
        let (handle, target) = rig.place("out.bin");
        // The two words, then a hundred thousand bytes of the file.
        rig.mode(&format!(
            "die-after:{}",
            "pencere-ready\npencere-open\n".len() + 100_000
        ));
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let _ = fill(&rig, file.clone());
        let Told::Fetched(1, Err(FetchError::Route { at })) = rig.next() else {
            panic!("the route was gone");
        };
        assert_eq!(at, 100_000);
        let kept = fs::metadata(
            rig.parts()
                .first()
                .map(|name| rig.home.join(name))
                .expect("a part"),
        )
        .expect("the part")
        .len();
        assert_eq!(kept, at, "the part holds what the program was told");
        assert_eq!(rig.parts().len(), 1, "the part waits for the rest");
        assert!(!target.exists());

        rig.mode("");
        rig.files.fetch(2, &handle, at, file.len() as u64, AGAIN);
        assert_eq!(rig.next(), Told::PipeReady(2));
        let path = rig.folder.dir().join(AGAIN);
        let rest = file[usize::try_from(at).expect("an offset")..].to_vec();
        let program = std::thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            pipe.write_all(&rest).expect("the bytes");
        });
        assert_eq!(rig.next(), Told::Fetched(2, Ok(file.len() as u64)));
        program.join().expect("the program");
        assert!(fs::read(&target).expect("the saved file") == file);
        assert_eq!(rig.parts(), Vec::<String>::new());
    }

    /// A connection that is there and carries nothing (a network that dropped without the connection knowing)
    /// is a connection that went, as a stage reads it: the part stays and the program is told where
    /// it ended, and the script does not outlive the transfer.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_connection_that_falls_silent_while_a_file_comes_keeps_the_part_like_one_that_goes() {
        let waits = Waits {
            opened_within: Duration::from_millis(600),
            silent_for: Duration::from_millis(800),
            ..Waits::default()
        };
        let rig = Rig::server("server-silent-fetch", waits);
        let file = bytes(1024 * 1024);
        let (handle, target) = rig.place("out.bin");
        rig.mode(&format!(
            "stall-after:{}",
            "pencere-ready\npencere-open\n".len() + 50_000
        ));
        rig.files.fetch(1, &handle, 0, file.len() as u64, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let _ = fill(&rig, file);
        assert_eq!(
            rig.next(),
            Told::Fetched(1, Err(FetchError::Route { at: 50_000 }))
        );
        assert_eq!(rig.parts().len(), 1, "the part waits for the rest");
        assert!(!target.exists());
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_pipe_on_the_server_that_ends_short_or_holds_more_is_size_and_leaves_no_part() {
        let rig = Rig::server("server-size", Waits::default());
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, 1000, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        let program = fill(&rig, bytes(400));
        assert_eq!(rig.next(), Told::Fetched(1, Err(FetchError::Size)));
        program.join().expect("the program");
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert!(!target.exists());

        rig.files.fetch(2, &handle, 0, 1000, AGAIN);
        assert_eq!(rig.next(), Told::PipeReady(2));
        let path = rig.folder.dir().join(AGAIN);
        let program = std::thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("opens");
            let _ = pipe.write_all(&bytes(2000));
        });
        assert_eq!(rig.next(), Told::Fetched(2, Err(FetchError::Size)));
        program.join().expect("the program");
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert!(!target.exists());
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_fetch_taken_back_ends_the_connection_and_leaves_no_part() {
        let rig = Rig::server("server-fetch-back", Waits::default());
        let (handle, target) = rig.place("out.bin");
        rig.files.fetch(1, &handle, 0, 5000, PIPE);
        assert_eq!(rig.next(), Told::PipeReady(1));
        rig.files.unstage(1);
        wait_until("the transfer to end", || rig.files.open_transfers() == 0);
        rig.nothing_more();
        assert_eq!(rig.parts(), Vec::<String>::new());
        assert!(!target.exists());
    }
}
