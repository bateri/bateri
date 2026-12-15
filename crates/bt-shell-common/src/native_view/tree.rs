//! The tree of a folder that crosses from one pane to another, **as it is built** (specification
//! §8.14).
//!
//! The pane that carries the folder has its program build it as it builds one for an application
//! (§8.12, [`super::folders`]): an entry at a time, the files by writes. The pane the folder goes to
//! has its program list it a page at a time and open the files of it (§8.14). What joins the two
//! is a [`Tree`]: the entries as the source made them, in its order (a folder before what is in
//! it), each file a [`Stream`] of a part in the tree's own folder on this Mac, which the target
//! reads as the source writes it. Nothing waits for the folder to be whole: the first page of
//! the listing is the first entries made, and a `list` that has no entry to give waits for the
//! source to make one (or to say it is done).
//!
//! **What the source could not send** (`finish.left`) is said with the last page, as the host of a
//! folder the person gave says what it left out; **the end** is said only once the source has
//! finished, so that a folder that will fail is never taken for a whole one.
//!
//! The memory of the tree is what is not listed yet and the files of the last page: a page
//! after it forgets the page before (the files of it that were never opened are not wanted, and the
//! writer is told, so that what it still sends of them is not kept).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bt_core::pencere::{FolderPage, Left, Listed, ReadError};

use super::files::lock;
use super::reading::{MOST_ENTRIES, MOST_LEFT, cost};
use super::relay::{Link, Stream};

/// How many entries the source may have made that the target has not been told of before its next one waits: a
/// target that lists slowly (or never) does not make the terminal keep a tree of any size in the process.
pub const MOST_PENDING: usize = 10_000;

/// What a `list` of a folder in the making comes to.
pub(super) enum Listing {
    /// A page, which may be the last.
    Page(FolderPage),
    /// None yet: the source has made nothing more and is not done.
    Wait,
    Failed(ReadError),
}

enum End {
    /// The source is still building it.
    Open,
    /// The source says it is whole, and what it did not send.
    Finished(Vec<Left>),
    /// It will not be whole (the source gave it up, or ended).
    Broken,
}

enum What {
    Folder,
    Link(String),
    File(Arc<Stream>),
}

struct Item {
    path: String,
    what: What,
}

struct State {
    /// What the source made and the target has not been told of.
    pending: VecDeque<Item>,
    /// The paths of `pending`, so that one path is not made twice before the target is told of it: two
    /// entries of one path would be one in the page the target reads.
    waiting: HashSet<String>,
    /// The folders the target is told of or will be, so that a file is never told before the folders it is in.
    folders: HashSet<String>,
    /// The files of the page told last, by their path, and whether each was opened.
    page: HashMap<String, (Arc<Stream>, bool)>,
    /// How many files were made, to name their parts.
    made: u64,
    /// The files whose writer has not said they are whole: what is not whole when the tree fails
    /// is told it will not be.
    unfinished: Vec<Arc<Stream>>,
    /// How long `unfinished` was when it was last looked through for files that are whole.
    looked: usize,
    end: End,
    discarded: bool,
}

/// A folder that crosses from one pane's program to another's, as the first builds it.
pub struct Tree {
    link: Arc<Link>,
    /// The folder of this Mac the parts of the files are in, and the rest of what the folder was
    /// built with: removed with the tree.
    store: PathBuf,
    state: Mutex<State>,
}

