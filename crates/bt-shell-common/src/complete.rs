//! The list of what a shell offers for the word at its caret: which matches it
//! shows and in what order, what a key does in it, and where its card stands.
//!
//! The request and its answers are `bt_core::complete`'s; the card that draws
//! this and hears the keys is the platform's.
//!
//! - **The matches come once** ([`Completions`]) and typing narrows them here:
//!   nothing is asked of the shell while the person types, unless the request
//!   could not carry them all ([`List::wants`]).
//! - **Order.** Unfiltered, a match stands under its head, in the shell's order
//!   or by name, as the head says. Filtered, the best comes first and the heads
//!   are gone ([`Rank`]).
//! - **Place** ([`place`]). The words stand over the word being completed, so the
//!   eye goes straight up or down to them. The filter is on the line's side of
//!   the card: the card grows and shrinks at its far end and the filter never
//!   moves while one types in it.

use std::collections::HashSet;
use std::sync::Arc;

use bt_core::{Completion, CompletionAnswer, Completions};

use crate::palette::fold::Folded;
use crate::palette::matching::fuzzy;

/// The card's measures, in points; its family is the palette's.
pub const RADIUS: f64 = 12.0;
/// The filter's band.
pub const FIELD: f64 = 34.0;
pub const ROW: f64 = 24.0;
pub const HEAD: f64 = 22.0;
/// Over the first row and under the last.
pub const PAD: f64 = 6.0;
/// From the card's edge to a row's.
pub const INSET: f64 = 6.0;
pub const ROW_RADIUS: f64 = 6.0;
/// From a row's edge to its mark.
pub const LEAD: f64 = 8.0;
pub const ICON: f64 = 16.0;
pub const ICON_GAP: f64 = 7.0;
/// What a row keeps free at its end.
pub const END: f64 = 12.0;
pub const WORD_SIZE: f64 = 13.0;
pub const DESCRIPTION_SIZE: f64 = 12.0;
/// Between the words' column and the descriptions'.
pub const DESCRIPTION_GAP: f64 = 18.0;
/// The words' column takes at most this many letters before a description
/// starts after its own word.
pub const WORD_COLUMN: usize = 30;
/// Where the words begin, from the card's left edge.
pub const TEXT_X: f64 = INSET + LEAD + ICON + ICON_GAP;
/// A description with less room than this is left out.
pub const DESCRIPTION_LEAST: f64 = 60.0;

const MAX_LIST: f64 = 318.0;
const MIN_WIDTH: f64 = 240.0;
const MAX_WIDTH: f64 = 620.0;
/// Between the card and the dock's plate, and between the card and a line in the grid.
const DOCK_GAP: f64 = 6.0;
const LINE_GAP: f64 = 4.0;
/// Between the card and the pane's edges.
const EDGE: f64 = 8.0;
/// How far a page key goes.
const PAGE: usize = 8;

/// How well a match answers the filter, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// The word goes on with it from what is typed on the line.
    GoesOn,
    /// The word, its last part of a path, or a word in it begins with it.
    Begins,
    /// It is somewhere in the word.
    Within,
    /// It is in the description.
    Described,
}

/// A match on the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Its place in [`List::items`].
    pub item: usize,
    /// The letters of its word the filter found, as places in the word.
    pub marks: Vec<usize>,
}

/// A line of the list and where it stands, from the list's top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub what: What,
    pub top: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// The head with this place in `Completions::groups`.
    Head(usize),
    /// The match with this place in [`List::hits`].
    Row(usize),
}

/// A list on the screen.
#[derive(Debug)]
pub struct List {
    asked: Arc<Completions>,
    /// What the shell found for a filter among all it has, for a request that
    /// does not carry them all.
    found: Option<Completions>,
    /// The filter the shell is looking for.
    looking: Option<String>,
    query: String,
    hits: Vec<Hit>,
    lines: Vec<Line>,
    height: f64,
    cursor: usize,
}

