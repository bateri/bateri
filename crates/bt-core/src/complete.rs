//! What a shell offers for the word at its caret, handed to the terminal to show
//! as a list: the request (`OSC 8134`, shell → terminal) and the answer to it
//! (`CSI 8133 ~ c;…`, terminal → shell).
//!
//! The shell runs its own completion, keeps the matches and sends them:
//!
//! ```text
//! ESC ] 8134 ; q ; ID ; MORE ; TYPED ; WORD ; G ; <G heads> ; KINDS ; NUMBERS ; GROUPS ; <N words> ; <N descriptions> BEL
//! ESC ] 8134 ; k ; ID ; …                                            the same, answered with keys
//! ESC ] 8134 ; f ; ID ; MORE ; FILTER ;     ; G ; <the same> BEL     the answer to `find`
//! ESC ] 8134 ; x ; ID BEL                                            nobody reads an answer any more
//! ```
//!
//! - `ID` counts the shell's requests; `MORE` is `1` when there were more matches
//!   than a request carries ([`MAX_ITEMS`]).
//! - `TYPED` is the word at the caret as it stands on the line, `WORD` the same
//!   word without its quoting.
//! - A head is `s` or `u` (whether the shell sorts what is under it) and its text.
//! - `KINDS` is one letter per match ([`CompletionKind::of`]), so its length is `N`;
//!   `NUMBERS` and `GROUPS` are comma-separated, one per match: the number the
//!   shell knows the match by, and the index of its head or `-`.
//! - In a field `%`, `;` and the control characters are written `%XX`.
//!
//! The columns are the shell's convenience: it holds the matches in arrays, and
//! escaping and joining a whole array is one expansion where a row at a time is
//! a loop.
//!
//! **A number of its own and not a letter of the mirror's `8133`**: a bateri that
//! does not know the letter would read the payload as a corrupt mirror and take
//! the line out of the dock, while a number nobody knows is skipped by every
//! terminal. The shell then hears nothing for a moment and lists the matches
//! itself, as it did before.
//!
//! The answers ([`CompletionAnswer`]) travel on the sequence the shell's edit
//! widget is bound to, so one that comes too late is read and dropped by it
//! instead of being typed into the line. **A shell that asks with `k` does not
//! wait**: its line editor (fish's) reads the answer itself, so all of it is keys
//! no keyboard has, in the kitty protocol's form. Each byte of `c;ID;…` is two of
//! them, its hexadecimal digits from `CSI 57664 u` (U+E140) to `CSI 57679 u`, and
//! `CSI 57651 u` (U+E133) ends it. Text behind a key would not do: the editor
//! reads ahead, and what it has read by then is typed into the line.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::cluster::Walk;

/// The most matches one request carries; the shells' scripts hold the same number.
pub(crate) const MAX_ITEMS: usize = 2000;

/// The longest text an answer carries, in characters: what a person types to
/// filter a list. The shell reads an answer up to a bound of its own, above it.
const MAX_ANSWER_TEXT: usize = 256;

/// The key that is the digit 0 of an answer to a shell that takes it as keys;
/// the other fifteen follow it.
const KEYED_DIGITS: u32 = 57664;
/// The key that ends such an answer.
const KEYED_END: &str = "\x1b[57651u";

/// The matches of one request, or those of a `find`, in the order the shell gave them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completions {
    /// The shell's number for the request; an answer names it.
    pub id: u32,
    /// The word at the caret as it stands on the line, quoting included: how
    /// far left of the caret the word begins. In an answer to `find`, the filter
    /// it answers.
    pub typed: String,
    /// The word at the caret without its quoting: what the matches begin with.
    pub word: String,
    /// There are matches the request does not carry
    /// ([`CompletionAnswer::Find`] asks for them).
    pub more: bool,
    /// The shell takes the answers as keys (`k` on the wire).
    pub keyed: bool,
    pub groups: Vec<CompletionGroup>,
    pub items: Vec<Completion>,
}

impl Completions {
    /// How many cells left of the caret the word being completed begins: the
    /// columns [`Self::typed`] takes on the line.
    pub fn typed_columns(&self) -> usize {
        let mut columns = 0;
        Walk::new().run(self.typed.chars(), |cluster| columns += cluster.width);
        columns
    }
}

/// The head some matches stand under.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionGroup {
    pub title: String,
    /// The shell lists what is under it by name; otherwise the order is the one given.
    pub sorted: bool,
}

