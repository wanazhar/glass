//! Terminal cell widths; never split a displayed grapheme or emit control codes.
//!
//! Rust characters are Unicode scalar values, not terminal cells. A flag,
//! combined accent, or ZWJ emoji is one displayed unit even though it is made
//! from several scalars. These helpers therefore segment before measuring,
//! clipping, or wrapping. They are visual-layer operations only: editor and
//! protocol coordinates remain byte/character based as documented by their
//! owning modules.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Iterate extended grapheme clusters in a display string.
pub fn graphemes(s: &str) -> impl Iterator<Item = &str> {
    UnicodeSegmentation::graphemes(s, true)
}

/// Iterate extended grapheme clusters with their byte offsets.
pub fn grapheme_indices(s: &str) -> impl Iterator<Item = (usize, &str)> {
    UnicodeSegmentation::grapheme_indices(s, true)
}

/// Whether a byte offset is an extended grapheme boundary.
pub fn is_grapheme_boundary(s: &str, offset: usize) -> bool {
    offset == s.len() || grapheme_indices(s).any(|(index, _)| index == offset)
}

/// Next extended grapheme boundary after `at`. When `at` is inside a cluster,
/// this is the end of that cluster.
pub fn next_grapheme_boundary(s: &str, at: usize) -> usize {
    let at = at.min(s.len());
    for (index, cluster) in grapheme_indices(s) {
        let end = index + cluster.len();
        if at < end {
            return end;
        }
    }
    s.len()
}

/// Previous extended grapheme boundary before `at`. When `at` is inside a
/// cluster, this is the start of that cluster.
pub fn prev_grapheme_boundary(s: &str, at: usize) -> usize {
    let at = at.min(s.len());
    let mut previous = 0;
    for (index, cluster) in grapheme_indices(s) {
        if at <= index {
            return previous;
        }
        if at < index + cluster.len() {
            return index;
        }
        previous = index;
    }
    previous
}

/// Width of one scalar when it is intentionally handled on its own.
///
/// Prefer [`width`] or [`grapheme_width`] for user-visible text; this helper
/// remains for callers that expand or classify individual source characters.
pub fn char_width(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// Width of one displayed grapheme cluster in terminal cells.
pub fn grapheme_width(g: &str) -> usize {
    if g.chars().all(char::is_control) {
        0
    } else {
        UnicodeWidthStr::width(g)
    }
}

/// Display width in terminal cells, including emoji ZWJ sequences,
/// regional-indicator pairs, combining marks, and script ligatures.
pub fn width(s: &str) -> usize {
    if s.chars().any(char::is_control) {
        return graphemes(s).map(grapheme_width).sum();
    }
    UnicodeWidthStr::width(s)
}

/// Clip to at most `limit` terminal cells without dividing a grapheme.
pub fn clip(s: &str, limit: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for g in graphemes(s) {
        if g.chars().all(char::is_control) {
            continue;
        }
        let n = grapheme_width(g);
        if used + n > limit {
            break;
        }
        out.push_str(g);
        used += n;
    }
    out
}

/// Wrap to at most `limit` terminal cells per row without dividing a grapheme.
///
/// A cluster wider than the row cannot be represented truthfully and is not
/// emitted; the original text remains owned by the caller/copy path.
pub fn wrap(s: &str, limit: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    let limit = limit.max(1);
    for g in graphemes(s) {
        if g == "\n" {
            lines.push(String::new());
            used = 0;
            continue;
        }
        if g.chars().all(char::is_control) {
            continue;
        }
        let n = grapheme_width(g);
        if used + n > limit && used > 0 {
            lines.push(String::new());
            used = 0;
        }
        if n <= limit {
            lines.last_mut().unwrap().push_str(g);
            used += n;
        }
    }
    lines
}

/// Wrap plain prose at word boundaries, splitting oversized words by cell width.
pub fn wrap_words(s: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(1);
    let mut rows = Vec::new();
    for paragraph in s.split('\n') {
        let mut row = String::new();
        for word in paragraph.split_whitespace() {
            if !row.is_empty() && width(&row) + 1 + width(word) > limit {
                rows.push(std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row.push(' ');
            }
            let chunks = wrap(word, limit);
            for (index, chunk) in chunks.iter().enumerate() {
                if index > 0 {
                    rows.push(std::mem::take(&mut row));
                }
                row.push_str(chunk);
            }
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prose_wraps_at_words_and_bounds_long_tokens() {
        assert_eq!(wrap_words("773 in · 151 out", 19), ["773 in · 151 out"]);
        assert_eq!(
            wrap_words("Reading and editing files", 19),
            ["Reading and editing", "files"]
        );
        for line in wrap_words("界界界界 abcdefghijklmnopqrstuvwxyz", 5) {
            assert!(width(&line) <= 5);
        }
    }
    #[test]
    fn wide_and_combining_text_obeys_cell_limits() {
        assert_eq!(width("界e\u{301}"), 3);
        assert_eq!(clip("界ab", 3), "界a");
        for line in wrap("界界abc\ne\u{301}", 3) {
            assert!(width(&line) <= 3);
        }
        assert_eq!(clip("\x1b\nhello", 3), "hel");
    }

    #[test]
    fn zwj_flags_and_combining_marks_are_single_display_units() {
        for text in ["👩‍💻", "🇯🇵", "e\u{301}", "か\u{3099}"] {
            let expected = if text.starts_with('e') { 1 } else { 2 };
            assert_eq!(width(text), expected, "{text:?}");
            assert_eq!(clip(text, expected), text);
            assert_eq!(wrap(text, expected).concat(), text);
        }
    }

    #[test]
    fn wrapping_never_separates_zwj_or_combining_graphemes() {
        let text = "ab👩‍💻cd e\u{301}🇯🇵界";
        for width_limit in 1..=12 {
            for row in wrap(text, width_limit) {
                assert!(width(&row) <= width_limit.max(1));
                assert!(!row.contains('\u{200d}') || row.contains("👩‍💻"));
                if row.contains('\u{301}') {
                    assert!(row.contains("e\u{301}"), "split combining row: {row:?}");
                }
            }
        }
        assert_eq!(wrap("xx👩‍💻yy", 4), ["xx👩‍💻", "yy"]);
    }

    #[test]
    fn grapheme_indices_expose_original_byte_offsets() {
        let text = "a👩‍💻e\u{301}";
        let parts = grapheme_indices(text).collect::<Vec<_>>();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1].1, "👩‍💻");
        assert_eq!(&text[parts[1].0..parts[2].0], "👩‍💻");
    }
    #[test]
    fn grapheme_boundaries_do_not_enter_joined_or_combined_text() {
        let text = "a👩‍💻e\u{301}";
        let joined_start = text.find('👩').unwrap();
        let joined_end = joined_start + "👩‍💻".len();
        assert!(is_grapheme_boundary(text, joined_start));
        assert!(is_grapheme_boundary(text, joined_end));
        assert!(!is_grapheme_boundary(text, joined_start + '👩'.len_utf8()));
        assert_eq!(next_grapheme_boundary(text, joined_start), joined_end);
        assert_eq!(prev_grapheme_boundary(text, joined_end), joined_start);
        let inside_scalar = joined_start + 1;
        assert_eq!(next_grapheme_boundary(text, inside_scalar), joined_end);
        assert_eq!(prev_grapheme_boundary(text, inside_scalar), joined_start);
    }
}