impl List {
    pub fn new(asked: Arc<Completions>) -> Self {
        let mut list = Self {
            asked,
            found: None,
            looking: None,
            query: String::new(),
            hits: Vec::new(),
            lines: Vec::new(),
            height: 0.0,
            cursor: 0,
        };
        list.derive();
        list
    }

    /// The request the list shows.
    pub fn id(&self) -> u32 {
        self.asked.id
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The matches [`Hit::item`] points into.
    pub fn items(&self) -> &Completions {
        match &self.found {
            Some(found) if covers(found, &self.query) => found,
            _ => &self.asked,
        }
    }

    /// The matches the request came with: the card's width is theirs and holds
    /// while one filters.
    pub fn all(&self) -> &Completions {
        &self.asked
    }

    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// The height of the whole list, its paddings included.
    pub fn height(&self) -> f64 {
        self.height
    }

    /// The highlighted match, as a place in [`List::hits`].
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The number the shell knows the highlighted match by.
    pub fn picked(&self) -> Option<u32> {
        let hit = self.hits.get(self.cursor)?;
        Some(self.items().items.get(hit.item)?.number)
    }

    /// The filter is `query` now: the list is derived afresh, its best match
    /// highlighted.
    pub fn filter(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        query.clone_into(&mut self.query);
        self.cursor = 0;
        self.derive();
    }

    /// The filter to ask the shell about ([`CompletionAnswer::Find`]): the
    /// matches in hand are not all there are and none of them were found for this
    /// filter. **One question at a time**: the next is asked when the answer to
    /// the last has come ([`List::take`]).
    pub fn wants(&mut self) -> Option<String> {
        let partial = self.asked.more && !self.query.is_empty() && self.looking.is_none();
        let known = self
            .found
            .as_ref()
            .is_some_and(|found| covers(found, &self.query));
        if !partial || known {
            return None;
        }
        self.looking = Some(self.query.clone());
        self.looking.clone()
    }

    /// The shell's answer to a question of the list ([`List::wants`]). The
    /// highlighted match stays highlighted if the person had moved to it.
    pub fn take(&mut self, found: &Completions) {
        self.looking = None;
        let held = (self.cursor > 0).then(|| self.picked()).flatten();
        self.found = Some(joined(&self.asked, found));
        self.cursor = 0;
        self.derive();
        if let Some(number) = held {
            let items = &self.items().items;
            self.cursor = self
                .hits
                .iter()
                .position(|hit| items[hit.item].number == number)
                .unwrap_or(0);
        }
    }

    /// What the filter's band says at its end: how many there are, and how many
    /// of them the filter finds.
    pub fn count(&self) -> String {
        let many = |count: usize, more: bool| {
            let mut text = grouped(count);
            if more {
                text.push('+');
            }
            text
        };
        let all = many(self.asked.items.len(), self.asked.more);
        if self.query.is_empty() {
            return all;
        }
        format!("{} of {all}", many(self.hits.len(), self.items().more))
    }

    /// What an empty list says; nothing while the shell is still looking.
    pub fn empty(&self) -> &'static str {
        if self.looking.is_some() {
            ""
        } else {
            "No matches"
        }
    }

    /// Highlights the match at `row` of [`List::hits`]; `false` if it was or is
    /// not there.
    pub fn point(&mut self, row: usize) -> bool {
        if row >= self.hits.len() || row == self.cursor {
            return false;
        }
        self.cursor = row;
        true
    }

    /// The row at `y`, from the list's top.
    pub fn row_at(&self, y: f64) -> Option<usize> {
        self.lines.iter().find_map(|line| match line.what {
            What::Row(row) if y >= line.top && y < line.top + line.height => Some(row),
            _ => None,
        })
    }

    /// The span to bring into sight for the highlighted match, from the list's
    /// top: its row with a little room, and the head over it when it is the first
    /// under it.
    pub fn sight(&self) -> Option<(f64, f64)> {
        let at = self
            .lines
            .iter()
            .position(|line| line.what == What::Row(self.cursor))?;
        let row = self.lines[at];
        let top = match at.checked_sub(1).map(|over| self.lines[over]) {
            Some(over) if matches!(over.what, What::Head(_)) => over.top,
            _ => row.top,
        };
        let from = (top - PAD).max(0.0);
        Some((from, row.top + row.height + PAD - from))
    }