impl Tree {
    /// A tree whose files are parts in `store`, which is made and is removed with the tree.
    #[must_use]
    pub fn new(store: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            link: Link::new(),
            store,
            state: Mutex::new(State {
                pending: VecDeque::new(),
                waiting: HashSet::new(),
                folders: HashSet::new(),
                page: HashMap::new(),
                made: 0,
                unfinished: Vec::new(),
                looked: 0,
                end: End::Open,
                discarded: false,
            }),
        })
    }

    /// What the files of the tree share: how much is written and not read, and who is told.
    #[must_use]
    pub fn link(&self) -> &Arc<Link> {
        &self.link
    }

    /// Where the tree's files are kept.
    #[must_use]
    pub fn store(&self) -> &std::path::Path {
        &self.store
    }

    /// How many bytes are written and not yet read of the files of the tree: what the source's next
    /// file is held for while it is [`super::WINDOW`] or more.
    #[must_use]
    pub fn unread(&self) -> u64 {
        self.link.unread()
    }

    /// How many entries the source made that the target has not been told of: what the source's next
    /// entry waits for while it is [`MOST_PENDING`] or more.
    #[must_use]
    pub fn pending(&self) -> usize {
        lock(&self.state).pending.len()
    }

    /// Whether the folder is still being built: the source may make entries, and what is made is told.
    #[must_use]
    pub fn is_open(&self) -> bool {
        let state = lock(&self.state);
        !state.discarded && matches!(state.end, End::Open)
    }

    /// The source made the folder `parts`.
    pub(super) fn add_folder(&self, parts: &[String]) -> bool {
        self.add(parts, What::Folder).is_some()
    }

    /// The source made the link `parts`, which points at `target`.
    pub(super) fn add_link(&self, parts: &[String], target: &str) -> bool {
        self.add(parts, What::Link(target.to_owned())).is_some()
    }

    /// The source made the file `parts`: the stream it is read as it is written by, `None` where the
    /// tree is over.
    pub(super) fn add_file(&self, parts: &[String]) -> Option<Arc<Stream>> {
        let (stream, path) = {
            let mut state = lock(&self.state);
            if state.discarded || !matches!(state.end, End::Open) {
                return None;
            }
            let path = parts.join("/");
            if state.waiting.contains(&path) || state.page.contains_key(&path) {
                return None;
            }
            let part = self.store.join(format!("f{}", state.made));
            state.made += 1;
            let stream = Stream::of_unknown_size(part, Arc::clone(&self.link));
            // The files that are whole are not looked for at each file: the list is looked through
            // when it has doubled.
            if state.unfinished.len() >= state.looked * 2 + 64 {
                state.unfinished.retain(|stream| !stream.is_whole());
                state.looked = state.unfinished.len();
            }
            state.unfinished.push(Arc::clone(&stream));
            (stream, parts)
        };
        if self.add(path, What::File(Arc::clone(&stream))).is_none() {
            stream.fail();
            return None;
        }
        Some(stream)
    }

    /// Tells the target of the entry at `parts`, after the folders it is in that it was not told of.
    fn add(&self, parts: &[String], what: What) -> Option<()> {
        {
            let mut state = lock(&self.state);
            if state.discarded || !matches!(state.end, End::Open) {
                return None;
            }
            let path = parts.join("/");
            // A folder the target is told of already (a file of it came first) is made, not made twice.
            if matches!(what, What::Folder) && state.folders.contains(&path) {
                return Some(());
            }
            if state.waiting.contains(&path) || state.page.contains_key(&path) {
                return None;
            }
            for end in 1..parts.len() {
                let folder = parts[..end].join("/");
                if state.folders.insert(folder.clone()) {
                    state.waiting.insert(folder.clone());
                    state.pending.push_back(Item {
                        path: folder,
                        what: What::Folder,
                    });
                }
            }
            if matches!(what, What::Folder) {
                state.folders.insert(path.clone());
            }
            state.waiting.insert(path.clone());
            state.pending.push_back(Item { path, what });
        }
        self.link.wake_reader();
        Some(())
    }

    /// The source says the folder is whole, and what it did not send.
    pub(super) fn finish(&self, left: Vec<Left>) {
        let unfinished = {
            let mut state = lock(&self.state);
            if matches!(state.end, End::Open) {
                state.end = End::Finished(left);
            }
            std::mem::take(&mut state.unfinished)
        };
        // A file the source made and never said was whole is not: what waits for it is told it is gone.
        for stream in unfinished {
            stream.fail();
        }
        self.link.wake_reader();
    }

    /// The folder will not be whole: what waits for it is told so, and so are the files that are not.
    pub fn fail(&self) {
        let unfinished = {
            let mut state = lock(&self.state);
            if matches!(state.end, End::Open) {
                state.end = End::Broken;
            }
            std::mem::take(&mut state.unfinished)
        };
        for stream in unfinished {
            stream.fail();
        }
        self.link.wake_reader();
    }

    /// Nobody wants the folder any more: what is of it is deleted, and what waits for it is told it
    /// is gone.
    pub fn discard(&self) {
        let (pending, page, unfinished) = {
            let mut state = lock(&self.state);
            state.discarded = true;
            state.end = End::Broken;
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.page),
                std::mem::take(&mut state.unfinished),
            )
        };
        for item in pending {
            if let What::File(stream) = item.what {
                stream.forgo();
            }
        }
        for (_, (stream, _)) in page {
            stream.forgo();
        }
        for stream in unfinished {
            stream.fail();
            stream.forgo();
        }
        let _ = fs::remove_dir_all(&self.store);
        self.link.wake_reader();
    }

    /// The next page of the entries, at most `budget` bytes of what the session writes of it.
    pub(super) fn list(&self, budget: usize) -> Listing {
        let mut state = lock(&self.state);
        if state.discarded {
            return Listing::Failed(ReadError::Gone);
        }
        // The files of the page before that were not opened are not wanted.
        for (_, (stream, opened)) in std::mem::take(&mut state.page) {
            if !opened {
                stream.forgo();
            }
        }
        // What was pending is told by this page or the next, and what the source waits on is lighter.
        // A tree that will not be whole says so at once: what the target takes of a folder that
        // fails is never taken for the folder.
        if matches!(state.end, End::Broken) {
            return Listing::Failed(ReadError::Io);
        }
        // What is said of left-out entries is kept a quarter of the page to itself.
        let room = budget.saturating_sub(budget / 4);
        let mut entries = Vec::new();
        let mut used = 0;
        while used < room && entries.len() < MOST_ENTRIES {
            let Some(item) = state.pending.pop_front() else {
                break;
            };
            state.waiting.remove(&item.path);
            used += cost(&item.path);
            match item.what {
                What::Folder => entries.push(Listed {
                    path: item.path,
                    kind: "folder".to_owned(),
                    size: None,
                    target: None,
                }),
                What::Link(target) => {
                    used += cost(&target);
                    entries.push(Listed {
                        path: item.path,
                        kind: "link".to_owned(),
                        size: None,
                        target: Some(target),
                    });
                }
                What::File(stream) => {
                    // A length is said only of a file that is whole: the host does not know the
                    // length of one that is still being written.
                    let size = stream.is_whole().then(|| stream.size());
                    state.page.insert(item.path.clone(), (stream, false));
                    entries.push(Listed {
                        path: item.path,
                        kind: "file".to_owned(),
                        size,
                        target: None,
                    });
                }
            }
        }
        let last = state.pending.is_empty() && matches!(state.end, End::Finished(_));
        if entries.is_empty() && !last {
            return Listing::Wait;
        }
        let popped = !entries.is_empty();
        let left = match &state.end {
            End::Finished(left) if last => {
                let mut total = 0;
                let mut said: Vec<Left> = left
                    .iter()
                    .filter(|each| {
                        total += cost(&each.path) + each.reason.len();
                        total <= budget / 4
                    })
                    .cloned()
                    .collect();
                said.truncate(MOST_LEFT);
                said
            }
            _ => Vec::new(),
        };
        drop(state);
        // The source's next entry may have waited for the room this page made.
        if popped {
            self.link.wake_writer();
        }
        Listing::Page(FolderPage {
            entries,
            end: last,
            left,
        })
    }

    /// The file at `parts` of the page told last, open: its stream, and its length where it is
    /// known (the file is whole).
    pub(super) fn open(&self, parts: &[String]) -> Result<(Arc<Stream>, Option<u64>), ReadError> {
        let mut state = lock(&self.state);
        if state.discarded {
            return Err(ReadError::Gone);
        }
        let Some((stream, opened)) = state.page.get_mut(&parts.join("/")) else {
            return Err(ReadError::Gone);
        };
        if stream.is_forgone() {
            return Err(ReadError::Gone);
        }
        *opened = true;
        let size = stream.is_whole().then(|| stream.size());
        Ok((Arc::clone(stream), size))
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.store);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    use super::*;
    use crate::native_view::relay::Readable;

    /// A folder of the test's own for the parts of a tree, deleted at its end (by the tree, which
    /// owns it, and by the test if the tree never was).
    fn tree(name: &str) -> Arc<Tree> {
        static TREES: AtomicU32 = AtomicU32::new(0);
        let store = std::env::temp_dir().join(format!(
            "bateri-tree-{name}-{}-{}",
            std::process::id(),
            TREES.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&store).expect("a folder");
        Tree::new(store)
    }

    /// What the source's program does for a file: makes the entry, creates the part, writes `bytes`
    /// and (with `whole`) says the file is whole.
    fn file(tree: &Tree, path: &str, bytes: &[u8], whole: bool) -> Arc<Stream> {
        let parts: Vec<String> = path.split('/').map(str::to_owned).collect();
        let stream = tree.add_file(&parts).expect("the tree takes a file");
        let part = stream.path().expect("a part").to_path_buf();
        let mut handle = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&part)
            .expect("a part");
        handle.write_all(bytes).expect("written");
        stream.begin(handle);
        stream.advance(bytes.len() as u64);
        if whole {
            stream.finish_sized(bytes.len() as u64);
        }
        stream
    }

    fn page(listing: Listing) -> FolderPage {
        match listing {
            Listing::Page(page) => page,
            Listing::Wait => panic!("no page yet"),
            Listing::Failed(error) => panic!("failed: {error:?}"),
        }
    }

    fn paths(page: &FolderPage) -> Vec<(&str, &str)> {
        page.entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.path.as_str()))
            .collect()
    }

    /// The listing of a folder that is being built has no page for the target until the source made
    /// an entry, gives the entries in the order they were made, and is over only when the source says
    /// so: the folder that was whole when listed and the one that was not are told apart by `end`.
    #[test]
    fn a_listing_waits_for_the_source_and_ends_only_when_the_source_says_it_is_whole() {
        let tree = tree("waits");
        assert!(matches!(tree.list(1 << 19), Listing::Wait));
        assert!(tree.add_folder(&["a".to_owned()]));
        file(&tree, "a/one.txt", b"one", false);
        assert!(tree.add_link(&["a".to_owned(), "to".to_owned()], "../one.txt"));
        let first = page(tree.list(1 << 19));
        assert_eq!(
            paths(&first),
            [("folder", "a"), ("file", "a/one.txt"), ("link", "a/to")]
        );
        assert!(!first.end && first.left.is_empty());
        assert_eq!(
            first.entries[1].size, None,
            "a file still written has no length"
        );
        assert_eq!(first.entries[2].target.as_deref(), Some("../one.txt"));
        // Nothing more: the source is not done, so the target waits.
        assert!(matches!(tree.list(1 << 19), Listing::Wait));
        file(&tree, "two.txt", b"22", true);
        let second = page(tree.list(1 << 19));
        assert_eq!(paths(&second), [("file", "two.txt")]);
        assert_eq!(
            second.entries[0].size,
            Some(2),
            "a file that is whole says its length"
        );
        assert!(!second.end);
        // The source is done, and says what it left out: the last page says it, and is empty here.
        tree.finish(vec![Left {
            path: "a/secret".to_owned(),
            reason: "unreadable".to_owned(),
        }]);
        let last = page(tree.list(1 << 19));
        assert!(last.entries.is_empty() && last.end);
        assert_eq!(last.left.len(), 1);
        assert_eq!(last.left[0].path, "a/secret");
        // A source that said it was done takes nothing more.
        assert!(tree.add_file(&["late".to_owned()]).is_none());
    }

    /// What is left out comes with the last page whole or not at all, and a page has at most as many bytes
    /// as it was given room for: the rest is the next page.
    #[test]
    fn a_page_is_no_larger_than_its_room_and_the_left_out_come_with_the_last_page_only() {
        let tree = tree("room");
        for index in 0..40 {
            assert!(tree.add_folder(&[format!("a-folder-with-a-long-name-{index}")]));
        }
        tree.finish(vec![Left {
            path: "x".to_owned(),
            reason: "y".to_owned(),
        }]);
        let first = page(tree.list(600));
        assert!(!first.entries.is_empty() && first.entries.len() < 40);
        assert!(!first.end && first.left.is_empty());
        let mut seen = first.entries.len();
        loop {
            let next = page(tree.list(600));
            seen += next.entries.len();
            if next.end {
                assert_eq!(next.left.len(), 1);
                break;
            }
            assert!(
                !next.entries.is_empty(),
                "a page that is not the last has an entry"
            );
            assert!(next.left.is_empty());
        }
        assert_eq!(seen, 40);
    }

    /// A file of a page that the target did not open is not wanted: the next `list` forgets it, the writer is
    /// told and what it still writes is not kept. A file that was opened is not forgotten.
    #[test]
    fn a_file_the_target_did_not_open_is_let_go_of_by_the_next_page_and_one_it_opened_is_not() {
        let tree = tree("forgo");
        let skipped = file(&tree, "skipped.bin", b"abc", false);
        let wanted = file(&tree, "wanted.bin", b"def", false);
        let _ = page(tree.list(1 << 19));
        assert!(tree.open(&["wanted.bin".to_owned()]).is_ok());
        assert_eq!(tree.unread(), 6);
        file(&tree, "next.txt", b"", true);
        let _ = page(tree.list(1 << 19));
        assert!(skipped.is_forgone() && !wanted.is_forgone());
        assert_eq!(
            tree.unread(),
            3,
            "what was let go of is no longer waited for"
        );
        assert!(!skipped.path().expect("a part").exists());
        assert!(wanted.path().expect("a part").exists());
        // A file of the page before cannot be opened any more.
        assert!(matches!(
            tree.open(&["skipped.bin".to_owned()]),
            Err(ReadError::Gone)
        ));
    }

    /// A folder that will not be whole is never taken for one: the listing fails at once, and the files that were
    /// not whole are told they will not be.
    #[test]
    fn a_folder_that_fails_is_listed_as_a_failure_and_its_unfinished_files_are_broken() {
        let tree = tree("fails");
        let unfinished = file(&tree, "half.bin", b"ab", false);
        let whole = file(&tree, "whole.bin", b"cd", true);
        let _ = page(tree.list(1 << 19));
        assert!(tree.open(&["whole.bin".to_owned()]).is_ok());
        tree.fail();
        assert!(matches!(tree.list(1 << 19), Listing::Failed(ReadError::Io)));
        assert_eq!(unfinished.readable(0, 2), Readable::Never);
        assert_eq!(whole.readable(0, 2), Readable::Now);
        assert!(!tree.add_folder(&["late".to_owned()]));
    }

    /// A tree nobody wants any more deletes what it kept and answers `gone` to all that asks.
    #[test]
    fn a_tree_that_is_discarded_is_gone_and_leaves_nothing() {
        let tree = tree("discard");
        let stream = file(&tree, "a.bin", b"abc", false);
        let _ = page(tree.list(1 << 19));
        let store = tree.store().to_path_buf();
        tree.discard();
        assert!(matches!(
            tree.list(1 << 19),
            Listing::Failed(ReadError::Gone)
        ));
        assert!(matches!(
            tree.open(&["a.bin".to_owned()]),
            Err(ReadError::Gone)
        ));
        assert_eq!(stream.readable(0, 3), Readable::Never);
        assert!(!store.exists());
        assert_eq!(tree.unread(), 0);
    }

    /// What the source makes is told once and in order: the folders a file is in come before it (a source that
    /// makes no folder of its own), a folder that was told is not told again, and one path made twice before the
    /// target was told of it is refused (it would be one entry in the page).
    #[test]
    fn a_file_is_told_after_its_folders_and_a_path_is_told_once() {
        let tree = tree("order");
        file(&tree, "a/b/c.txt", b"c", true);
        assert!(tree.add_folder(&["a".to_owned()]), "made again is made");
        assert!(tree.add_folder(&["d".to_owned()]));
        assert!(
            tree.add_file(&["a".to_owned(), "b".to_owned(), "c.txt".to_owned()])
                .is_none()
        );
        assert!(
            !tree.add_link(&["d".to_owned()], "x"),
            "a path is told once"
        );
        let page = page(tree.list(1 << 19));
        assert_eq!(
            paths(&page),
            [
                ("folder", "a"),
                ("folder", "a/b"),
                ("file", "a/b/c.txt"),
                ("folder", "d")
            ]
        );
    }

    /// A file the source made and never said was whole is not whole when the source says the folder is: what
    /// waits for it is told it is gone, and the entries the source makes are bounded by what the target is told.
    #[test]
    fn a_file_that_was_never_finished_is_broken_when_the_folder_is_finished() {
        let tree = tree("unfinished");
        let never = file(&tree, "never.bin", b"ab", false);
        let whole = file(&tree, "whole.bin", b"cd", true);
        tree.finish(Vec::new());
        assert_eq!(never.readable(0, 100), Readable::Never);
        assert_eq!(whole.readable(0, 2), Readable::Now);
        assert_eq!(tree.unread(), 2, "what is not whole is not waited for");
        assert!(!tree.is_open());
    }

    /// A file let go of before the source made its part leaves nothing when the part is made after: what the
    /// source writes for a file nobody reads goes nowhere, whether it writes or pours.
    #[test]
    fn the_part_of_a_file_let_go_of_before_it_was_made_is_not_kept() {
        let tree = tree("late-part");
        let stream = tree.add_file(&["x.bin".to_owned()]).expect("a stream");
        stream.forgo();
        let part = stream.path().expect("a part").to_path_buf();
        let file = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&part)
            .expect("a part");
        stream.begin(file);
        assert!(!part.exists());
    }

    /// The reader of a tree is told whenever something it waits on happens: an entry made, the folder whole or
    /// failed, bytes written.
    #[test]
    fn the_reader_is_told_when_an_entry_comes_and_when_the_folder_ends() {
        let tree = tree("told");
        let told = Arc::new(AtomicUsize::new(0));
        let heard = Arc::clone(&told);
        tree.link().on_reader(Box::new(move || {
            heard.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(tree.add_folder(&["a".to_owned()]));
        assert_eq!(told.load(Ordering::SeqCst), 1);
        let stream = file(&tree, "a/x", b"abc", false);
        // The entry, the part, the bytes.
        assert!(told.load(Ordering::SeqCst) >= 4);
        let before = told.load(Ordering::SeqCst);
        stream.finish_sized(3);
        assert!(told.load(Ordering::SeqCst) > before);
        let before = told.load(Ordering::SeqCst);
        tree.finish(Vec::new());
        assert!(told.load(Ordering::SeqCst) > before);
    }

    /// A file whose length is not known is read as it is written: a read is answered when all the bytes it
    /// asks for are there, and a read that asks for more than there will be is answered with the end, short, once
    /// the file is whole; the length is then known. What is read counts down what the folder's next file waits for.
    #[test]
    fn a_file_of_unknown_length_is_read_as_it_is_written_and_counted_for_the_window() {
        let tree = tree("unknown");
        let stream = file(&tree, "a.bin", b"0123456789", false);
        assert_eq!(stream.size(), u64::MAX);
        assert_eq!(stream.readable(0, 4), Readable::Now);
        assert_eq!(stream.readable(0, 100), Readable::Later);
        assert_eq!(stream.read(2, 4).expect("bytes"), b"2345");
        assert_eq!(
            tree.unread(),
            10,
            "bytes are counted as read in order from the start"
        );
        assert_eq!(stream.read(0, 4).expect("bytes"), b"0123");
        assert_eq!(tree.unread(), 6);
        stream.finish_sized(10);
        assert!(stream.is_whole());
        assert_eq!(stream.size(), 10);
        assert_eq!(stream.readable(4, 100), Readable::Now);
        assert_eq!(stream.read(4, 100).expect("the rest"), b"456789");
        assert_eq!(tree.unread(), 0);
        // The end is read as nothing, and the part is gone.
        assert_eq!(stream.read(10, 100).expect("the end"), Vec::<u8>::new());
        assert!(!stream.path().expect("a part").exists());
    }

    /// What was written and not read does not count for the window once the file fails or is let go of.
    #[test]
    fn what_a_file_that_fails_or_is_let_go_of_wrote_is_no_longer_waited_for() {
        let tree = tree("released");
        let failing = file(&tree, "a.bin", b"01234567", false);
        let letting = file(&tree, "b.bin", b"abcd", false);
        assert_eq!(tree.unread(), 12);
        failing.fail();
        assert_eq!(tree.unread(), 4);
        letting.delete();
        assert_eq!(tree.unread(), 0);
    }
}
