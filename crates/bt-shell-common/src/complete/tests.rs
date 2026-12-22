use bt_core::{Completion, CompletionGroup, CompletionKind};

use super::*;

fn all(word: &str, words: &[&str]) -> Completions {
    Completions {
        id: 7,
        typed: word.to_owned(),
        word: word.to_owned(),
        more: false,
        keyed: false,
        groups: Vec::new(),
        items: words
            .iter()
            .enumerate()
            .map(|(at, word)| Completion {
                number: at as u32 + 1,
                word: (*word).to_owned(),
                description: String::new(),
                kind: CompletionKind::File,
                group: None,
            })
            .collect(),
    }
}

fn list(word: &str, words: &[&str]) -> List {
    List::new(Arc::new(all(word, words)))
}

fn words(list: &List) -> Vec<&str> {
    list.hits()
        .iter()
        .map(|hit| &*list.items().items[hit.item].word)
        .collect()
}

/// The letters a hit marks, read back from its word.
fn marked(list: &List, row: usize) -> String {
    let hit = &list.hits()[row];
    let letters: Vec<char> = list.items().items[hit.item].word.chars().collect();
    hit.marks.iter().map(|&at| letters[at]).collect()
}

#[test]
fn a_filter_puts_what_goes_on_with_the_line_first_then_starts_then_the_rest() {
    let mut list = list(
        "fe",
        &["fe-old-atlas", "features", "fe/at", "feat", "fetch", "fe-x"],
    );
    assert_eq!(list.hits().len(), 6);
    list.filter("at");
    assert_eq!(
        words(&list),
        ["features", "feat", "fe-old-atlas", "fe/at"],
        "what goes on with `fe`, then what begins with it"
    );
    assert_eq!(marked(&list, 0), "at");
    assert_eq!(list.hits()[0].marks, [2, 3]);
    assert_eq!(list.hits()[2].marks, [7, 8]);
    assert_eq!(list.count(), "4 of 6");
}

#[test]
fn case_and_accents_do_not_matter_and_the_marks_stay_on_the_words_letters() {
    let mut list = list("", &["Şemsiye.md", "README.md", "ışık.txt"]);
    list.filter("sem");
    assert_eq!(words(&list), ["Şemsiye.md"]);
    assert_eq!(marked(&list, 0), "Şem");
    list.filter("IŞ");
    assert_eq!(words(&list), ["ışık.txt"]);
}

#[test]
fn the_last_part_of_a_path_is_where_a_word_begins() {
    let mut list = list("", &["src/config/", "crates/bt-core/", "src/core/lib.rs"]);
    list.filter("co");
    assert_eq!(
        words(&list),
        ["src/config/", "crates/bt-core/", "src/core/lib.rs"]
    );
    assert_eq!(list.hits()[0].marks, [4, 5]);
    assert_eq!(list.hits()[1].marks, [10, 11]);
}

#[test]
fn a_description_is_searched_last_and_marks_nothing() {
    let mut asked = all("", &["push", "commit", "publish"]);
    asked.items[1].description = "Push nothing, record the changes".to_owned();
    let mut list = List::new(Arc::new(asked));
    list.filter("pu");
    assert_eq!(words(&list), ["push", "publish", "commit"]);
    assert!(list.hits()[2].marks.is_empty());
}

/// Letters apart find a long name, and only when nothing holds them in one piece.
#[test]
fn letters_apart_are_looked_for_when_nothing_holds_them_together() {
    let mut list = list("", &["feat/checkout-address", "chart", "chadd"]);
    list.filter("chad");
    assert_eq!(words(&list), ["chadd"]);
    let mut list = self::list("", &["feat/checkout-address", "chart"]);
    list.filter("chad");
    assert_eq!(words(&list), ["feat/checkout-address"]);
    assert_eq!(marked(&list, 0), "chad");
}