    /// What `key` does.
    pub fn press(&mut self, key: Key) -> Act {
        let rows = self.hits.len();
        let go = |list: &mut Self, to: usize| {
            if rows > 0 {
                list.cursor = to;
            }
            Act::Moved
        };
        match key {
            Key::Down => go(self, (self.cursor + 1) % rows.max(1)),
            Key::Up => go(self, (self.cursor + rows.max(1) - 1) % rows.max(1)),
            Key::PageDown => go(self, (self.cursor + PAGE).min(rows.saturating_sub(1))),
            Key::PageUp => go(self, self.cursor.saturating_sub(PAGE)),
            // With nothing to pick the key does nothing, rather than closing a
            // list whose filter one wants to correct.
            Key::Accept => self
                .picked()
                .map_or(Act::Moved, |number| Act::Close(Close::Pick(number))),
            Key::Close => Act::Close(Close::Keep(self.query.clone())),
            Key::EraseWord => Act::Clear,
            Key::EraseNothing => Act::Close(Close::Erase),
            Key::Interrupt => Act::Close(Close::Interrupt),
        }
    }

    fn derive(&mut self) {
        let items = self.items();
        let (hits, headed) = if self.query.is_empty() {
            (listed(items), headed(items))
        } else {
            (found_in(items, &self.query), false)
        };
        let (mut lines, mut y, mut under) = (Vec::with_capacity(hits.len()), PAD, None);
        for (row, hit) in hits.iter().enumerate() {
            let group = items.items[hit.item].group;
            if headed && (row == 0 || group != under) {
                under = group;
                if let Some(head) = group.filter(|&at| !items.groups[at].title.is_empty()) {
                    lines.push(Line {
                        what: What::Head(head),
                        top: y,
                        height: HEAD,
                    });
                    y += HEAD;
                }
            }
            lines.push(Line {
                what: What::Row(row),
                top: y,
                height: ROW,
            });
            y += ROW;
        }
        self.height = if hits.is_empty() {
            2.0 * PAD + ROW + 8.0
        } else {
            y + PAD
        };
        (self.hits, self.lines) = (hits, lines);
    }
}

/// Whether `found` holds every match of `query`: the shell found it for that
/// filter, or for the start of it and nothing was left out.
fn covers(found: &Completions, query: &str) -> bool {
    !query.is_empty() && (found.typed == query || (!found.more && query.starts_with(&found.typed)))
}

/// What the shell found with the matches in hand, in the shell's order. The shell
/// looks for the letters as they are and this list folds them: `Şemsiye.md`, in
/// sight for `sem`, is not in the shell's answer and must not go with it.
fn joined(asked: &Completions, found: &Completions) -> Completions {
    let mut all = found.clone();
    let have: HashSet<u32> = found.items.iter().map(|item| item.number).collect();
    let places: Vec<usize> = asked
        .groups
        .iter()
        .map(|head| {
            let place = all.groups.iter().position(|known| known == head);
            place.unwrap_or_else(|| {
                all.groups.push(head.clone());
                all.groups.len() - 1
            })
        })
        .collect();
    let missing = asked
        .items
        .iter()
        .filter(|item| !have.contains(&item.number));
    all.items.extend(missing.map(|item| Completion {
        group: item.group.and_then(|at| places.get(at).copied()),
        ..item.clone()
    }));
    all.items.sort_by_key(|item| item.number);
    all
}

/// Whether the heads are shown: only when they tell matches apart.
fn headed(all: &Completions) -> bool {
    let mut groups = all.items.iter().map(|item| item.group);
    let first = groups.next().flatten();
    groups.any(|group| group != first)
}

