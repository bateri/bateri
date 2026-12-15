//! The files a program's page copies or cuts (⌘C, ⌘X) and pastes (⌘V), through the system's
//! pasteboard (specification §9.8 and §12.3).
//!
//! **The pasteboard never says what is pasted.** What a page copies is kept here, in the process,
//! as a record of the drag it counts as ([`TerminalPane::keep_drag`], the same record a drag out of
//! the page makes), and the pasteboard holds one thing: bateri's own type with a number of 128
//! random bits that names the record ([`clipboard::write_pane_files`]). A paste uses the record
//! only if the pasteboard still holds that number **and** is the one the record was written to
//! (`changeCount`): any other copy since, in bateri or in another application, makes the record
//! nothing, and a number another process wrote is not a number this one made. No word of the
//! pasteboard is ever read as a path or a name.
//!
//! The paste of a record goes the way a drop of the files does ([`TerminalPane::take_pane_carry`]:
//! on one machine the programs lend the paths and the target moves or copies them, otherwise the
//! bytes cross by the handles), with the pane of the page that pastes allowed to be the one that
//! copied. What Finder copied is the files it names, given to the page as Finder's drop is.
//! **The newest copy wins**: a record that is not the pasteboard's present is dropped, and
//! the files Finder put there are the ones pasted.
//!
//! **Finder is offered the files as well** ([`crate::pane_offer`]): beside the token the pasteboard
//! is given file URLs, for the files that are on this Mac at once and for the others when they have
//! been fetched, and the record is then held to the change that wrote them. A paste of the record
//! never reads those URLs: they are Finder's.
//!
//! The record goes with the view that copied (its files are not there to be asked for), and with a
//! copy that replaces it.

use std::cell::RefCell;

use bt_shell_common::native_view::{Carry, CopyFiles, Payload, Point as PagePoint};
use objc2::MainThreadOnly as _;
use objc2_app_kit::{NSDragOperation, NSPasteboard};

use crate::carry::Origin;
use crate::clipboard;
use crate::pane::TerminalPane;
use crate::pane_carry::let_go;
use crate::pane_offer::{end_offers, fetched_copy};
use crate::view::dropped_paths;

/// What a page copied, as long as the pasteboard is the one that was written for it.
struct Copied {
    /// The token the pasteboard holds for it.
    token: String,
    /// The pane whose program the files are, and the drag its record of them is kept under (held
    /// until this record is let go of).
    pane: u64,
    drag: u64,
    carry: Carry,
    cut: bool,
    /// The pasteboard's change that wrote it.
    change: isize,
}

thread_local! {
    static COPIED: RefCell<Option<Copied>> = const { RefCell::new(None) };
}

/// The token of the record the process holds and the change of the pasteboard it is held to.
fn held_record() -> Option<(String, isize)> {
    COPIED.with_borrow(|held| {
        held.as_ref()
            .map(|copied| (copied.token.clone(), copied.change))
    })
}

/// The change of the pasteboard the record `token` was written at, where that is the record held.
pub(crate) fn copied_change(token: &str) -> Option<isize> {
    COPIED.with_borrow(|held| {
        held.as_ref()
            .filter(|copied| copied.token == token)
            .map(|copied| copied.change)
    })
}

/// The files of the record `token` were put on the pasteboard beside it: the record is held to the
/// change that wrote them. `false` where it is not the record held.
pub(crate) fn restamp(token: &str, change: isize) -> bool {
    COPIED.with_borrow_mut(|held| {
        held.as_mut()
            .filter(|copied| copied.token == token)
            .map(|copied| copied.change = change)
            .is_some()
    })
}

