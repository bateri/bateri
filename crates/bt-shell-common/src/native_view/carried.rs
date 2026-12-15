//! What a drag out of a view of the kit is to the applications it is let go on, and what the
//! terminal keeps of it until they ask (specification §12.3).
//!
//! **What another application is handed is decided here, as a rule and not as AppKit calls**
//! ([`offer`]): a carry that says files is handed the files, each as a promise the application asks
//! to have kept, and never the words of the carry (an application that is handed both makes a
//! snippet of the words, which is what a path dropped on Finder used to be); a carry that says no
//! files is handed its words and its address as it always was, a path included (the host never
//! reads a path: to it a path is words, and a file's drag out of a pen that says no files is a
//! snippet of them as it was before this rule); and a carry whose files leave nothing to promise
//! (every name is nothing) is handed to no other application, only to a terminal pane.
//!
//! **The name a file is promised under is the terminal's** ([`dropped_names`]): one part of what
//! the view said ([`bt_core::pencere::carry::file_name`]; the host keeps no other), and one the
//! other files of the same drag do not have, so that two files that the view called alike are two
//! files (`report.pdf`, `report 2.pdf`) and neither is the other's place. The card the person holds
//! shows these names and no other.
//!
//! **A drag is kept until its files have been asked for** ([`Drags`]): the application asks after
//! the drop, on its own turn, and the page's own state of the drag ([`pencere_drive::Page::carried`])
//! is long over by then. What is kept is what the terminal took when the drag began, not what the
//! page says later: the view that carried the files, the element, and each file's name and size.

use bt_core::pencere::ViewId;
use bt_core::pencere::carry::{MAX_NAME, file_name};
use pencere_view::{Carry, CarryFile, Id};

/// The longest an extension is taken to be, dot included: a longer tail is part of the name.
const EXTENSION_MAX: usize = 16;

/// The drags the terminal keeps at a time: an application asks at once, and a drag nobody asked
/// anything of is not kept for ever.
const KEPT: usize = 8;

/// A file or a folder another application is promised: which of the carry's files it is (a file
/// whose name leaves nothing is not promised and the others keep their numbers), what it is called
/// and its type, where the view said one, and whether it is a folder (a promise of the type
/// `public.folder`: the program builds its tree where the application asked for it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promise {
    pub index: usize,
    pub name: String,
    pub media_type: Option<String>,
    pub folder: bool,
}

/// What a drag hands the applications other than a terminal pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// Words, and the address that goes with them where there is one.
    Words { words: String, url: Option<String> },
    /// A promise for each file.
    Files(Vec<Promise>),
    /// Nothing: a terminal pane takes the carry and no other application does. A carry that says
    /// files none of which can be written has no words to fall back on, since an application
    /// handed the words of a carry that says files makes a snippet of them.
    Terminal,
}

