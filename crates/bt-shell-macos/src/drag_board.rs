//! **What a drag leaves on the drag pasteboard, at quit.** A drag of ours that carries files is a
//! file promise (`NSFilePromiseProvider`, [`crate::promise`], [`crate::carry`]), and the provider
//! holds its delegate weakly: the pane keeps the delegate until the drag is over and nobody will
//! ask, then lets it go. The provider itself stays where the system put it, on the drag
//! pasteboard, which a finished drag does not clear and which we still own.
//!
//! `NSApplication.terminate:` posts `NSApplicationWillTerminateNotification`, and the first
//! observer of it is CoreFoundation's: it resolves every promise of every pasteboard the process
//! owns (`CFPasteboardResolveAllPromisedData`), so that what was promised can be read after the
//! process is gone. A provider without its delegate has no file name to answer with, hands
//! `-[NSPasteboardItem setString:forType:]` a nil, and AppKit raises "Invalid parameter not
//! satisfying: string" out of `terminate:` — before the delegate's `applicationWillTerminate:`
//! was told, so none of the quit's work (`AppDelegate::shutdown`) ran: the session was not
//! saved, the quit was not marked clean, and the next start asked about every program of a pane
//! "that was open when bateri quit unexpectedly". Any quit takes this road, ⌘Q and the Apple
//! Event macOS sends at log out, restart and shutdown alike; what it needs is a file promise
//! dragged earlier in the process, whatever was copied since.
//!
//! So at quit, once the quit is certain ([`release_for_quit`], from
//! `applicationShouldTerminate:` where it answers "now"), the drag pasteboard is cleared — if it
//! is still ours. A pasteboard some other application has written since is not touched: the
//! change count of the pasteboard is noted where a drag of ours begins and where it ends, and a
//! count that has moved on is somebody else's. Nobody will fulfil a promise of a process that is
//! quitting, so nothing is lost.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};

thread_local! {
    /// The drag pasteboard's change count as the last drag of ours left it; `None` where no drag
    /// of ours has written it, or where it has been let go of at quit.
    static OURS: Cell<Option<isize>> = const { Cell::new(None) };
}

/// The system's drag pasteboard.
fn drag_board() -> Retained<NSPasteboard> {
    // SAFETY: a constant name AppKit exposes, lives for the whole process.
    let name = unsafe { NSPasteboardNameDrag };
    NSPasteboard::pasteboardWithName(name)
}

/// A drag of ours has written the drag pasteboard, or is over (the count is the same at both,
/// and noting it twice makes the one that is right wherever the system settles it).
pub(crate) fn note_drag() {
    note(&drag_board());
}

/// [`note_drag`] for `board`.
fn note(board: &NSPasteboard) {
    OURS.set(Some(board.changeCount()));
}

/// The quit is certain: the promises of our drags are let go of before AppKit resolves them
/// (the module's doc). Not for a quit that is asked about and refused, where a promise Finder
/// has yet to ask for is still kept.
pub(crate) fn release_for_quit() {
    release(&drag_board());
}

/// Clears `board` if the last drag of ours is the last thing written to it; says whether it did.
fn release(board: &NSPasteboard) -> bool {
    let Some(count) = OURS.take() else {
        return false;
    };
    if board.changeCount() != count {
        return false;
    }
    board.clearContents();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The board a drag of ours last wrote is cleared at quit; once. A board written since
    /// (another application's drag, our own tab's) is left as it is, and so is one nothing of
    /// ours has written. A unique pasteboard: the drag one is the person's.
    #[test]
    fn only_the_board_our_last_drag_wrote_is_cleared_at_quit() {
        let _pasteboard = crate::clipboard::tests::pasteboard_lock();
        let board = NSPasteboard::pasteboardWithUniqueName();

        OURS.set(None);
        board.clearContents();
        assert!(!release(&board), "no drag of ours has written it");

        note(&board);
        assert!(release(&board), "the last write was ours");
        assert!(OURS.get().is_none(), "and it is let go of once");
        assert!(!release(&board), "a second quit step finds nothing to do");

        note(&board);
        board.clearContents(); // somebody else writes it
        assert!(!release(&board), "a count that moved on is another's");
        assert!(OURS.get().is_none(), "and that is let go of too");
    }
}