/// A token of 128 random bits, as 32 hex digits.
fn fresh_token() -> String {
    let mut bytes = [0u8; 16];
    // SAFETY: `arc4random_buf` fills the `bytes.len()` bytes it is given, which are there.
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl TerminalPane {
    /// The page of this pane copied (`cut`: cut) the files `copy` says: they are kept as a drag of
    /// the page's is, and the pasteboard is given the token that names them in place of what it
    /// held. What was copied before is let go of.
    pub(crate) fn copy_pane_files(&self, copy: CopyFiles) {
        let CopyFiles {
            id,
            files,
            cut,
            drag: page_drag,
        } = copy;
        let carry = Carry {
            payload: Payload::Text(String::new()),
            url: None,
            files,
            lends: true,
        };
        let Some((drag, _)) = self.keep_drag(id, page_drag, &carry) else {
            return;
        };
        let token = fresh_token();
        let board = NSPasteboard::generalPasteboard();
        let Some(change) = clipboard::write_pane_files(&board, &token) else {
            return;
        };
        // What the copy before it was offered to Finder as is thrown away with it: the files of
        // the old copy would be put on a pasteboard that is the new one's.
        end_offers(Some((self.lookup(), self.mtm())));
        self.finder_drops().borrow_mut().drags_mut().pin(drag);
        let files = carry.files.clone();
        let copied = Copied {
            token: token.clone(),
            pane: self.id(),
            drag,
            carry,
            cut,
            change,
        };
        let before = COPIED.with_borrow_mut(|held| held.replace(copied));
        if let Some(before) = before {
            self.let_go_of_copy(&before);
        }
        self.offer_to_finder(&token, drag, &files);
    }

    /// The page of this pane pastes (`Panel::Paste`): the newest thing on the pasteboard, which is
    /// the files a page copied where the pasteboard is as the record left it, and the files Finder
    /// (or another application) put there otherwise. Nothing is pasted where it holds neither.
    pub(crate) fn paste_pane_files(&self) {
        let board = NSPasteboard::generalPasteboard();
        let corner = PagePoint::new(0.0, 0.0);
        if let Some((origin, carry, cut)) = self.copied_on(&board) {
            // A copy of files of another machine that was fetched for Finder is on this Mac whole:
            // a pane that is not on the machine they came from reads them there, and does not ask
            // the program for them again.
            let fetched = (self.files_mode() == Some(true) && !self.on_machine_of(&origin.pane))
                .then(|| held_record().and_then(|(token, _)| fetched_copy(&token)))
                .flatten();
            if let Some(paths) = fetched {
                let paths: Vec<String> = paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                self.give_pasted(&paths);
                return;
            }
            // A cut moves where the two programs are on one machine and copies otherwise; a copy
            // always copies.
            let mask = if cut {
                NSDragOperation::Move | NSDragOperation::Copy
            } else {
                NSDragOperation::Copy
            };
            let moves = cut
                && self.carried_files_for(&origin, &carry, mask, true)
                    == Some(NSDragOperation::Move);
            let taken = self.take_carried(&origin, &carry, corner, mask, true);
            // Files that were moved are not where they were: a second paste would move what is not
            // there, so the cut is spent with the move, and the files that were offered to Finder
            // for it are not on the pasteboard any more.
            if taken && moves {
                let held = held_record();
                self.drop_copied();
                end_offers(Some((self.lookup(), self.mtm())));
                // Only where the pasteboard is still what the record left: a copy made while
                // the page was drained is the person's, and stays.
                let ours = held.is_some_and(|(token, change)| {
                    clipboard::read_pane_files(&board)
                        .is_some_and(|(said, now)| said == token && now == change)
                });
                if ours {
                    clipboard::clear_pane_files(&board);
                }
            }
            return;
        }
        let paths = dropped_paths(&board);
        if !paths.is_empty() {
            self.give_pasted(&paths);
        }
    }

    /// The pasteboard holds the record of files a page copied, and this pane pastes it ([`Self::paste_pane_files`]):
    /// `false` where it holds none (the files on it are another application's). The record is
    /// first wherever the pasteboard is read for files, because the files that were offered to
    /// Finder are on it too, and they are not what a cut moves.
    pub(crate) fn paste_copied_files(&self) -> bool {
        let board = NSPasteboard::generalPasteboard();
        if self.copied_on(&board).is_none() {
            return false;
        }
        self.paste_pane_files();
        true
    }

    /// The record the pasteboard holds, with the pane its files are of and whether they were cut:
    /// `None` (and the record let go of) where the pasteboard is no longer what it was written as,
    /// or the pane that copied is gone.
    fn copied_on(&self, board: &NSPasteboard) -> Option<(Origin, Carry, bool)> {
        let held = COPIED.with_borrow(|held| {
            held.as_ref().map(|copied| {
                (
                    copied.token.clone(),
                    copied.change,
                    copied.pane,
                    copied.drag,
                )
            })
        });
        let (token, change, pane, drag) = held?;
        let current = clipboard::read_pane_files(board)
            .is_some_and(|(said, now)| said == token && now == change);
        let source = (self.lookup())(self.mtm(), pane).filter(|_| current);
        let Some(source) = source else {
            self.drop_copied();
            return None;
        };
        COPIED.with_borrow(|held| {
            let copied = held.as_ref()?;
            Some((
                Origin {
                    pane: source,
                    drag: Some(drag),
                },
                copied.carry.clone(),
                copied.cut,
            ))
        })
    }

    /// The view of this pane ended: files it copied are not there to be asked for any more.
    pub(crate) fn copied_ended(&self) {
        let ours = COPIED.with_borrow(|held| held.as_ref().is_some_and(|c| c.pane == self.id()));
        if ours {
            self.drop_copied();
        }
    }

    fn drop_copied(&self) {
        if let Some(copied) = COPIED.with_borrow_mut(Option::take) {
            self.let_go_of_copy(&copied);
        }
    }

    /// The hold the pasteboard's record had of the drag of its files is let go of.
    fn let_go_of_copy(&self, copied: &Copied) {
        if let Some(source) = (self.lookup())(self.mtm(), copied.pane) {
            let_go(&source, copied.drag);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_128_random_bits_and_no_two_are_alike() {
        let (one, two) = (fresh_token(), fresh_token());
        assert_eq!(one.len(), 32);
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(one, two);
    }

    /// The pasteboard is never read for what is pasted, only for the token and the change that
    /// wrote it: the paste of a record uses the record's own files, and a pasteboard that is not as
    /// the record left it makes the record nothing.
    #[test]
    fn what_is_pasted_is_the_record_and_never_the_pasteboards_words() {
        let source = include_str!("pane_board.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("fn copied_on(").expect("the record's reader");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("said == token && now == change"), "{body}");
        assert!(!body.contains("dropped_paths") && !body.contains("clipboard::read("));
        let paste = &source[source.find("fn paste_pane_files(").expect("the paste")..];
        let paste = &paste[..paste.find("\n    }\n").expect("its end")];
        let record = paste.find("copied_on(").expect("the record first");
        let finder = paste.find("dropped_paths(").expect("Finder's files after");
        assert!(record < finder, "{paste}");
    }
}