/// One match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// What the shell knows it by ([`CompletionAnswer::Pick`]).
    pub number: u32,
    pub word: String,
    /// What it does, in the shell's words; empty when it says nothing.
    pub description: String,
    pub kind: CompletionKind,
    /// Its head's place in [`Completions::groups`].
    pub group: Option<usize>,
}

/// What kind of thing a match is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Folder,
    File,
    Link,
    /// Anything that runs: a command, a program's subcommand, a function, an alias.
    Program,
    Option,
    Branch,
    Tag,
    Host,
    User,
    Process,
    Variable,
    /// A manual page.
    Page,
    /// A value, or something the shell gave no name for.
    Other,
}

impl CompletionKind {
    /// The kind of the wire's letter. A letter of a newer script is
    /// [`Self::Other`], not a request that cannot be read.
    fn of(letter: u8) -> Self {
        match letter {
            b'd' => Self::Folder,
            b'f' => Self::File,
            b'l' => Self::Link,
            b'c' => Self::Program,
            b'o' => Self::Option,
            b'b' => Self::Branch,
            b't' => Self::Tag,
            b'h' => Self::Host,
            b'u' => Self::User,
            b'p' => Self::Process,
            b'v' => Self::Variable,
            b'm' => Self::Page,
            _ => Self::Other,
        }
    }
}

/// A request that waits for its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionRequest {
    pub asked: Arc<Completions>,
    /// The matches of the last `find`, once the shell has sent them.
    pub found: Option<Arc<Completions>>,
}

/// What the terminal says to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionAnswer<'a> {
    /// The list is on the screen: the shell waits for what comes of it. Without
    /// this answer the shell lists the matches itself a moment later.
    Shown,
    /// No list is shown; the shell lists the matches itself, now.
    Declined,
    /// Asks for the matches this filter finds among all of them, for a request
    /// that does not carry them all ([`Completions::more`]).
    Find(&'a str),
    /// The match with this number ([`Completion::number`]) goes on the line.
    Pick(u32),
    /// The list is gone without a pick; this text, typed into it, goes on the line.
    Keep(&'a str),
}

impl CompletionAnswer<'_> {
    /// Whether an answer carries `text` as it is ([`Self::Keep`]). What does not
    /// fit is put on the line by a paste, behind an answer without a text.
    pub fn carries(text: &str) -> bool {
        text.chars().count() <= MAX_ANSWER_TEXT && !text.contains(char::is_control)
    }

    /// Whether the shell stops waiting with this answer.
    pub(crate) fn ends(&self) -> bool {
        matches!(self, Self::Declined | Self::Pick(_) | Self::Keep(_))
    }

    /// Whether the shell's line changes with this answer: it is then the user's
    /// input and the mirror that follows is the reply to it.
    pub(crate) fn edits(&self) -> bool {
        matches!(self, Self::Pick(_) | Self::Keep(_))
    }

    /// The bytes that answer `asked`.
    pub(crate) fn bytes(&self, asked: &Completions) -> Vec<u8> {
        let said = match self {
            Self::Shown => "ok".to_owned(),
            Self::Declined => "no".to_owned(),
            Self::Find(filter) => format!("find;{}", plain(filter)),
            Self::Pick(number) => format!("pick;{number}"),
            Self::Keep(text) => format!("none;{}", plain(text)),
        };
        let said = format!("c;{};{said}", asked.id);
        if !asked.keyed {
            return format!("\x1b[8133~{said}\x07").into_bytes();
        }
        let mut keys = String::new();
        for byte in said.bytes() {
            for digit in [byte >> 4, byte & 0xf] {
                let _ = write!(keys, "\x1b[{}u", KEYED_DIGITS + u32::from(digit));
            }
        }
        keys.push_str(KEYED_END);
        keys.into_bytes()
    }
}

/// `text` as an answer may carry it: it is the last field, so `;` is itself, and
/// a control character — the terminator among them — is left out.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_ANSWER_TEXT)
        .collect()
}

/// What a payload of `OSC 8134` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompletionEvent {
    Asked(Completions),
    Found(Completions),
    /// The shell reads no answer to this request any more.
    Over(u32),
}