/// All matches in the order of the list: head by head, in the shell's order or by
/// name where the shell says it lists them so.
fn listed(all: &Completions) -> Vec<Hit> {
    let mut order: Vec<usize> = (0..all.items.len()).collect();
    let names: Vec<Vec<char>> = all
        .items
        .iter()
        .map(|item| match item.group.and_then(|at| all.groups.get(at)) {
            Some(group) if group.sorted => Folded::new(&item.word).chars().to_vec(),
            _ => Vec::new(),
        })
        .collect();
    // A stable sort: what has no name to go by keeps the shell's order.
    order.sort_by(|&a, &b| {
        let group = |at: usize| all.items[at].group.unwrap_or(usize::MAX);
        group(a)
            .cmp(&group(b))
            .then_with(|| names[a].cmp(&names[b]))
    });
    order
        .into_iter()
        .map(|item| Hit {
            item,
            marks: Vec::new(),
        })
        .collect()
}

/// The matches `query` finds, best first; among equals the order of the whole
/// list.
///
/// Letters apart (`chadd` for `checkout-address`) are looked for only when
/// nothing holds the filter in one piece: next to words that do, they are noise.
fn found_in(all: &Completions, query: &str) -> Vec<Hit> {
    let query = Folded::new(query).chars().to_vec();
    let order = listed(all);
    if query.is_empty() {
        return order;
    }
    let mut line = Folded::new(&all.word).chars().to_vec();
    let typed = line.len();
    line.extend_from_slice(&query);
    let words: Vec<Folded> = order
        .iter()
        .map(|hit| Folded::new(&all.items[hit.item].word))
        .collect();
    let mut hits: Vec<(Rank, Hit)> = Vec::new();
    for (hit, word) in order.iter().zip(&words) {
        let found = if word.starts_with(&line) {
            Some((Rank::GoesOn, Some(typed)))
        } else if let Some(at) = begins(word, &query) {
            Some((Rank::Begins, Some(at)))
        } else if let Some(at) = word.find(&query) {
            Some((Rank::Within, Some(at)))
        } else {
            let said = &all.items[hit.item].description;
            (!said.is_empty() && Folded::new(said).find(&query).is_some())
                .then_some((Rank::Described, None))
        };
        if let Some((rank, at)) = found {
            let marks = at.map_or_else(Vec::new, |at| {
                (at..at + query.len()).map(|at| word.origin(at)).collect()
            });
            let item = hit.item;
            hits.push((rank, Hit { item, marks }));
        }
    }
    if hits.is_empty() {
        let mut loose: Vec<(f64, Hit)> = order
            .iter()
            .zip(&words)
            .filter_map(|(hit, word)| {
                let found = fuzzy(&query, word)?;
                let item = hit.item;
                Some((
                    found.score,
                    Hit {
                        item,
                        marks: found.marks,
                    },
                ))
            })
            .collect();
        loose.sort_by(|a, b| b.0.total_cmp(&a.0));
        return loose.into_iter().map(|(_, hit)| hit).collect();
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// Where `query` begins the word, its last part of a path or a word in it.
fn begins(word: &Folded, query: &[char]) -> Option<usize> {
    let letters = word.chars();
    if letters.starts_with(query) {
        return Some(0);
    }
    // The last part of a path is what tells its matches apart, a folder's too: the
    // `/` it ends with ends no part.
    let path = letters.strip_suffix(&['/']).unwrap_or(letters);
    let last = path.iter().rposition(|&letter| letter == '/');
    if let Some(at) = last.map(|slash| slash + 1)
        && letters[at..].starts_with(query)
    {
        return Some(at);
    }
    (1..letters.len())
        .find(|&at| !letters[at - 1].is_alphanumeric() && letters[at..].starts_with(query))
}

/// `1,234`.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A key the list has. The letters are the filter's, and so is every key that
/// edits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// ↓, ⌃N.
    Down,
    /// ↑, ⌃P, ⇧Tab.
    Up,
    PageDown,
    PageUp,
    /// Tab, Enter, → at the end of the filter.
    Accept,
    /// Esc, ⌃G.
    Close,
    /// ⌃W.
    EraseWord,
    /// ⌫ in an empty filter.
    EraseNothing,
    /// ⌃C.
    Interrupt,
}

/// What a key did ([`List::press`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// The highlight may have moved.
    Moved,
    /// The filter is emptied.
    Clear,
    Close(Close),
}

