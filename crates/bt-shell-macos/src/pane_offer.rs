//! What a copy of files in a page (⌘C, ⌘X) is offered to **Finder** as (specification §9.8).
//!
//! Finder's Paste takes files and not the promise a drag takes, and a file URL that is made when it
//! is asked for is asked for at ⌘C, on the main thread, so no lazy provider is put on the
//! pasteboard (measured, 2026-12-15). What is put there is bateri's own record
//! ([`crate::pane_board`]), at once, and the files themselves beside it when they are on this Mac:
//!
//! - **files that are on this Mac** (the program of the pane proved it sees the folder bateri keeps
//!   for it, and the pane is not on a server) are lent by their program as a drop's are, and their
//!   paths are written when it has said them;
//! - **the others** (a server's, a container's, another machine's) are fetched from the program
//!   into a folder of this run's relay ([`relay_root`]), in the background, as a promise is written:
//!   the page shows the transfer in its own strip, with Stop. When all have come, **and the
//!   pasteboard is still the one the record was written to** (the token and the change), their
//!   paths are written beside the record. Until then Finder has nothing to paste.
//!
//! The paste of Finder is always a copy: a cut leaves its source, and Finder says nothing of what
//! it pasted. A pane of bateri that pastes the record asks the program as before, unless the files
//! are whole on this Mac and its machine is not theirs, and then reads them from here, from links
//! of its own to them ([`fetched_copy`]: what is read goes on being there when the copy is gone).
//!
//! The copy that was fetched is deleted when the pasteboard goes to another owner (looked at every
//! [`BOARD_LOOK`]), when another copy is made, and when bateri quits ([`end_offers`], which then
//! also takes what is on the pasteboard of it) — and not with the record: files that were written
//! beside it are still the pasteboard's while it is ours.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bt_shell_common::native_view::pane_carry::{LEND_WAIT, Lends, Lent};
use bt_shell_common::native_view::{CarryFile, Ending, Settle, dropped_names};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::NSPasteboard;

use crate::clipboard;
use crate::pane::{PaneLookup, TerminalPane};
use crate::pane_board::{copied_change, restamp};
use crate::pane_carry::{fresh_number, let_go, relay_root};

/// How often the pasteboard is looked at while a copy is on it that bateri keeps files for.
const BOARD_LOOK: Duration = Duration::from_secs(2);

/// Where one file of the copy stands.
#[derive(Debug, PartialEq, Eq)]
enum Slot {
    /// Nothing is offered of it: its name leaves nothing to call it by.
    Skipped,
    /// Its program was asked where it is, and has not said.
    Asked,
    /// On this Mac, where its program said it is.
    Lent(PathBuf),
    /// Being written into the offer's folder by its program, to the place `.0` names.
    Fetching(Option<String>),
    /// In the offer's folder.
    Fetched(PathBuf),
    /// It did not come.
    Failed,
}

/// A copy on its way to being pasteable by Finder.
struct Offer {
    number: u64,
    /// The token of the record it is the files of.
    token: String,
    /// The pane whose program the files are, and the drag it keeps them under (the offer holds it
    /// until it is settled or ended).
    source: u64,
    drag: u64,
    /// The name each file is called by in the folder it is fetched into, in the order of the files.
    names: Vec<Option<String>>,
    slots: Vec<Slot>,
    /// What the program was asked for, while it is waited for.
    lends: Option<Lends>,
    /// The folder the files that are fetched are written into.
    dir: Option<PathBuf>,
}

impl Offer {
    /// Nothing is waited for any more: every answer is in and every file has come or has not.
    fn settled(&self) -> bool {
        self.lends.is_none()
            && !self
                .slots
                .iter()
                .any(|slot| matches!(slot, Slot::Asked | Slot::Fetching(_)))
    }

