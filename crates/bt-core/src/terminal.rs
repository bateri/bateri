//! The terminal of a program this process starts.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::process::Child;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::{Event, PollMode, Poller};

/// What macOS answers when it gave two processes that opened a terminal at once the same free one:
/// its own word for "open it again" (`EREDRIVEOPEN` in xnu), which it mostly minds itself and lets
/// out now and then. Not in the SDK's `errno.h`, and no error number of any other system.
const OPEN_AGAIN: i32 = -6;

/// How often a terminal is asked for again, a millisecond apart. The second time was enough in 65
/// of 66 and the third in the other (2026-12-22, 32 processes at it at once); kablo asks as often
/// for the terminals it keeps.
const OPENS: u32 = 50;

/// A terminal opened here and the program in it. Its drop hangs up on the program and **waits**
/// for it ([`Pty`]).
///
/// macOS throws away what a terminal still has for its reader when the last descriptor of the
/// program's side closes. A program that writes and ends at once closes it itself, and what it
/// said last was lost in 6 of 100 on a busy Mac (2026-12-22); a shell opens its terminal once more
/// for itself and loses none. So that side is held open here as well, and the system then keeps
/// the program from ending until what it wrote has been read.
///
/// That is a promise to read, and it is kept for as long as it is true: `held` is there while the
/// poll is asked for what the program writes ([`EventedReadWrite::reregister`]) and is let go of
/// with it. A program whose view has not taken what it said, or whose pane is closing, ends as it
/// would without. Linux gives the reader all that was written and then the end, and holds nothing.
pub(crate) struct Terminal {
    /// Before `pty`, as fields are dropped in order and the drop of `pty` waits for the program.
    held: Option<OwnedFd>,
    pty: Pty,
}

/// Opens a terminal of `size` and starts the program of `options` in it.
pub(crate) fn open(options: &tty::Options, size: WindowSize) -> io::Result<Terminal> {
    let (master, slave) = opened(|| pair(size))?;
    // Before there is a program that could be over.
    let held = program_side(master.as_raw_fd());
    let pty = tty::from_fd(options, 0, master, slave)?;
    Ok(Terminal { held, pty })
}

impl Terminal {
    pub(crate) fn child(&self) -> &Child {
        self.pty.child()
    }

    pub(crate) fn file(&self) -> &File {
        self.pty.file()
    }

    /// Whether what the program writes is read from now on.
    fn reads(&mut self, reads: bool) {
        if !reads {
            self.held = None;
        } else if self.held.is_none() {
            self.held = program_side(self.pty.file().as_raw_fd());
        }
    }
}

impl EventedReadWrite for Terminal {
    type Reader = File;
    type Writer = File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.reads(interest.readable);
        // SAFETY: the caller's promise, that the sources outlive the registration.
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.reads(interest.readable);
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.reads(false);
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut File {
        self.pty.reader()
    }

    fn writer(&mut self) -> &mut File {
        self.pty.writer()
    }
}

