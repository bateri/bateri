//! Opening the terminal of a shell this process starts.

use std::io;
use std::thread;
use std::time::Duration;

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::tty::{self, Pty};

/// What macOS answers when it gave two processes that opened a terminal at once the same free one:
/// its own word for "open it again" (`EREDRIVEOPEN` in xnu), which it mostly minds itself and lets
/// out now and then. Not in the SDK's `errno.h`, and no error number of any other system.
const OPEN_AGAIN: i32 = -6;

/// How often a terminal is asked for again, a millisecond apart. The second time was enough in 65
/// of 66 and the third in the other (2026-12-22, 32 processes at it at once); kablo asks as often
/// for the terminals it keeps.
const OPENS: u32 = 50;

/// Opens a terminal of `size` and starts the program of `options` in it.
pub(crate) fn open(options: &tty::Options, size: WindowSize) -> io::Result<Pty> {
    opened(|| tty::new(options, size, 0))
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
    use super::*;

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