/// How a list goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Close {
    /// This match goes on the line. Nothing runs.
    Pick(u32),
    /// What was typed into the filter goes on the line: the person typed it to
    /// the shell, whichever surface was in front.
    Keep(String),
    /// The list goes and the line loses its last letter.
    Erase,
    /// The list goes and the shell is interrupted.
    Interrupt,
}

impl Close {
    /// What the shell is told; `None` when a signal tells it.
    pub fn answer(&self) -> Option<CompletionAnswer<'_>> {
        Some(match self {
            Self::Pick(number) => CompletionAnswer::Pick(*number),
            Self::Keep(text) if CompletionAnswer::carries(text) => CompletionAnswer::Keep(text),
            Self::Keep(_) | Self::Erase => CompletionAnswer::Keep(""),
            Self::Interrupt => return None,
        })
    }

    /// What is pasted behind the answer: a text longer than an answer is (an
    /// address pasted into the filter).
    pub fn paste(&self) -> Option<&str> {
        match self {
            Self::Keep(text) if !CompletionAnswer::carries(text) => Some(text),
            _ => None,
        }
    }

    /// The bytes that follow the answer.
    pub fn bytes(&self) -> &'static [u8] {
        match self {
            Self::Erase => b"\x7f",
            Self::Interrupt => b"\x03",
            Self::Pick(_) | Self::Keep(_) => b"",
        }
    }
}

/// How a word too long for the card is drawn: `lead` letters of its start, an
/// ellipsis, and its letters from `tail` on. Its start and its end both tell it
/// apart; `None` when it fits.
pub fn cut(letters: usize, fits: usize) -> Option<(usize, usize)> {
    if letters <= fits {
        return None;
    }
    let kept = fits.saturating_sub(1);
    let lead = (kept * 3).div_ceil(5);
    Some((lead, letters - (kept - lead)))
}

/// What the card's place is worked out from, in the pane's points from its
/// top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ground {
    /// The pane's size.
    pub pane: (f64, f64),
    /// The caret's cell: its left edge, its top and its size.
    pub caret: (f64, f64),
    pub cell: (f64, f64),
    /// How many cells left of the caret the word being completed begins.
    pub typed: usize,
    /// The top of the dock's plate, when the line is in it.
    pub dock: Option<f64>,
}

/// The card on the pane, in points from its top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// It stands over the line and its filter is at its foot; under the line the
    /// filter is at its top.
    pub over: bool,
}

/// Where the card stands: `width` is what its rows want, `list` the height of all
/// of them. `over` is the side it opened on: it keeps it while it is open.
///
/// Over a dock, always. By a line in the grid, under it where all of it fits and
/// over it where there is more room. `None` where not even two rows fit: the
/// shell lists the matches itself.
pub fn place(ground: &Ground, width: f64, list: f64, over: Option<bool>) -> Option<Card> {
    let (pane_width, pane_height) = ground.pane;
    let width = width
        .clamp(MIN_WIDTH, MAX_WIDTH)
        .min((pane_width - 2.0 * EDGE).max(0.0));
    let word = ground.caret.0 - ground.typed as f64 * ground.cell.0;
    let x = (word - TEXT_X)
        .min(pane_width - EDGE - width)
        .max(EDGE)
        .round();
    let wants = FIELD + list.min(MAX_LIST);
    let head = ground
        .dock
        .map_or(ground.caret.1 - LINE_GAP, |dock| dock - DOCK_GAP);
    let foot = ground.caret.1 + ground.cell.1 + LINE_GAP;
    let above = head - EDGE;
    let below = if ground.dock.is_some() {
        0.0
    } else {
        pane_height - EDGE - foot
    };
    let over = over.unwrap_or(wants > below && above > below);
    let room = if over { above } else { below };
    let least = FIELD + 2.0 * ROW;
    if room < least {
        return None;
    }
    let height = wants.min(room).round();
    Some(Card {
        x,
        y: if over { head - height } else { foot }.round(),
        width: width.round(),
        height,
        over,
    })
}

#[cfg(test)]
mod tests;