#[test]
fn an_unfiltered_list_stands_under_its_heads_by_name_where_the_shell_says_so() {
    let mut asked = all("", &["push", "add", "zeta", "alpha"]);
    asked.groups = vec![
        CompletionGroup {
            title: "commands".to_owned(),
            sorted: true,
        },
        CompletionGroup {
            title: "aliases".to_owned(),
            sorted: false,
        },
    ];
    for (at, group) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
        asked.items[at].group = Some(group);
    }
    let mut list = List::new(Arc::new(asked));
    assert_eq!(words(&list), ["add", "push", "zeta", "alpha"]);
    let what: Vec<What> = list.lines().iter().map(|line| line.what).collect();
    assert_eq!(
        what,
        [
            What::Head(0),
            What::Row(0),
            What::Row(1),
            What::Head(1),
            What::Row(2),
            What::Row(3)
        ]
    );
    assert_eq!(list.height(), 2.0 * PAD + 2.0 * HEAD + 4.0 * ROW);
    // The head comes into sight with the first row under it.
    list.point(2);
    let (top, height) = list.sight().expect("a row");
    assert_eq!(top, HEAD + 2.0 * ROW);
    assert_eq!(top + height, 2.0 * PAD + 2.0 * HEAD + 3.0 * ROW);
    list.filter("a");
    assert!(
        list.lines()
            .iter()
            .all(|line| matches!(line.what, What::Row(_))),
        "a filter goes across the heads"
    );
}

/// One head over everything says nothing the line does not.
#[test]
fn a_single_head_is_not_shown() {
    let mut asked = all("", &["b", "a"]);
    asked.groups = vec![CompletionGroup {
        title: "files".to_owned(),
        sorted: true,
    }];
    for item in &mut asked.items {
        item.group = Some(0);
    }
    let list = List::new(Arc::new(asked));
    assert_eq!(words(&list), ["a", "b"]);
    assert_eq!(list.lines().len(), 2);
}

#[test]
fn the_arrows_go_round_and_the_page_keys_stop_at_the_ends() {
    let names: Vec<String> = (10..30).map(|at| at.to_string()).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut list = list("", &names);
    assert_eq!(list.press(Key::Up), Act::Moved);
    assert_eq!(list.cursor(), 19);
    list.press(Key::Down);
    assert_eq!(list.cursor(), 0);
    list.press(Key::PageUp);
    assert_eq!(list.cursor(), 0);
    for _ in 0..4 {
        list.press(Key::PageDown);
    }
    assert_eq!(list.cursor(), 19);
    list.filter("2");
    assert_eq!(list.cursor(), 0, "the best match, whatever was highlighted");
}

#[test]
fn a_key_that_closes_says_what_goes_on_the_line() {
    let mut list = list("", &["one", "two"]);
    list.press(Key::Down);
    assert_eq!(list.press(Key::Accept), Act::Close(Close::Pick(2)));
    list.filter("tw");
    assert_eq!(
        list.press(Key::Close),
        Act::Close(Close::Keep("tw".to_owned()))
    );
    assert_eq!(list.press(Key::EraseWord), Act::Clear);
    assert_eq!(list.press(Key::EraseNothing), Act::Close(Close::Erase));
    assert_eq!(Close::Erase.answer(), Some(CompletionAnswer::Keep("")));
    assert_eq!(Close::Erase.bytes(), b"\x7f");
    assert_eq!(Close::Interrupt.answer(), None, "the signal is the answer");
    assert_eq!(Close::Interrupt.bytes(), b"\x03");
}

/// An address pasted into the filter reaches the line whole.
#[test]
fn a_text_longer_than_an_answer_is_pasted_behind_it() {
    let short = Close::Keep("rc/x".to_owned());
    assert_eq!(short.answer(), Some(CompletionAnswer::Keep("rc/x")));
    assert_eq!(short.paste(), None);
    let address = format!("https://example.com/{}", "a".repeat(400));
    let long = Close::Keep(address.clone());
    assert_eq!(long.answer(), Some(CompletionAnswer::Keep("")));
    assert_eq!(long.paste(), Some(&*address));
    assert_eq!(Close::Pick(1).paste(), None);
}

