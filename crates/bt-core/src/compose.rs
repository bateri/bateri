//! The text an input method is composing — a dead key waiting for its letter,
//! a word still being converted — laid out as cells on the caret's row.
//!
//! **It is not in the line yet**: the program has not heard of it and may
//! never. So it is drawn *over* the cells from the caret on, in the surface
//! that holds the caret (the grid or the dock), and nothing under it moves:
//! once it is typed the program prints it in the same columns, and once it is
//! given up the cells it covered are back as they were.
//!
//! The cells go out through the surface's own sink ([`crate::Session::frame`],
//! [`crate::Session::dock`]), in place of the ones they cover, so width, face
//! and the caret's inversion are the ordinary cells'.

use crate::cluster::{Clusters, Walk};
use crate::color::LinearRgba;
use crate::session::{Cell, UnderlineStyle};

/// What is being composed and where the input method's caret is in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Compose {
    /// Without control characters: they have no place in a row.
    text: String,
    /// A character index into `text`.
    caret: usize,
}

/// One cluster of the text, at its column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    /// The characters it is made of, in the text.
    start: usize,
    end: usize,
    head: char,
    width: u16,
    col: u16,
}

/// The text laid out on a row ([`Compose::place`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placed<'a> {
    text: &'a str,
    row: u16,
    /// The columns it covers, half-open.
    start: u16,
    end: u16,
    caret: u16,
    pieces: Vec<Piece>,
}

impl Compose {
    /// `caret` is in UTF-16 units, as the system's text input counts; past the
    /// end it is the end, inside a character it is after it.
    pub(crate) fn new(text: &str, caret: usize) -> Self {
        let mut units = 0;
        let mut before = 0;
        let mut kept = String::with_capacity(text.len());
        for ch in text.chars() {
            let inside = units < caret;
            units += ch.len_utf16();
            if !ch.is_control() {
                kept.push(ch);
                before += usize::from(inside);
            }
        }
        Self {
            text: kept,
            caret: before,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Lays the text out from the caret's cell `(row, col)`, on a row whose
    /// columns are `floor..cols`; `None` when there is nothing to show.
    ///
    /// It starts at the caret. Where it would run past the row's end — a
    /// column kept for the caret when it stands after the text — it moves
    /// left, over the text before the caret. Text wider than the row is
    /// shown around its caret, like a field that scrolls.
    pub(crate) fn place(&self, row: u16, col: u16, floor: u16, cols: u16) -> Option<Placed<'_>> {
        if self.is_empty() {
            return None;
        }
        let room = usize::from(cols.checked_sub(floor)?);
        let mut clusters = Vec::new();
        Walk::new().run(self.text.chars(), |cluster| {
            if cluster.width > 0 {
                clusters.push(cluster);
            }
        });
        let total: usize = clusters.iter().map(|cluster| cluster.width).sum();
        // A caret inside a cluster stands after it.
        let before: usize = clusters
            .iter()
            .filter(|cluster| cluster.start < self.caret)
            .map(|cluster| cluster.width)
            .sum();
        if total == 0 || room == 0 {
            return None;
        }
        let wanted = total + usize::from(before == total);
        let mut dropped = 0;
        let mut skip = 0;
        let start = if wanted <= room {
            usize::from(col.max(floor)).min(usize::from(cols) - wanted)
        } else {
            while before - dropped >= room && skip < clusters.len() {
                dropped += clusters[skip].width;
                skip += 1;
            }
            usize::from(floor)
        };
        let mut pieces = Vec::with_capacity(clusters.len() - skip);
        let mut at = start;
        for cluster in &clusters[skip..] {
            if at + cluster.width > usize::from(cols) {
                break;
            }
            // audit: `at + width ≤ cols` and the width is 1 or 2, so every
            // number here fits the `u16` the row's width came in.
            pieces.push(Piece {
                start: cluster.start,
                end: cluster.end,
                head: cluster.head,
                width: cluster.width as u16,
                col: at as u16,
            });
            at += cluster.width;
        }
        Some(Placed {
            text: &self.text,
            row,
            start: start as u16,
            end: at as u16,
            caret: ((start + before - dropped) as u16).min(cols - 1),
            pieces,
        })
    }
}

impl Placed<'_> {
    /// The column the text starts at: where a candidate window belongs.
    pub(crate) fn start(&self) -> u16 {
        self.start
    }

    /// The column of the input method's caret.
    pub(crate) fn caret(&self) -> u16 {
        self.caret
    }

    /// Whether the text stands over `cell` — either half of a wide one: half a
    /// glyph is not left showing beside it.
    pub(crate) fn covers(&self, cell: &Cell) -> bool {
        let width = if cell.wide { 2 } else { 1 };
        cell.row == self.row
            && cell.col < self.end
            && u32::from(cell.col) + width > u32::from(self.start)
    }