    /// Where the files are, in their order: `None` where one did not come (Finder is not given
    /// some of what was copied) or nothing is offered.
    fn paths(&self) -> Option<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for slot in &self.slots {
            match slot {
                Slot::Skipped => {}
                Slot::Lent(path) | Slot::Fetched(path) => paths.push(path.clone()),
                Slot::Asked | Slot::Fetching(_) | Slot::Failed => return None,
            }
        }
        (!paths.is_empty()).then_some(paths)
    }

    /// Every file that is offered was fetched: the copy is whole in the offer's folder.
    fn fetched_all(&self) -> bool {
        self.dir.is_some()
            && self
                .slots
                .iter()
                .all(|slot| matches!(slot, Slot::Skipped | Slot::Fetched(_)))
    }
}

/// What the pasteboard was given of a copy, and where it is, for as long as the pasteboard is ours.
struct Cache {
    token: String,
    /// The change of the pasteboard that wrote the files: it is ours while it is this.
    change: isize,
    /// The folder the files were fetched into, deleted with the cache.
    dir: Option<PathBuf>,
    /// Every file is in `dir`.
    fetched: bool,
    paths: Vec<PathBuf>,
}

thread_local! {
    static OFFERS: RefCell<Vec<Offer>> = const { RefCell::new(Vec::new()) };
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
    /// The folders of links that panes read a fetched copy by: deleted when bateri quits, not
    /// before (a program may be reading them still).
    static LINKED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

impl TerminalPane {
    /// Whether the files of this pane's program are on this Mac: it proved that it sees the folder
    /// bateri keeps for it (§8.11), which bateri keeps (one this Mac's), and the pane is not on a
    /// server's account.
    fn files_are_on_this_mac(&self) -> bool {
        self.server_target().is_none()
            && self.carry_stage().is_some()
            && self
                .session()
                .and_then(|session| session.here_said())
                .is_some_and(|said| said.stage)
    }

    /// The page of this pane copied `files`, which the record `token` names and the drag `drag`
    /// keeps: they are offered to Finder as the module says.
    pub(crate) fn offer_to_finder(&self, token: &str, drag: u64, files: &[CarryFile]) {
        let names = dropped_names(files);
        if names.iter().all(Option::is_none) {
            return;
        }
        let here = self.files_are_on_this_mac();
        let handles: Vec<Option<String>> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                (here && name.is_some())
                    .then(|| self.ask_lend(drag, index))
                    .flatten()
            })
            .collect();
        // A copy made while the page was asked (it is drained under the asking, and may deliver
        // the next copy) is the pasteboard's now: this one is not.
        if copied_change(token).is_none() {
            if let Some(session) = self.session() {
                for handle in handles.iter().flatten() {
                    session.forget_lend(handle);
                }
            }
            return;
        }
        let slots = names
            .iter()
            .map(|name| {
                if name.is_some() {
                    Slot::Asked
                } else {
                    Slot::Skipped
                }
            })
            .collect();
        let lends = Lends::new(handles, Instant::now() + LEND_WAIT);
        let complete = lends.complete();
        let number = fresh_number();
        // The offer's own hold of the drag, let go of where it ends.
        self.finder_drops().borrow_mut().drags_mut().pin(drag);
        OFFERS.with_borrow_mut(|offers| {
            offers.push(Offer {
                number,
                token: token.to_owned(),
                source: self.id(),
                drag,
                names,
                slots,
                lends: Some(lends),
                dir: None,
            });
        });
        watch_board(self.lookup(), token.to_owned());
        if complete {
            self.offer_lent(number);
            return;
        }
        let (id, lookup) = (self.id(), self.lookup());
        if let Ok(when) = DispatchTime::try_from(LEND_WAIT + Duration::from_millis(50)) {
            // The error arm is not represented: the offer is then settled with the pane's end.
            let _ = DispatchQueue::main().after(when, move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.offer_lent(number);
                }
            });
        }
    }

    /// The program of this pane said where the file `handle` stands for is, which a copy that is
    /// offered to Finder asked: `false` where no offer waits for it (a drop's is).
    pub(crate) fn offer_lend_arrived(&self, handle: &str, path: &str, mark: &str) -> bool {
        let found = OFFERS.with_borrow_mut(|offers| {
            let offer = offers.iter_mut().find(|offer| {
                offer.source == self.id()
                    && offer
                        .lends
                        .as_ref()
                        .is_some_and(|lends| lends.waiting().iter().any(|asked| asked == handle))
            })?;
            let lends = offer.lends.as_mut()?;
            lends.lent(
                handle,
                Lent {
                    path: path.to_owned(),
                    mark: mark.to_owned(),
                },
            );
            Some(lends.complete().then_some(offer.number))
        });
        let Some(complete) = found else {
            return false;
        };
        if let Some(number) = complete {
            self.offer_lent(number);
        }
        true
    }

    /// What the program said of where the files are is in, or the time for it is over: what is
    /// lent is offered by its path, and the rest is fetched.
    fn offer_lent(&self, number: u64) {
        let step = OFFERS.with_borrow_mut(|offers| {
            let offer = offers.iter_mut().find(|offer| offer.number == number)?;
            let lends = offer.lends.take()?;
            let waiting = lends.waiting();
            for (slot, lent) in offer.slots.iter_mut().zip(lends.into_lent()) {
                // What is written on the pasteboard is a path that is there, said in full: a program
                // that lends another is fetched from instead.
                if matches!(slot, Slot::Asked)
                    && let Some(lent) = lent
                {
                    let path = PathBuf::from(lent.path);
                    if path.is_absolute() && std::fs::symlink_metadata(&path).is_ok() {
                        *slot = Slot::Lent(path);
                    }
                }
            }
            let wanted: Vec<(usize, String)> = offer
                .slots
                .iter()
                .zip(&offer.names)
                .enumerate()
                .filter_map(|(index, (slot, name))| {
                    (*slot == Slot::Asked)
                        .then(|| name.clone().map(|name| (index, name)))
                        .flatten()
                })
                .collect();
            Some((waiting, offer.drag, wanted))
        });
        let Some((waiting, drag, wanted)) = step else {
            return;
        };
        if let Some(session) = self.session() {
            for handle in waiting {
                session.forget_lend(&handle);
            }
        }
        if wanted.is_empty() {
            self.offer_settled(number);
            return;
        }
        let dir = relay_root()
            .map(|root| root.join(format!("offer-{number}")))
            .filter(|dir| std::fs::create_dir_all(dir).is_ok());
        let Some(dir) = dir else {
            for (index, _) in wanted {
                self.offer_fetched(number, index, None);
            }
            return;
        };
        OFFERS.with_borrow_mut(|offers| {
            if let Some(offer) = offers.iter_mut().find(|offer| offer.number == number) {
                offer.dir = Some(dir.clone());
                for (index, _) in &wanted {
                    offer.slots[*index] = Slot::Fetching(None);
                }
            }
        });
        let (id, lookup) = (self.id(), self.lookup());
        for (index, name) in wanted {
            let landing = dir.join(&name);
            let at = landing.clone();
            let settle = Settle::new(move |ending| {
                DispatchQueue::main().exec_async(move || {
                    // audit: a block running on the main queue is by definition on the main thread.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    if let Some(pane) = lookup(mtm, id) {
                        let arrived = matches!(ending, Ending::Done).then_some(at);
                        pane.offer_fetched(number, index, arrived);
                    }
                });
            });
            let place = self.deliver_for_finder(drag, index, landing, settle);
            // The page that was told is drained, and what it delivers may be a copy that ended
            // this offer: the place that was made for it is given up, and no more are asked for.
            let alive = OFFERS.with_borrow_mut(|offers| {
                let Some(offer) = offers.iter_mut().find(|offer| offer.number == number) else {
                    return false;
                };
                if let Some(Slot::Fetching(handle)) = offer.slots.get_mut(index) {
                    handle.clone_from(&place);
                }
                true
            });
            if !alive {
                if let Some(place) = place {
                    self.give_up_delivery(&place);
                }
                break;
            }
        }
    }

    /// The file `index` of the offer `number` has come (`Some`, where) or has not.
    fn offer_fetched(&self, number: u64, index: usize, arrived: Option<PathBuf>) {
        let settled = OFFERS.with_borrow_mut(|offers| {
            let offer = offers.iter_mut().find(|offer| offer.number == number)?;
            *offer.slots.get_mut(index)? = match arrived {
                Some(path) => Slot::Fetched(path),
                None => Slot::Failed,
            };
            Some(offer.settled())
        });
        if settled == Some(true) {
            self.offer_settled(number);
        }
    }

    /// Every file of the offer `number` has come or has not: where all have, and the pasteboard is
    /// still the one the record was written to **and still holds its token** (a copy since, here or
    /// in another application, makes these files nobody's), the files are put on it beside the
    /// record, which is held to the change that wrote them. Otherwise what was fetched is deleted.
    fn offer_settled(&self, number: u64) {
        let offer = OFFERS.with_borrow_mut(|offers| {
            let at = offers.iter().position(|offer| offer.number == number)?;
            Some(offers.remove(at))
        });
        let Some(offer) = offer else {
            return;
        };
        let_go(self, offer.drag);
        let board = NSPasteboard::generalPasteboard();
        let paths = offer.paths();
        let written = paths.as_deref().and_then(|paths| {
            let change = copied_change(&offer.token)?;
            let ours = clipboard::read_pane_files(&board)
                .is_some_and(|(said, now)| said == offer.token && now == change);
            if !ours {
                return None;
            }
            let (now, with_files) =
                clipboard::write_pane_files_and_paths(&board, &offer.token, paths)?;
            restamp(&offer.token, now).then_some((now, with_files))
        });
        // Where the system took no files the record alone is on the pasteboard, and what was
        // fetched has no one to be for.
        let (Some((change, true)), Some(paths)) = (written, paths) else {
            if let Some(dir) = offer.dir {
                remove_later(dir);
            }
            return;
        };
        let cache = Cache {
            token: offer.token.clone(),
            change,
            dir: offer.dir.clone(),
            fetched: offer.fetched_all(),
            paths,
        };
        if let Some(before) = CACHE.with_borrow_mut(|held| held.replace(cache))
            && let Some(dir) = before.dir
        {
            remove_later(dir);
        }
    }
}