impl Offer {
    /// What the card the person holds shows: the names that will be written for files, the words
    /// that will be entered for anything else.
    #[must_use]
    pub fn shown(&self, carry: &Carry) -> String {
        match self {
            Self::Files(promises) => promises
                .iter()
                .map(|promise| promise.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            Self::Words { .. } | Self::Terminal => carry.words().to_owned(),
        }
    }

    /// Whether any application other than a terminal pane may take the drag.
    #[must_use]
    pub fn goes_out(&self) -> bool {
        !matches!(self, Self::Terminal)
    }
}

/// What the drag of `carry` hands the applications other than a terminal pane, given the names
/// [`dropped_names`] made of its files.
#[must_use]
pub fn offer(carry: &Carry, names: &[Option<String>]) -> Offer {
    if !carry.files.is_empty() {
        let promises: Vec<Promise> = carry
            .files
            .iter()
            .zip(names)
            .enumerate()
            .filter_map(|(index, (file, name))| {
                name.as_ref().map(|name| Promise {
                    index,
                    name: name.clone(),
                    media_type: file.media_type.clone(),
                    folder: file.folder,
                })
            })
            .collect();
        return if promises.is_empty() {
            Offer::Terminal
        } else {
            Offer::Files(promises)
        };
    }
    // The host never reads a path: to it a carry that says no files is words (§12.3), a path as
    // much as a text.
    Offer::Words {
        words: carry.words().to_owned(),
        url: carry.url.clone(),
    }
}

/// The names the files of a drag are promised under, in their order: `None` for a file whose name
/// leaves nothing to call it by (it is not promised, and the others keep their numbers), and for
/// the others one part of the name the view said, with a number added where an earlier file has the
/// name already (without regard to case: the disks that matter keep it but do not tell it).
#[must_use]
pub fn dropped_names(files: &[CarryFile]) -> Vec<Option<String>> {
    let mut given: Vec<String> = Vec::new();
    files
        .iter()
        .map(|file| {
            let name = unique(file_name(&file.name)?, &given);
            given.push(name.clone());
            Some(name)
        })
        .collect()
}

/// `name`, or the first of `name 2`, `name 3`… (before the extension) that is not in `given`, cut
/// so that it is still a name.
fn unique(name: String, given: &[String]) -> String {
    let taken = |candidate: &str| {
        let lower = candidate.to_lowercase();
        given.iter().any(|name| name.to_lowercase() == lower)
    };
    if !taken(&name) {
        return name;
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= EXTENSION_MAX && name.len() - at > 1 => {
            name.split_at(at)
        }
        _ => (name.as_str(), ""),
    };
    for number in 2.. {
        let tail = format!(" {number}{extension}");
        let mut end = stem.len().min(MAX_NAME.saturating_sub(tail.len()));
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}{tail}", stem[..end].trim_end());
        if !taken(&candidate) {
            return candidate;
        }
    }
    unreachable!("a number that makes the name new is found: at most 64 names are given")
}

/// One file of a drag the terminal keeps.
#[derive(Debug)]
struct Slot {
    name: Option<String>,
    size: u64,
    /// It is a folder: the application is given a place the tree is built in.
    folder: bool,
    /// An application has asked for it: it is asked for once.
    asked: bool,
}

/// One drag the terminal keeps.
#[derive(Debug)]
struct Drag<V> {
    view: V,
    element: Id,
    /// The number the page counted the drag under ([`pencere_drive::CarryOut::drag`]): the page is
    /// told which of its drags a place is for by it, not by the terminal's own number.
    page_drag: u64,
    slots: Vec<Slot>,
    /// How many panes of the terminal hold the drag for the files they read from it ([`Drags::pin`]):
    /// a drag so held is not let go of for want of room.
    pins: u32,
}

/// What an application asked for, as the terminal kept it when the drag began.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted<V = ViewId> {
    /// The view that carried it ([`bt_core::Session::view_id`] as it was when the drag began).
    pub view: V,
    /// The element that carried: the page is told which of its drags this is.
    pub element: Id,
    /// The number the page counted the drag under, which the page is told with the element.
    pub page_drag: u64,
    /// Which of the carry's files it is.
    pub index: usize,
    /// What it is promised under.
    pub name: String,
    /// How long the view said it is (a folder has no length).
    pub size: u64,
    /// It is a folder.
    pub folder: bool,
}

/// Why a file asked for is not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// There is no such file: the drag is not one the terminal kept, or it was never promised.
    Unknown,
    /// It was asked for before: a promise is kept once.
    Again,
}

impl Refusal {
    /// What the person reads.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Unknown => "There is no such file to write.",
            Self::Again => "That file was written already.",
        }
    }
}

/// The drags of a pane that have files, kept until the applications they were let go on have asked.
/// `V` is what names the view that carried them (the session's [`ViewId`]).
#[derive(Debug)]
pub struct Drags<V = ViewId> {
    next: u64,
    list: Vec<(u64, Drag<V>)>,
    /// The drags that were let go of for want of room, which the one who keeps what belongs to them
    /// (the delegates of the promises) has not been told of yet ([`Self::take_evicted`]).
    evicted: Vec<u64>,
}

impl<V> Default for Drags<V> {
    fn default() -> Self {
        Self {
            next: 0,
            list: Vec::new(),
            evicted: Vec::new(),
        }
    }
}

