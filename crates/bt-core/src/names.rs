//! The names programs give, before the application draws them: cleaned of what would change how the
//! words round them read, bounded, and a view's title without the program's name it begins with.
//!
//! The program wrote them, so a name with a line break, a direction override or a thousand
//! characters must not look like the application's own words, whether a tab, a pane's header or a
//! list says it.

/// The most characters of a title the strip keeps. A design constant, not measured: a
/// sentence-long title would push the rest off the strip before the width could cut it.
pub const TITLE_LIMIT: usize = 48;

/// The most characters of a place or a program's name the strip keeps (the same reason).
pub const NAME_LIMIT: usize = 32;

/// The most characters a tab, a list and the summary card are given of a view's title: they cut
/// it by the room they have.
pub const VIEW_TITLE_LIMIT: usize = 160;

/// What a view shows, of the title its program gave it (`Files`) or its terminal (`lspen · photos`,
/// as a program writes it for any terminal): cleaned, and without the `program`'s name at its
/// start, which every surface says first. `None` when nothing else is left.
///
/// The name is only the name when something that parts words follows it: a space, `: `, or a dot
/// or a dash with spaces round it. `lspenx` is a title of its own.
pub(crate) fn shown_by_view(program: Option<&str>, title: &str) -> Option<String> {
    let title = clean(title, VIEW_TITLE_LIMIT);
    let shown = program
        .map(|program| clean(program, NAME_LIMIT))
        .filter(|program| !program.is_empty())
        .and_then(|program| after_name(&title, &program))
        .unwrap_or(&title);
    (!shown.is_empty()).then(|| shown.to_owned())
}

/// What follows `name` at the start of `title`, whatever the letters' case; `None` when the title
/// does not begin with it.
fn after_name<'a>(title: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = title.chars();
    for letter in name.chars() {
        if !rest.next()?.to_lowercase().eq(letter.to_lowercase()) {
            return None;
        }
    }
    let rest = rest.as_str();
    if rest.is_empty() {
        return Some(rest);
    }
    if let Some(shown) = rest.strip_prefix(": ") {
        return Some(shown);
    }
    let shown = rest.strip_prefix(' ')?;
    Some(
        ["· ", "- ", "– ", "— ", "| "]
            .iter()
            .find_map(|mark| shown.strip_prefix(mark))
            .unwrap_or(shown),
    )
}

/// `text` as the application may show it: control characters gone, line breaks and runs of spaces one
/// space, the characters that hide or reverse text gone, and at most `limit` characters with a
/// trailing "…" when it was cut.
pub fn clean(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() {
            gap = !out.is_empty();
            continue;
        }
        if c.is_control() || hides_or_reverses(c) {
            continue;
        }
        if gap {
            out.push(' ');
            gap = false;
        }
        out.push(c);
    }
    if out.chars().count() <= limit {
        return out;
    }
    // One character of the limit is the ellipsis; a space or a joiner before it would dangle.
    let end = out
        .char_indices()
        .nth(limit.saturating_sub(1))
        .map_or(out.len(), |(at, _)| at);
    let kept = out[..end].trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200d}');
    format!("{kept}…")
}

/// The characters that take no room but change what reads: zero-width spaces and marks, the
/// embeddings and overrides of text direction, and the byte-order mark. The zero-width joiner
/// is not among them: an emoji sequence is made with it.
fn hides_or_reverses(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200c}'
            | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_that_begins_with_the_programs_name_says_only_what_it_shows() {
        let shown = |title| shown_by_view(Some("lspen"), title);
        for title in [
            "photos",
            "lspen photos",
            "lspen · photos",
            "LSPEN - photos",
            "lspen — photos",
            "lspen: photos",
            "  lspen\n·  photos ",
        ] {
            assert_eq!(shown(title).as_deref(), Some("photos"), "{title:?}");
        }
        // The name alone says nothing more, and a word that only begins like it is not it.
        assert_eq!(shown("lspen"), None);
        assert_eq!(shown(" \u{200b}"), None);
        assert_eq!(shown("lspenx").as_deref(), Some("lspenx"));
        assert_eq!(shown("lspen-old").as_deref(), Some("lspen-old"));
        // A program that gave no name.
        assert_eq!(
            shown_by_view(None, "lspen photos").as_deref(),
            Some("lspen photos")
        );
    }
}