/// A folder is deleted off the main thread: a copy of many files is many to delete.
fn remove_later(dir: PathBuf) {
    std::thread::spawn(move || {
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// `from` is linked to `to`, a folder with the folders in it made again and the files in them
/// linked (one disk: the files are not copied, and are there while a link is).
fn link_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            link_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
    } else {
        std::fs::hard_link(from, to)
    }
}

/// The files of the copy `token` when they were all fetched into this Mac and are still on the
/// pasteboard: where a pane that is not on their machine reads them, in their order. They are
/// links of the paste's own (the fetched copy is deleted with the pasteboard, which may be while
/// a program reads them), deleted when bateri quits. `None` where there are none or they could
/// not be linked: the program is asked for them as before.
pub(crate) fn fetched_copy(token: &str) -> Option<Vec<PathBuf>> {
    let paths = CACHE.with_borrow(|held| {
        held.as_ref()
            .filter(|cache| cache.token == token && cache.fetched)
            .map(|cache| cache.paths.clone())
    })?;
    let dir = relay_root()?.join(format!("paste-{}", fresh_number()));
    std::fs::create_dir_all(&dir).ok()?;
    LINKED.with_borrow_mut(|linked| linked.push(dir.clone()));
    let mut made = Vec::new();
    for path in &paths {
        let to = dir.join(path.file_name()?);
        link_tree(path, &to).ok()?;
        made.push(to);
    }
    Some(made)
}

/// What was offered to Finder is let go of: the offers that are on their way are given up (the
/// programs that write for them are told, and what they wrote is deleted) and the copy that was
/// fetched is deleted. `by` finds the panes to tell; where bateri quits it is `None`, since the
/// programs end with it: what is deleted is then deleted at once, what the pasteboard was given
/// of it is taken off it, and the links panes read by go too.
pub(crate) fn end_offers(by: Option<(PaneLookup, MainThreadMarker)>) {
    end_matching(by, None);
}

/// [`end_offers`] for the copy `only` names, or for every one.
fn end_matching(by: Option<(PaneLookup, MainThreadMarker)>, only: Option<&str>) {
    let this = |token: &str| only.is_none_or(|only| only == token);
    let (ended, kept): (Vec<Offer>, Vec<Offer>) = OFFERS
        .with_borrow_mut(std::mem::take)
        .into_iter()
        .partition(|offer| this(&offer.token));
    OFFERS.with_borrow_mut(|offers| offers.extend(kept));
    let cache = CACHE.with_borrow_mut(|held| {
        if held.as_ref().is_some_and(|cache| this(&cache.token)) {
            held.take()
        } else {
            None
        }
    });
    let quitting = by.is_none();
    let remove = |dir: PathBuf| {
        if quitting {
            let _ = std::fs::remove_dir_all(dir);
        } else {
            remove_later(dir);
        }
    };
    for offer in ended {
        let source = by.and_then(|(lookup, mtm)| lookup(mtm, offer.source));
        if let Some(source) = &source {
            for slot in &offer.slots {
                if let Slot::Fetching(Some(place)) = slot {
                    source.give_up_delivery(place);
                }
            }
            if let (Some(lends), Some(session)) = (&offer.lends, source.session()) {
                for handle in lends.waiting() {
                    session.forget_lend(&handle);
                }
            }
            let_go(source, offer.drag);
        }
        if let Some(dir) = offer.dir {
            remove(dir);
        }
    }
    if let Some(cache) = cache
        && let Some(dir) = cache.dir
    {
        // Files that are about to be gone are not left on a pasteboard that is still ours.
        let board = NSPasteboard::generalPasteboard();
        if quitting && board.changeCount() == cache.change {
            clipboard::clear_pane_files(&board);
        }
        remove(dir);
    }
    if quitting {
        for dir in LINKED.with_borrow_mut(std::mem::take) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Looks at the pasteboard after [`BOARD_LOOK`] while the copy `token` has files offered or a
/// copy that was fetched on it: where it has gone to another owner, they are let go of. A copy
/// that has no files of its own to delete (the files are the person's, lent) is not looked at.
fn watch_board(lookup: PaneLookup, token: String) {
    let Ok(when) = DispatchTime::try_from(BOARD_LOOK) else {
        return;
    };
    // The error arm is not represented: the files are then let go of by the next copy or at quit.
    let _ = DispatchQueue::main().after(when, move || {
        // audit: a block running on the main queue is by definition on the main thread.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        let held = CACHE.with_borrow(|held| {
            held.as_ref()
                .filter(|cache| cache.token == token && cache.dir.is_some())
                .map(|cache| cache.change)
        });
        let live = held.is_some()
            || OFFERS.with_borrow(|offers| offers.iter().any(|offer| offer.token == token));
        if !live {
            return;
        }
        let change = copied_change(&token).or(held);
        if change.is_some_and(|change| NSPasteboard::generalPasteboard().changeCount() == change) {
            watch_board(lookup, token);
        } else {
            end_matching(Some((lookup, mtm)), Some(&token));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(slots: Vec<Slot>, dir: bool) -> Offer {
        Offer {
            number: 1,
            token: "t".to_owned(),
            source: 1,
            drag: 1,
            names: vec![None; slots.len()],
            slots,
            lends: None,
            dir: dir.then(|| PathBuf::from("/d")),
        }
    }

    /// Finder is given every file that was copied or none of them: a paste of some of what was
    /// copied, with nothing said of the rest, is worse than no paste.
    #[test]
    fn finder_is_given_all_the_files_of_a_copy_in_their_order_or_none() {
        let whole = offer(
            vec![
                Slot::Fetched("/d/b".into()),
                Slot::Skipped,
                Slot::Lent("/x/a".into()),
            ],
            true,
        );
        assert!(whole.settled());
        assert_eq!(
            whole.paths(),
            Some(vec![PathBuf::from("/d/b"), PathBuf::from("/x/a")])
        );
        assert!(!whole.fetched_all(), "a lent file is not in the folder");
        let broken = offer(vec![Slot::Fetched("/d/b".into()), Slot::Failed], true);
        assert!(broken.settled());
        assert_eq!(broken.paths(), None);
        assert_eq!(offer(vec![Slot::Skipped], true).paths(), None);
    }

    /// A copy that is not settled is waited for: a program that has not said where its file is, and
    /// a file that is being written.
    #[test]
    fn an_offer_waits_for_every_answer_and_every_file() {
        assert!(!offer(vec![Slot::Asked], false).settled());
        assert!(!offer(vec![Slot::Fetching(None)], true).settled());
        let mut waiting = offer(vec![Slot::Skipped], false);
        waiting.lends = Some(Lends::new(vec![None], Instant::now()));
        assert!(!waiting.settled());
        assert!(offer(vec![Slot::Fetched("/d/a".into())], true).fetched_all());
        assert!(!offer(vec![Slot::Fetched("/d/a".into())], false).fetched_all());
    }

    /// The page is drained under the asking for paths and under the telling of a place, and what it
    /// delivers may be the next copy: an offer whose record is gone is not made, a place that was
    /// made for an offer that ended is given up, and a path a program lent is one that is there.
    /// Source scans, because a pane needs a window server.
    #[test]
    fn a_copy_that_was_made_while_the_page_was_asked_is_not_offered_and_its_places_are_given_up() {
        let source = include_str!("pane_offer.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let offer = body("    pub(crate) fn offer_to_finder(");
        let guard = offer
            .find("copied_change(token).is_none()")
            .expect("the guard");
        assert!(offer.find(".ask_lend(").expect("asked") < guard, "{offer}");
        assert!(
            guard < offer.find("OFFERS.with_borrow_mut").expect("kept"),
            "{offer}"
        );
        let lent = body("    fn offer_lent(");
        assert!(
            lent.contains("path.is_absolute()") && lent.contains("symlink_metadata(&path)"),
            "{lent}"
        );
        let told = lent.find("deliver_for_finder(").expect("the place");
        assert!(lent[told..].contains("give_up_delivery(&place)"), "{lent}");
    }

    /// What a program reads of a fetched copy is its own links: they are there when the copy is
    /// deleted, with the folders made again and every file with the bytes it had.
    #[test]
    fn a_fetched_copy_is_read_by_links_that_outlive_it() {
        let root = std::env::temp_dir().join(format!("bateri-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(from.join("folder/inner")).expect("folders");
        std::fs::write(from.join("folder/inner/a.txt"), "bytes").expect("a file");
        std::fs::write(from.join("b.txt"), "b").expect("a file");
        std::fs::create_dir_all(&to).expect("the links' folder");
        link_tree(&from.join("folder"), &to.join("folder")).expect("a folder");
        link_tree(&from.join("b.txt"), &to.join("b.txt")).expect("a file");
        std::fs::remove_dir_all(&from).expect("the copy is deleted");
        assert_eq!(
            std::fs::read_to_string(to.join("folder/inner/a.txt")).expect("still there"),
            "bytes"
        );
        assert_eq!(
            std::fs::read_to_string(to.join("b.txt")).expect("still there"),
            "b"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Source scans, because a pane needs a window server. The files are put on the pasteboard only
    /// where it still holds this record's token **and** the change it was written at (a copy since
    /// is another's: an old fetch must never write its files over a newer copy), and the record is
    /// held to the change that wrote them.
    #[test]
    fn files_are_put_beside_the_record_only_where_the_pasteboard_is_still_its() {
        let source = include_str!("pane_offer.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("fn offer_settled(").expect("the settling");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        let checked = body
            .find("said == offer.token && now == change")
            .expect("held");
        let written = body.find("write_pane_files_and_paths(").expect("written");
        assert!(checked < written, "{body}");
        assert!(body.contains("copied_change(&offer.token)"), "{body}");
        assert!(body.contains("restamp(&offer.token, now)"), "{body}");
        // What is fetched is deleted where it is not put on the pasteboard.
        assert!(body.contains("remove_later(dir)"), "{body}");
    }

    /// What was fetched lives with the pasteboard and not with the record: the record is let go of
    /// where its view ends or a cut is spent, the files beside it are still Finder's to paste. It
    /// is let go of by a new copy, at quit and where the pasteboard has gone to another.
    #[test]
    fn the_fetched_copy_lives_with_the_pasteboard_and_not_with_the_record() {
        let board = include_str!("pane_board.rs");
        let board = &board[..board.find("#[cfg(test)]").unwrap_or(board.len())];
        let end = |name: &str| {
            let at = board.find(name).unwrap_or_else(|| panic!("{name}"));
            &board[at..at + board[at..].find("\n    }\n").expect("its end")]
        };
        assert!(!end("    fn drop_copied(").contains("end_offers"));
        assert!(!end("    fn let_go_of_copy(").contains("end_offers"));
        let copy = end("    pub(crate) fn copy_pane_files(");
        let ended = copy
            .find("end_offers(")
            .expect("a new copy ends the old offers");
        let written = copy.find("write_pane_files(").expect("the new record");
        assert!(written < ended, "{copy}");
        let app = include_str!("app.rs");
        let at = app.find("fn will_terminate(").expect("the quit");
        let quit = &app[at..at + app[at..].find("\n        }\n").expect("its end")];
        assert!(quit.contains("end_offers(None)"), "{quit}");
        let watched = include_str!("pane_offer.rs");
        let watched = &watched[watched.find("fn watch_board(").expect("the watch")..];
        assert!(watched.contains("changeCount() == change"));
        // Only the copy that was looked at is let go of: the next copy's offers are its own.
        assert!(watched.contains("end_matching(Some((lookup, mtm)), Some(&token))"));
    }

    /// The paste of the record is first wherever the pasteboard is read for files: the files that
    /// were put beside it are on the pasteboard as Finder's are, and a paste that took them for
    /// Finder's would copy what a cut moves.
    #[test]
    fn a_paste_reads_the_record_before_the_files_that_are_beside_it() {
        let view = include_str!("view.rs");
        let at = view.find("fn paste_files(").expect("the page's paste");
        let body = &view[at..at + view[at..].find("\n    }\n").expect("its end")];
        let record = body.find("paste_copied_files()").expect("the record first");
        let files = body.find("dropped_paths(board)").expect("the files after");
        assert!(record < files, "{body}");
        let board = include_str!("pane_board.rs");
        let paste = &board[board.find("fn paste_pane_files(").expect("the paste")..];
        let paste = &paste[..paste.find("\n    }\n").expect("its end")];
        // A copy fetched for Finder is read where it is only by a pane that is not on the
        // machine the files came from: on theirs the program takes them where they are.
        let fetched = paste.find("fetched_copy(").expect("the fetched copy");
        assert!(
            paste[..fetched].contains("!self.on_machine_of(&origin.pane)"),
            "{paste}"
        );
    }

    /// The files of this Mac are lent by their program and nothing else is read as a path: the
    /// proof is the one a drop to a terminal is given by, and a pane on a server is never this Mac.
    #[test]
    fn only_a_program_that_proved_it_is_on_this_mac_is_asked_for_paths() {
        let source = include_str!("pane_offer.rs");
        let at = source.find("fn files_are_on_this_mac(").expect("the proof");
        let body = &source[at..at + source[at..].find("\n    }\n").expect("its end")];
        assert!(body.contains("server_target().is_none()"), "{body}");
        assert!(body.contains("said.stage"), "{body}");
        assert!(!body.contains("on_machine_of"), "{body}");
    }
}