/// Enter over an empty list does not close it: the filter is there to be corrected.
#[test]
fn with_nothing_found_there_is_nothing_to_pick() {
    let mut list = list("", &["one"]);
    list.filter("xyz");
    assert!(list.hits().is_empty());
    assert_eq!(list.empty(), "No matches");
    for key in [Key::Accept, Key::Down, Key::Up, Key::PageDown, Key::PageUp] {
        assert_eq!(list.press(key), Act::Moved, "{key:?}");
        assert_eq!(list.cursor(), 0);
    }
    assert_eq!(list.sight(), None);
}

/// A request that could not carry every match has the shell look for the filter
/// among all of them, one question at a time, and what is in hand is shown until
/// the answer comes.
#[test]
fn a_list_that_is_not_whole_has_the_shell_look_for_the_filter() {
    let mut asked = all("", &["alpha", "beta"]);
    asked.more = true;
    let mut list = List::new(Arc::new(asked));
    assert_eq!(list.wants(), None, "nothing is typed");
    assert_eq!(list.count(), "2+");
    list.filter("z");
    assert_eq!(list.wants(), Some("z".to_owned()));
    assert_eq!(list.empty(), "", "it is not known that there are none");
    list.filter("ze");
    assert_eq!(list.wants(), None, "one question at a time");
    let found = |filter: &str, more: bool, words: &[&str]| {
        let mut found = all("", words);
        found.typed = filter.to_owned();
        found.more = more;
        for item in &mut found.items {
            item.number += 5000;
        }
        found
    };
    list.take(&found("z", true, &["zulu", "zero"]));
    assert_eq!(list.wants(), Some("ze".to_owned()), "the next question");
    list.take(&found("ze", false, &["zero", "zeta"]));
    assert_eq!(words(&list), ["zero", "zeta"]);
    assert_eq!(list.count(), "2 of 2+");
    assert_eq!(list.picked(), Some(5001), "the shell's own number");
    list.filter("zet");
    assert_eq!(
        list.wants(),
        None,
        "nothing was left out of the last answer"
    );
    assert_eq!(words(&list), ["zeta"]);
    list.filter("a");
    assert_eq!(words(&list), ["alpha", "beta"], "what is in hand meanwhile");
    assert_eq!(list.wants(), Some("a".to_owned()));
}

#[test]
fn an_answer_keeps_the_match_one_has_moved_to() {
    // By name: what the shell adds stands before what is in hand.
    let by_name = |mut all: Completions| {
        all.groups = vec![CompletionGroup {
            title: "files".to_owned(),
            sorted: true,
        }];
        for item in &mut all.items {
            item.group = Some(0);
        }
        all
    };
    let mut asked = by_name(all("", &["ab", "ac", "ad"]));
    asked.more = true;
    let mut list = List::new(Arc::new(asked));
    list.filter("a");
    list.wants();
    list.press(Key::Down);
    assert_eq!(list.picked(), Some(2));
    let mut found = by_name(all("", &["aa", "ab", "ac"]));
    found.typed = "a".to_owned();
    for (item, number) in found.items.iter_mut().zip([9, 1, 2]) {
        item.number = number;
    }
    list.take(&found);
    assert_eq!((list.cursor(), list.picked()), (2, Some(2)));
}

/// The shell looks for the letters as they are typed. A match in sight that only
/// the list finds — an accent, letters of another case — stays when it answers.
#[test]
fn an_answer_takes_no_match_away() {
    let head = |title: &str| CompletionGroup {
        title: title.to_owned(),
        sorted: true,
    };
    let mut asked = all("", &["Şemsiye.md", "beta", "semver"]);
    asked.more = true;
    asked.groups = vec![head("files"), head("branches")];
    for (item, group) in asked.items.iter_mut().zip([0, 1, 0]) {
        item.group = Some(group);
    }
    let mut list = List::new(Arc::new(asked));
    list.filter("sem");
    assert_eq!(words(&list), ["Şemsiye.md", "semver"]);
    let mut found = all("", &["semver", "assembly"]);
    found.typed = "sem".to_owned();
    found.groups = vec![head("files")];
    for (item, number) in found.items.iter_mut().zip([3, 4001]) {
        (item.number, item.group) = (number, Some(0));
    }
    list.wants();
    list.take(&found);
    assert_eq!(words(&list), ["Şemsiye.md", "semver", "assembly"]);
    assert_eq!(list.count(), "3 of 3+");
    let items = list.items();
    let beta = items.items.iter().find(|item| item.word == "beta");
    let under = beta.and_then(|item| item.group).expect("its head");
    assert_eq!(items.groups[under].title, "branches");
}