    /// Sends the text's cells, every column underlined — how a text not typed
    /// yet is marked everywhere on the system.
    pub(crate) fn draw(
        &self,
        ink: LinearRgba,
        ground: Option<LinearRgba>,
        clusters: &mut Clusters,
        mut sink: impl FnMut(Cell),
    ) {
        for piece in &self.pieces {
            let chars = || self.text.chars().skip(piece.start);
            let lead = Cell {
                col: piece.col,
                row: self.row,
                ch: (piece.head != ' ').then_some(piece.head),
                fg: ink,
                bg: ground,
                bold: false,
                italic: false,
                underline: UnderlineStyle::Single,
                underline_color: None,
                strikeout: false,
                wide: piece.width == 2,
                cluster: (piece.end - piece.start > 1)
                    .then(|| clusters.push_chars(chars().take(piece.end - piece.start)))
                    .flatten(),
                continues: false,
            };
            sink(lead);
            if piece.width == 2 {
                sink(Cell {
                    col: piece.col + 1,
                    ch: None,
                    wide: false,
                    cluster: None,
                    ..lead
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Theme;

    /// The placed text as `(start, caret, columns)`, a wide cell's second
    /// column as `_`.
    fn placed(text: &str, caret: usize, col: u16, floor: u16, cols: u16) -> (u16, u16, String) {
        let compose = Compose::new(text, caret);
        let placed = compose.place(0, col, floor, cols).expect("nothing placed");
        let mut row = String::new();
        let mut at = placed.start();
        placed.draw(
            Theme::BATERI.foreground_linear(),
            None,
            &mut Clusters::default(),
            |cell| {
                assert_eq!(cell.col, at, "a column was skipped");
                assert_eq!(cell.underline, UnderlineStyle::Single);
                at += 1;
                row.push(cell.ch.unwrap_or('_'));
            },
        );
        assert_eq!(at, placed.end);
        (placed.start(), placed.caret(), row)
    }

    fn cell(col: u16, wide: bool) -> Cell {
        Cell {
            col,
            row: 0,
            ch: Some('x'),
            fg: Theme::BATERI.foreground_linear(),
            bg: None,
            bold: false,
            italic: false,
            underline: UnderlineStyle::None,
            underline_color: None,
            strikeout: false,
            wide,
            cluster: None,
            continues: false,
        }
    }

    #[test]
    fn a_dead_key_stands_in_the_carets_cell_and_the_caret_after_it() {
        assert_eq!(placed("~", 1, 5, 0, 80), (5, 6, "~".into()));
        // An input method that says no place in the text says its end.
        assert_eq!(placed("´", usize::MAX, 0, 0, 80), (0, 1, "´".into()));
    }

    #[test]
    fn the_caret_is_counted_in_utf16_and_stands_between_characters() {
        // `𠮷` is two units and two columns, `a` one of each.
        assert_eq!(placed("𠮷a", 2, 0, 0, 80), (0, 2, "𠮷_a".into()));
        assert_eq!(placed("𠮷a", 1, 0, 0, 80), (0, 2, "𠮷_a".into()));
        assert_eq!(placed("𠮷a", 0, 0, 0, 80), (0, 0, "𠮷_a".into()));
    }

    #[test]
    fn at_the_end_of_the_row_it_moves_left_and_keeps_the_caret_in_the_row() {
        assert_eq!(placed("~", 1, 9, 0, 10), (8, 9, "~".into()));
        // With the caret inside the text no column is kept after it.
        assert_eq!(placed("かな", 1, 9, 0, 10), (6, 8, "か_な_".into()));
    }

    #[test]
    fn text_wider_than_the_row_is_shown_around_its_caret() {
        assert_eq!(placed("abcdef", 6, 3, 0, 4), (0, 3, "def".into()));
        assert_eq!(placed("abcdef", 0, 3, 0, 4), (0, 0, "abcd".into()));
        // A wide character that does not fit whole is not drawn at all.
        assert_eq!(placed("かなか", 0, 0, 0, 5), (0, 0, "か_な_".into()));
    }

    #[test]
    fn it_never_enters_the_columns_before_the_floor() {
        assert_eq!(placed("abc", 3, 2, 2, 5), (2, 4, "bc".into()));
        assert_eq!(Compose::new("~", 1).place(0, 2, 2, 2), None);
        assert_eq!(Compose::new("~", 1).place(0, 0, 3, 2), None);
    }

    #[test]
    fn nothing_to_draw_is_nothing_placed() {
        assert_eq!(Compose::new("", 0).place(0, 0, 0, 80), None);
        assert_eq!(Compose::new("\t\u{1b}", 2).place(0, 0, 0, 80), None);
        assert_eq!(placed("a\tb", 3, 0, 0, 80), (0, 2, "ab".into()));
    }

    #[test]
    fn a_wide_cell_is_covered_by_either_half() {
        let compose = Compose::new("ab", 2);
        let placed = compose.place(0, 4, 0, 80).expect("nothing placed");
        assert!(placed.covers(&cell(3, true)), "its right half is under `a`");
        assert!(!placed.covers(&cell(3, false)));
        assert!(placed.covers(&cell(4, false)) && placed.covers(&cell(5, true)));
        assert!(!placed.covers(&cell(6, false)));
        assert!(!placed.covers(&Cell {
            row: 1,
            ..cell(4, false)
        }));
    }
}