impl EventedPty for Terminal {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for Terminal {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

/// A new terminal of `size`: the side that is read here and the program's.
fn pair(size: WindowSize) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut size = libc::winsize {
        ws_row: size.num_lines,
        ws_col: size.num_cols,
        ws_xpixel: size.num_cols.saturating_mul(size.cell_width),
        ws_ypixel: size.num_lines.saturating_mul(size.cell_height),
    };
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: `openpty` fills the two descriptors and reads the size; a null name and null modes
    // are allowed.
    let status = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: two descriptors just given to us, owned from here.
    let sides = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for side in [&sides.0, &sides.1] {
        // SAFETY: a descriptor of ours that is open; the flag is its only one.
        if unsafe { libc::fcntl(side.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(sides)
}

/// The program's side of the terminal read at `master`, opened once more and for this process
/// alone: it becomes nobody's controlling terminal, and neither its opening nor its closing waits.
/// `None` when it cannot be opened: the terminal is then as it is without.
#[cfg(target_os = "macos")]
fn program_side(master: RawFd) -> Option<OwnedFd> {
    let mut name = [0; 128];
    // SAFETY: `TIOCPTYGNAME` writes the path of the program's side, ended by a NUL, into the 128
    // bytes it is defined to take.
    if unsafe { libc::ioctl(master, libc::TIOCPTYGNAME.into(), name.as_mut_ptr()) } != 0 {
        return None;
    }
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `name` is a C string for the call.
    let side = unsafe { libc::open(name.as_ptr(), flags) };
    // SAFETY: a descriptor just given to us, owned from here.
    (side >= 0).then(|| unsafe { OwnedFd::from_raw_fd(side) })
}

#[cfg(not(target_os = "macos"))]
fn program_side(_: RawFd) -> Option<OwnedFd> {
    None
}

/// `open`, again while the system says [`OPEN_AGAIN`]. Any other error is told at once: a Mac that
/// has no terminal left (`ENXIO`) has none a millisecond later either.
fn opened<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 1..OPENS {
        match open() {
            Err(error) if error.raw_os_error() == Some(OPEN_AGAIN) => {
                thread::sleep(Duration::from_millis(1));
            }
            done => return done,
        }
    }
    open()
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::time::Instant;

    use super::*;

    /// A program that says a word and ends at once, long enough ago for macOS to have thrown the
    /// word away (0.6 s) if nothing kept it; `poll` is asked for what it writes.
    fn a_word_and_the_end() -> (Terminal, Arc<Poller>) {
        let options = tty::Options {
            shell: Some(tty::Shell::new("/bin/echo".into(), vec!["word".into()])),
            ..Default::default()
        };
        let size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 16,
        };
        let mut terminal = open(&options, size).unwrap();
        let poll = Arc::new(Poller::new().unwrap());
        // SAFETY: nothing waits on the poller, and a descriptor that closes leaves it by itself.
        unsafe { terminal.register(&poll, Event::readable(0), PollMode::Level) }.unwrap();
        thread::sleep(Duration::from_millis(1500));
        (terminal, poll)
    }

    /// How the program ended, waited for as the reader's loop hears of it.
    fn end(terminal: &mut Terminal) -> Option<i32> {
        let since = Instant::now();
        loop {
            if let Some(ChildEvent::Exited(status)) = terminal.next_child_event() {
                return status.and_then(|status| status.code());
            }
            assert!(since.elapsed() < Duration::from_secs(10), "it never ended");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn what_a_program_says_last_is_there_however_late_it_is_read() {
        let (mut terminal, _poll) = a_word_and_the_end();
        let mut said = [0; 64];
        let n = terminal.reader().read(&mut said).unwrap();
        assert_eq!(&said[..n], b"word\r\n");
        assert_eq!(end(&mut terminal), Some(0));
    }

    #[test]
    fn a_program_is_not_kept_from_ending_by_a_terminal_that_is_not_read() {
        let (mut terminal, poll) = a_word_and_the_end();
        if cfg!(target_os = "macos") {
            assert!(terminal.next_child_event().is_none(), "its word is unread");
        }
        terminal
            .reregister(&poll, Event::none(0), PollMode::Level)
            .unwrap();
        assert_eq!(end(&mut terminal), Some(0));
    }

    /// The drop waits for the program: it would wait for ever if it held on to what keeps the
    /// program from ending.
    #[test]
    fn a_terminal_is_dropped_with_its_last_words_unread() {
        let (terminal, _poll) = a_word_and_the_end();
        let since = Instant::now();
        drop(terminal);
        assert!(since.elapsed() < Duration::from_secs(10));
    }

    /// Asks with the errors of `answers`, then with success; how it went and how often it asked.
    fn asked(answers: &[i32]) -> (Result<(), Option<i32>>, u32) {
        let mut times = 0;
        let mut left = answers.iter();
        let result = opened(|| {
            times += 1;
            match left.next() {
                Some(&code) => Err(io::Error::from_raw_os_error(code)),
                None => Ok(()),
            }
        });
        (result.map_err(|error| error.raw_os_error()), times)
    }

    #[test]
    fn a_terminal_two_were_given_at_once_is_asked_for_again_and_a_mac_with_none_left_is_not() {
        assert_eq!(asked(&[]), (Ok(()), 1));
        assert_eq!(asked(&[OPEN_AGAIN, OPEN_AGAIN]), (Ok(()), 3));
        assert_eq!(asked(&[libc::ENXIO]), (Err(Some(libc::ENXIO)), 1));
        let never = vec![OPEN_AGAIN; OPENS as usize];
        assert_eq!(asked(&never), (Err(Some(OPEN_AGAIN)), OPENS));
    }
}