/// Reads a payload; `None` for one that is not whole or not known. Nothing is
/// said about it: the shell that sent it lists the matches itself when no answer
/// comes.
pub(crate) fn parse(payload: &[u8]) -> Option<CompletionEvent> {
    let mut fields = payload.split(|&byte| byte == b';');
    let letter = fields.next()?;
    let id = number(fields.next()?)?;
    let wrap = match letter {
        b"q" | b"k" => CompletionEvent::Asked,
        b"f" => CompletionEvent::Found,
        b"x" => return Some(CompletionEvent::Over(id)),
        _ => return None,
    };
    let more = fields.next()? == b"1";
    let typed = text(fields.next()?);
    let word = text(fields.next()?);
    let heads = number(fields.next()?)? as usize;
    if heads > MAX_ITEMS {
        return None;
    }
    let mut groups = Vec::with_capacity(heads);
    for _ in 0..heads {
        let (order, title) = fields.next()?.split_first()?;
        groups.push(CompletionGroup {
            title: text(title),
            sorted: *order == b's',
        });
    }
    let kinds = fields.next()?;
    if kinds.len() > MAX_ITEMS {
        return None;
    }
    let mut numbers = fields.next()?.split(|&byte| byte == b',');
    let mut places = fields.next()?.split(|&byte| byte == b',');
    let mut items = Vec::with_capacity(kinds.len());
    for &kind in kinds {
        let group = match places.next()? {
            b"-" => None,
            place => Some(number(place)? as usize).filter(|&place| place < heads),
        };
        items.push(Completion {
            number: number(numbers.next()?)?,
            word: text(fields.next()?),
            description: String::new(),
            kind: CompletionKind::of(kind),
            group,
        });
    }
    for item in &mut items {
        item.description = text(fields.next()?);
    }
    Some(wrap(Completions {
        id,
        typed,
        word,
        more,
        keyed: letter == b"k",
        groups,
        items,
    }))
}

