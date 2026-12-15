//! @mentions as both apps' composers write them: the `@query` being typed,
//! and the picked names turned into Signal's placeholders on sending.

use std::ops::Range;

/// An `@query` being typed at `cursor`: the `@` must start the text or
/// follow a space, and the query has no spaces yet.
pub fn mention_query(text: &str, cursor: usize) -> Option<(Range<usize>, String)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) || query.chars().count() > 30 {
        return None;
    }
    if !before[..at].is_empty() && !before[..at].ends_with(char::is_whitespace) {
        return None;
    }
    Some((at..cursor, query.to_owned()))
}

/// Turns the picked "@Name"s still in `text` into Signal's placeholders,
/// with who each one mentions, in order, and moves `styles` (spans over
/// `text`) to match. A mention you've since edited stays as plain text.
pub fn encode_mentions(
    text: &str,
    picked: &[(String, String)],
    styles: &[signal_store::StyleSpan],
) -> (String, Vec<String>, Vec<signal_store::StyleSpan>) {
    let mut hits: Vec<(usize, usize, &str)> = Vec::new();
    for (display, aci) in picked {
        let mut from = 0;
        while let Some(pos) = text.get(from..).and_then(|rest| rest.find(display.as_str())) {
            let start = from + pos;
            let end = start + display.len();
            if hits.iter().all(|(s, l, _)| end <= *s || start >= s + l) {
                hits.push((start, display.len(), aci));
                break;
            }
            from = end;
        }
    }
    hits.sort_by_key(|(start, _, _)| *start);
    let mut body = String::with_capacity(text.len());
    let mut last = 0;
    for (start, len, _) in &hits {
        body.push_str(&text[last..*start]);
        body.push(crate::mapping::MENTION_PLACEHOLDER);
        last = start + len;
    }
    body.push_str(&text[last..]);
    // Where a position in `text` lands in `body`: each mention before it
    // shrinks to a placeholder; one inside a mention moves to its edge.
    let placeholder = crate::mapping::MENTION_PLACEHOLDER.len_utf8();
    let moved = |at: usize, end: bool| {
        let mut shift = 0usize;
        let mut at = at;
        for (start, len, _) in &hits {
            if *start < at && at < start + len {
                at = if end { start + len } else { *start };
            }
            if start + len <= at {
                shift += len - placeholder;
            }
        }
        at - shift
    };
    let styles = styles
        .iter()
        .filter_map(|s| {
            let (start, end) = (moved(s.start, false), moved(s.start + s.len, true));
            (end > start).then_some(signal_store::StyleSpan { start, len: end - start, style: s.style })
        })
        .collect();
    (body, hits.into_iter().map(|(_, _, aci)| aci.to_owned()).collect(), styles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_starts_a_mention_after_a_space() {
        assert_eq!(mention_query("hi @al", 6), Some((3..6, "al".into())));
        assert_eq!(mention_query("@", 1), Some((0..1, String::new())));
        assert_eq!(mention_query("me@example", 10), None, "an email address");
        assert_eq!(mention_query("hi @al ice", 10), None, "a space ends it");
    }

    #[test]
    fn picked_mentions_become_placeholders_in_order() {
        let alice = ("@Alice Liddell".to_owned(), "a".to_owned());
        let bob = ("@Bob".to_owned(), "b".to_owned());
        let (body, acis, _) = encode_mentions("@Bob and @Alice Liddell, @Bob", &[alice.clone(), bob.clone(), bob.clone()], &[]);
        assert_eq!(body, "\u{FFFC} and \u{FFFC}, \u{FFFC}");
        assert_eq!(acis, ["b", "a", "b"]);
        // Edited away: plain text.
        let (body, acis, _) = encode_mentions("@Ali", &[alice], &[]);
        assert_eq!((body.as_str(), acis.len()), ("@Ali", 0));
    }
}