impl<V: Copy> Drags<V> {
    /// A drag of `carry` out of the view `view`, from the element `element`, which the page counts
    /// as its drag `page_drag`, begins: the number the drag is kept under and the names of its
    /// files ([`dropped_names`]).
    pub fn begin(
        &mut self,
        view: V,
        element: Id,
        page_drag: u64,
        carry: &Carry,
    ) -> (u64, Vec<Option<String>>) {
        let names = dropped_names(&carry.files);
        let slots = names
            .iter()
            .zip(&carry.files)
            .map(|(name, file)| Slot {
                name: name.clone(),
                size: file.size,
                folder: file.folder,
                asked: false,
            })
            .collect();
        self.next += 1;
        let drag = self.next;
        self.list.push((
            drag,
            Drag {
                view,
                element,
                page_drag,
                slots,
                pins: 0,
            },
        ));
        if self.list.len() > KEPT
            && let Some(oldest) = self.list.iter().position(|(_, kept)| kept.pins == 0)
        {
            let (gone, _) = self.list.remove(oldest);
            self.evicted.push(gone);
        }
        (drag, names)
    }

    /// The drags [`Self::begin`] let go of for want of room since the last time: nobody can ask for
    /// their files any more, so what is kept for them is let go of too.
    pub fn take_evicted(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.evicted)
    }

    /// An application asks for the file `index` of the drag `drag`: what the terminal kept of it,
    /// once.
    ///
    /// # Errors
    ///
    /// The drag is not kept, the file is not one that was promised, or it was asked for before.
    pub fn ask(&mut self, drag: u64, index: usize) -> Result<Wanted<V>, Refusal> {
        let (_, kept) = self
            .list
            .iter_mut()
            .find(|(number, _)| *number == drag)
            .ok_or(Refusal::Unknown)?;
        let (view, element, page_drag) = (kept.view, kept.element, kept.page_drag);
        let slot = kept.slots.get_mut(index).ok_or(Refusal::Unknown)?;
        let name = slot.name.clone().ok_or(Refusal::Unknown)?;
        if slot.asked {
            return Err(Refusal::Again);
        }
        slot.asked = true;
        Ok(Wanted {
            view,
            element,
            page_drag,
            index,
            name,
            size: slot.size,
            folder: slot.folder,
        })
    }

    /// What the file `index` of the drag `drag` is, as [`Self::ask`] says it but **without
    /// asking for it**: for the terminal that wants to know where a file is, which is no promise of
    /// writing it.
    ///
    /// # Errors
    ///
    /// The drag is not kept or the file is not one that was promised.
    pub fn peek(&self, drag: u64, index: usize) -> Result<Wanted<V>, Refusal> {
        let (_, kept) = self
            .list
            .iter()
            .find(|(number, _)| *number == drag)
            .ok_or(Refusal::Unknown)?;
        let slot = kept.slots.get(index).ok_or(Refusal::Unknown)?;
        let name = slot.name.clone().ok_or(Refusal::Unknown)?;
        Ok(Wanted {
            view: kept.view,
            element: kept.element,
            page_drag: kept.page_drag,
            index,
            name,
            size: slot.size,
            folder: slot.folder,
        })
    }

    /// A pane of the terminal that a drag was let go on holds the drag, for the files it reads
    /// from it later: it is kept until every hold is let go of ([`Self::unpin`]) however many
    /// drags come after it.
    pub fn pin(&mut self, drag: u64) {
        if let Some((_, kept)) = self.list.iter_mut().find(|(number, _)| *number == drag) {
            kept.pins += 1;
        }
    }

    /// A hold of the drag `drag` is let go of: with the last one the drag is forgotten, and it is
    /// said that it is (nobody can ask for its files any more).
    pub fn unpin(&mut self, drag: u64) -> bool {
        let Some((_, kept)) = self.list.iter_mut().find(|(number, _)| *number == drag) else {
            return false;
        };
        kept.pins = kept.pins.saturating_sub(1);
        if kept.pins > 0 {
            return false;
        }
        self.forget(drag);
        true
    }

    /// The drag `drag` ended with nothing taking it: nobody will ask.
    pub fn forget(&mut self, drag: u64) {
        self.list.retain(|(number, _)| *number != drag);
    }

    /// How many drags are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether no drag is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drag whose record was forgotten (the pane that carried the files closed, or the drag was let go of) is asked of
    /// no more, which the pane that reads its file answers as a file that is gone. A view's own end does not forget the
    /// record: the place made for the ask fails at once there (`place_dropped`, tested with the session).
    #[test]
    fn a_file_of_a_drag_whose_view_ended_is_not_asked_for_any_more() {
        let mut drags: Drags<u32> = Drags::default();
        let carry = Carry::path("/a").files(vec![CarryFile {
            name: "a.txt".to_owned(),
            size: 5,
            media_type: None,
            folder: false,
        }]);
        let (drag, _) = drags.begin(1, Id::default(), 7, &carry);
        assert!(drags.peek(drag, 0).is_ok(), "while the view runs");
        drags.forget(drag);
        assert_eq!(drags.peek(drag, 0).err(), Some(Refusal::Unknown));
        assert_eq!(drags.peek(drag + 1, 0).err(), Some(Refusal::Unknown));
    }

    /// A drag a pane holds for the files it reads is not let go of for want of room, nor by
    /// `peek`, and is forgotten with its last hold.
    #[test]
    fn a_drag_a_pane_holds_is_kept_past_the_room_until_its_last_hold_is_let_go() {
        let mut drags: Drags<u32> = Drags::default();
        let carry = Carry::path("/a").files(vec![CarryFile {
            name: "a.txt".to_owned(),
            size: 5,
            media_type: None,
            folder: false,
        }]);
        let (first, _) = drags.begin(1, Id::default(), 7, &carry);
        drags.pin(first);
        drags.pin(first);
        for _ in 0..=KEPT {
            drags.begin(1, Id::default(), 8, &carry);
        }
        assert!(drags.take_evicted().iter().all(|gone| *gone != first));
        let wanted = drags.peek(first, 0).expect("kept");
        assert_eq!(
            (wanted.name.as_str(), wanted.size, wanted.page_drag),
            ("a.txt", 5, 7)
        );
        assert!(drags.peek(first, 0).is_ok(), "peek asks for nothing");
        assert_eq!(drags.ask(first, 0).map(|wanted| wanted.index), Ok(0));
        assert_eq!(drags.ask(first, 0), Err(Refusal::Again));
        assert!(!drags.unpin(first), "one hold is left");
        assert!(drags.unpin(first), "the last hold forgets it");
        assert_eq!(drags.peek(first, 0), Err(Refusal::Unknown));
    }

    fn file(name: &str, size: u64, media_type: Option<&str>) -> CarryFile {
        CarryFile {
            name: name.to_owned(),
            size,
            media_type: media_type.map(str::to_owned),
            folder: false,
        }
    }

    fn names(names: &[&str]) -> Vec<Option<String>> {
        let files: Vec<CarryFile> = names.iter().map(|name| file(name, 1, None)).collect();
        dropped_names(&files)
    }

    /// The name is one part of what the view said, which is the card's and the file's, and two
    /// files of one drag are never one name.
    #[test]
    fn a_file_is_promised_under_one_part_of_the_name_the_view_said_and_no_other_file_has_it() {
        assert_eq!(
            names(&["../../etc/passwd", ".zshrc", "a\\b.txt", "x"]),
            [
                Some("passwd".to_owned()),
                Some("zshrc".to_owned()),
                Some("b.txt".to_owned()),
                Some("x".to_owned()),
            ]
        );
        assert_eq!(
            names(&["report.pdf", "dir/report.pdf", "REPORT.PDF", "report 2.pdf"]),
            [
                Some("report.pdf".to_owned()),
                Some("report 2.pdf".to_owned()),
                Some("REPORT 3.PDF".to_owned()),
                Some("report 2 2.pdf".to_owned()),
            ],
            "the number goes before the extension, and a name taken by an earlier file in any case \
             is taken"
        );
        assert_eq!(
            names(&["README", "readme"]),
            [Some("README".to_owned()), Some("readme 2".to_owned())],
            "a name with no extension takes the number at its end"
        );
    }

    /// A name that leaves nothing is not promised, and the files after it keep their numbers.
    #[test]
    fn a_name_that_leaves_nothing_is_not_promised_and_the_others_keep_their_numbers() {
        let carry = Carry::path("/a").files(vec![
            file("..", 1, None),
            file("ok.txt", 2, Some("text/plain")),
            file("dir/", 3, None),
            file("fine.png", 4, Some("image/png")),
        ]);
        let named = dropped_names(&carry.files);
        assert_eq!(
            named,
            [
                None,
                Some("ok.txt".to_owned()),
                None,
                Some("fine.png".to_owned())
            ]
        );
        assert_eq!(
            offer(&carry, &named),
            Offer::Files(vec![
                Promise {
                    index: 1,
                    name: "ok.txt".to_owned(),
                    media_type: Some("text/plain".to_owned()),
                    folder: false,
                },
                Promise {
                    index: 3,
                    name: "fine.png".to_owned(),
                    media_type: Some("image/png".to_owned()),
                    folder: false,
                },
            ])
        );
        // Nothing to call any of them by: there is nothing to promise.
        let nothing = Carry::path("/a").files(vec![file("..", 1, None)]);
        assert_eq!(
            offer(&nothing, &dropped_names(&nothing.files)),
            Offer::Terminal
        );
    }

    /// A number added to a name that is already as long as a name may be is cut out of the name's
    /// stem, between characters, and the extension stays.
    #[test]
    fn a_name_of_the_longest_length_still_takes_a_number() {
        let stem = "é".repeat(120);
        let long = format!("{stem}.png");
        assert!(long.len() <= MAX_NAME && long.len() > MAX_NAME - 14);
        let named = names(&[&long, &long, &long]);
        let named: Vec<String> = named
            .into_iter()
            .map(|name| name.expect("a name"))
            .collect();
        assert_eq!(named[0], long);
        for (name, number) in named[1..].iter().zip(["2", "3"]) {
            assert!(name.len() <= MAX_NAME, "{}", name.len());
            assert!(name.ends_with(&format!(" {number}.png")), "{name}");
        }
        assert_ne!(named[1], named[2]);
        // The tail of a name that has no extension to speak of is part of its name.
        let odd = format!("a.{}", "b".repeat(40));
        assert_eq!(
            names(&[&odd, &odd]),
            [Some(odd.clone()), Some(format!("{odd} 2"))]
        );
    }

    /// What another application is handed: the files of a carry that says them and never its
    /// words; the words and the address of one that says none, a path as much as a text.
    #[test]
    fn a_carry_that_says_files_is_handed_the_files_and_never_its_words() {
        let with_files = Carry::text("the words of a file")
            .url("https://example.com/a")
            .files(vec![file("a.txt", 5, Some("text/plain"))]);
        match offer(&with_files, &dropped_names(&with_files.files)) {
            Offer::Files(promises) => {
                assert_eq!(promises.len(), 1);
                assert_eq!(promises[0].name, "a.txt");
            }
            other => panic!("{other:?}"),
        }
        let words = Carry::text("ACM-412 Fix it").url("https://linear.app/acm/issue/412");
        assert_eq!(
            offer(&words, &[]),
            Offer::Words {
                words: "ACM-412 Fix it".to_owned(),
                url: Some("https://linear.app/acm/issue/412".to_owned()),
            }
        );
        // The host never reads a path, so a path that says no files is words as it always was: it
        // cannot tell a folder from a file, and a pen that says no files is not made to say so.
        assert_eq!(
            offer(&Carry::path("/Users/a/doc.txt"), &[]),
            Offer::Words {
                words: "/Users/a/doc.txt".to_owned(),
                url: None,
            },
        );
        assert!(!Offer::Terminal.goes_out());
        assert!(offer(&words, &[]).goes_out());
    }

    /// What the card shows is what will be written, and what will be entered otherwise.
    #[test]
    fn the_card_shows_the_names_that_will_be_written() {
        let carry = Carry::path("/a/b").files(vec![
            file("x/a.txt", 1, None),
            file("..", 1, None),
            file("a.txt", 1, None),
        ]);
        let named = dropped_names(&carry.files);
        assert_eq!(offer(&carry, &named).shown(&carry), "a.txt, a 2.txt");
        let words = Carry::text("hello");
        assert_eq!(offer(&words, &[]).shown(&words), "hello");
        let path = Carry::path("/Users/a/folder");
        assert_eq!(offer(&path, &[]).shown(&path), "/Users/a/folder");
    }

    /// The terminal keeps what the drag said when it began, and an application asks for each file
    /// once.
    #[test]
    fn a_file_asked_for_is_kept_once_and_a_drag_nobody_asked_for_is_not_kept_for_ever() {
        let (view, element) = (7_u8, Id::new(7));
        let carry = Carry::path("/a").files(vec![
            file("a.txt", 10, None),
            file("..", 1, None),
            file("b.txt", 20, None),
        ]);
        let mut drags: Drags<u8> = Drags::default();
        // The page counts its own drags: the number it said is the one an asker is given back,
        // not the terminal's (the two are told apart by being different here).
        let (drag, named) = drags.begin(view, element, 41, &carry);
        assert_eq!(named.len(), 3);
        assert_ne!(drag, 41);
        assert_eq!(
            drags.ask(drag, 2),
            Ok(Wanted {
                view,
                element,
                page_drag: 41,
                index: 2,
                name: "b.txt".to_owned(),
                size: 20,
                folder: false,
            })
        );
        assert_eq!(
            drags.ask(drag, 2),
            Err(Refusal::Again),
            "a promise is kept once"
        );
        assert_eq!(
            drags.ask(drag, 1),
            Err(Refusal::Unknown),
            "no name, no file"
        );
        assert_eq!(drags.ask(drag, 3), Err(Refusal::Unknown));
        assert_eq!(drags.ask(drag + 1, 0), Err(Refusal::Unknown));
        assert_eq!(drags.ask(drag, 0).map(|asked| asked.size), Ok(10));
        drags.forget(drag);
        assert!(drags.is_empty());
        assert_eq!(drags.ask(drag, 0), Err(Refusal::Unknown));
        // The first of more than are kept is let go of.
        let first = drags.begin(view, element, 1, &carry).0;
        for _ in 0..KEPT {
            drags.begin(view, element, 1, &carry);
        }
        assert_eq!(drags.len(), KEPT);
        assert_eq!(drags.ask(first, 0), Err(Refusal::Unknown));
        assert_eq!(
            drags.take_evicted(),
            vec![first],
            "the one that was let go of"
        );
        assert!(drags.take_evicted().is_empty(), "told once");
    }

    /// A folder the view carries is promised as a folder, under one part of its name as a file is,
    /// and is asked for once like a file: what is asked for says it is one.
    #[test]
    fn a_folder_is_promised_as_a_folder_and_asked_for_once() {
        let (view, element) = (7_u8, Id::new(7));
        let folder = CarryFile {
            folder: true,
            ..file("photos", 0, None)
        };
        let carry = Carry::path("/a").files(vec![file("a.txt", 3, None), folder]);
        let named = dropped_names(&carry.files);
        let Offer::Files(promises) = offer(&carry, &named) else {
            panic!("a promise for each");
        };
        assert_eq!(
            promises.iter().map(|p| p.folder).collect::<Vec<_>>(),
            [false, true]
        );
        let mut drags: Drags<u8> = Drags::default();
        let (drag, _) = drags.begin(view, element, 5, &carry);
        let asked = drags.ask(drag, 1).expect("asked");
        assert!(asked.folder && asked.name == "photos" && asked.page_drag == 5);
        assert_eq!(drags.ask(drag, 1), Err(Refusal::Again));
        assert!(!drags.ask(drag, 0).expect("the file").folder);
    }
}