fn number(field: &[u8]) -> Option<u32> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// A field's text: its `%XX` decoded, read as UTF-8 as far as it is, and a
/// control character in it shown as the character that stands for what cannot be
/// shown (a file's name may hold any). The text is only shown: a match goes back
/// to the shell by its number.
fn text(field: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        let decoded = (byte == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(value) => {
                bytes.push(value);
                rest = after.get(2..).unwrap_or_default();
            }
            None => {
                bytes.push(byte);
                rest = after;
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    if text.chars().any(char::is_control) {
        text.chars()
            .map(|ch| if ch.is_control() { '\u{fffd}' } else { ch })
            .collect()
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(payload: &str) -> Completions {
        match parse(payload.as_bytes()) {
            Some(CompletionEvent::Asked(all)) => all,
            other => panic!("not a request: {other:?}"),
        }
    }

    #[test]
    fn the_typed_word_is_as_wide_as_the_line_draws_it() {
        let wide = |typed: &str| {
            Completions {
                typed: typed.to_owned(),
                ..Completions::default()
            }
            .typed_columns()
        };
        assert_eq!(wide(""), 0);
        assert_eq!(wide("src/m\\ a"), 8);
        assert_eq!(wide("写真/ş"), 6);
        assert_eq!(wide("e\u{301}t"), 2, "a mark takes no cell of its own");
    }

    /// The request as the first scripts that send it print it. **It stays as it
    /// is**: a shell goes on running the script it was started with after bateri
    /// is updated, so a change to the wire adds a fixture beside this one.
    #[test]
    fn a_request_is_read_column_by_column() {
        let all = asked(
            "q;7;0;src/m\\ a;src/m a;2;sfiles;uactions;dfc;1,2,5;0,0,1;\
             src/m a%3Bb/;src/m a%25.rs;map;;;draw it",
        );
        assert_eq!((all.id, all.more), (7, false));
        assert_eq!((&*all.typed, &*all.word), ("src/m\\ a", "src/m a"));
        assert_eq!(
            all.groups,
            [
                CompletionGroup {
                    title: "files".to_owned(),
                    sorted: true,
                },
                CompletionGroup {
                    title: "actions".to_owned(),
                    sorted: false,
                },
            ]
        );
        let item = |number, word: &str, description: &str, kind, group| Completion {
            number,
            word: word.to_owned(),
            description: description.to_owned(),
            kind,
            group: Some(group),
        };
        assert_eq!(
            all.items,
            [
                item(1, "src/m a;b/", "", CompletionKind::Folder, 0),
                item(2, "src/m a%.rs", "", CompletionKind::File, 0),
                item(5, "map", "draw it", CompletionKind::Program, 1),
            ]
        );
    }

    #[test]
    fn a_request_without_heads_and_one_that_was_cut_short() {
        let all = asked("q;1;1;;;0;o-;1,2;-,-;--all;x;;");
        assert!(all.more && all.groups.is_empty() && all.typed.is_empty());
        assert_eq!(all.items[0].group, None);
        assert_eq!(all.items[1].kind, CompletionKind::Other);
        // A letter a later script adds, and a field after the last.
        assert_eq!(
            asked("q;1;0;;;0;Z;1;-;x;;later").items[0].kind,
            CompletionKind::Other
        );
    }

    #[test]
    fn what_a_filter_found_and_the_end_of_a_wait() {
        let Some(CompletionEvent::Found(found)) = parse(b"f;3;0;%3Bq;;0;;;") else {
            panic!("the answer to find was not read");
        };
        assert_eq!((found.id, &*found.typed), (3, ";q"));
        assert!(found.items.is_empty(), "nothing found is an answer");
        assert_eq!(parse(b"x;3"), Some(CompletionEvent::Over(3)));
    }

    #[test]
    fn a_payload_that_is_not_whole_is_nothing() {
        for payload in [
            "",
            "q",
            "q;x;0",
            "z;1",
            "q;1;0;;;0;ff;1,2;-,-;only one",
            "q;1;0;;;0;ff;1;-,-;a;b;;",
            "q;1;0;;;3;sa;f;1;-;a;",
            "q;1;0;;;1;;f;1;-;a;",
        ] {
            assert_eq!(parse(payload.as_bytes()), None, "{payload:?}");
        }
        let long = "f".repeat(MAX_ITEMS + 1);
        assert_eq!(parse(format!("q;1;0;;;0;{long}").as_bytes()), None);
    }

    /// A file's name may hold any byte: it is shown as far as it can be, and
    /// never carries a control character into what draws it.
    #[test]
    fn a_name_that_is_not_text_is_still_shown() {
        assert_eq!(text(b"a%0Ab%1B[2J"), "a\u{fffd}b\u{fffd}[2J");
        assert_eq!(text(b"\xffx"), "\u{fffd}x");
        assert_eq!(text(b"50%"), "50%");
        assert_eq!(text(b"%zz%2"), "%zz%2");
        assert_eq!(text("%25şöğ".as_bytes()), "%şöğ");
    }

    /// The answers' bytes. A change here is a change of the wire: the shells that
    /// are open read these.
    #[test]
    fn the_answers_are_one_sequence_each() {
        let said = |answer: CompletionAnswer<'_>| {
            let asked = asked("q;12;0;;;0;;;");
            String::from_utf8(answer.bytes(&asked)).expect("an answer is text")
        };
        assert_eq!(said(CompletionAnswer::Shown), "\x1b[8133~c;12;ok\x07");
        assert_eq!(said(CompletionAnswer::Declined), "\x1b[8133~c;12;no\x07");
        assert_eq!(said(CompletionAnswer::Pick(3)), "\x1b[8133~c;12;pick;3\x07");
        assert_eq!(
            said(CompletionAnswer::Find("a;ş")),
            "\x1b[8133~c;12;find;a;ş\x07"
        );
        // What was typed or pasted into the list cannot end the sequence early.
        assert_eq!(
            said(CompletionAnswer::Keep("a\x07\n\x1bb")),
            "\x1b[8133~c;12;none;ab\x07"
        );
        assert_eq!(
            said(CompletionAnswer::Keep(&"x".repeat(5000))).len(),
            "\x1b[8133~c;12;none;\x07".len() + MAX_ANSWER_TEXT
        );
        // To a shell that binds the answer as keys, no byte of it is text.
        let keys = CompletionAnswer::Keep("ş").bytes(&asked("k;1;0;;;0;;;"));
        let keys = String::from_utf8(keys).expect("text");
        let digits: String = keys
            .strip_suffix("\x1b[57651u")
            .expect("the end")
            .split_terminator('u')
            .map(|key| {
                let code: u32 = key
                    .strip_prefix("\x1b[")
                    .expect("a key")
                    .parse()
                    .expect("code");
                char::from_digit(code - 57664, 16).expect("a digit")
            })
            .collect();
        let want: String = "c;1;none;ş"
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(digits, want);
    }
}