#[test]
fn a_count_is_read_in_thousands() {
    assert_eq!(grouped(0), "0");
    assert_eq!(grouped(999), "999");
    assert_eq!(grouped(2000), "2,000");
    assert_eq!(grouped(1_234_567), "1,234,567");
}

#[test]
fn a_long_word_keeps_its_start_and_its_end() {
    assert_eq!(cut(10, 10), None);
    // 11 letters of 30, one of them the ellipsis: 6 and 4.
    assert_eq!(cut(30, 11), Some((6, 26)));
    assert_eq!(cut(5, 1), Some((0, 5)));
    assert_eq!(cut(5, 0), Some((0, 5)));
}

const GROUND: Ground = Ground {
    pane: (900.0, 700.0),
    caret: (100.0, 640.0),
    cell: (8.0, 18.0),
    typed: 3,
    dock: Some(630.0),
};

#[test]
fn over_a_dock_the_words_stand_over_the_word_and_the_foot_stays() {
    let card = place(&GROUND, 400.0, 2000.0, None).expect("room");
    assert_eq!(card.x + TEXT_X, 100.0 - 24.0, "over the typed word");
    assert!(card.over);
    assert_eq!(card.y + card.height, 630.0 - 6.0);
    assert_eq!(card.height, FIELD + MAX_LIST);
    // Fewer matches: the far end comes nearer, the filter does not move.
    let less = place(&GROUND, 400.0, 60.0, Some(true)).expect("room");
    assert_eq!(less.y + less.height, card.y + card.height);
    assert_eq!(less.height, FIELD + 60.0);
}

#[test]
fn by_a_line_in_the_grid_the_card_is_under_it_where_it_fits() {
    let high = Ground {
        caret: (100.0, 200.0),
        dock: None,
        ..GROUND
    };
    let card = place(&high, 400.0, 2000.0, None).expect("room");
    assert!(!card.over);
    assert_eq!(card.y, 200.0 + 18.0 + 4.0);
    let low = Ground {
        caret: (100.0, 600.0),
        dock: None,
        ..GROUND
    };
    let card = place(&low, 400.0, 2000.0, None).expect("room");
    assert!(card.over);
    assert_eq!(card.y + card.height, 600.0 - 4.0);
    // The side it opened on is the side it stays on.
    let card = place(&low, 400.0, 20.0, Some(true)).expect("room");
    assert!(card.over);
}

#[test]
fn the_card_stays_inside_the_pane() {
    let right = Ground {
        caret: (880.0, 640.0),
        ..GROUND
    };
    let card = place(&right, 400.0, 100.0, None).expect("room");
    assert_eq!(card.x + card.width, 900.0 - 8.0);
    // A word that began on the row above.
    let wrapped = Ground {
        caret: (20.0, 640.0),
        typed: 40,
        ..GROUND
    };
    assert_eq!(place(&wrapped, 400.0, 100.0, None).expect("room").x, 8.0);
    let narrow = Ground {
        pane: (200.0, 700.0),
        ..GROUND
    };
    let card = place(&narrow, 400.0, 100.0, None).expect("room");
    assert_eq!((card.x, card.width), (8.0, 184.0));
    let short = Ground {
        pane: (900.0, 160.0),
        caret: (100.0, 110.0),
        dock: Some(90.0),
        ..GROUND
    };
    assert_eq!(place(&short, 400.0, 100.0, None), None, "the shell lists");
}
