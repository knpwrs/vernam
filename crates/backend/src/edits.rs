//! When a sent message can be edited, following Desktop
//! (`ts/util/canEditMessage.dom.ts`): your own text messages, for a day (any
//! time in Note to Self), up to ten times.

use signal_store::{Direction, Message, StyleSpan};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Desktop's `MESSAGE_MAX_EDIT_COUNT`.
pub const MAX_EDITS: u32 = 10;

pub fn can_edit(message: &Message, note_to_self: bool, now: i64) -> bool {
    message.direction == Direction::Outgoing
        && !message.deleted
        && !message.body.is_empty()
        // A poll's body is its question; polls can't be edited.
        && message.poll.is_none()
        // Nor view-once messages (Desktop's `handleEditMessage`).
        && message.view_once.is_none()
        && (note_to_self || (now - message.sent_at).abs() <= DAY_MS)
        && (note_to_self || message.edit_count < MAX_EDITS)
}

/// A message's formatting carried over to its edited text, for an editor
/// that can't show it (the terminal's): spans before the changed part stay,
/// spans after it move with the text, and a span the change falls in grows
/// or shrinks to cover what took its place, so a spoiler still hides what's
/// where it was. Spans are byte ranges, as `StyleSpan` keeps them.
pub fn carry_styles(old: &str, new: &str, styles: &[StyleSpan]) -> Vec<StyleSpan> {
    let mut prefix = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let most = old.len().min(new.len()) - prefix;
    let mut suffix = old.bytes().rev().zip(new.bytes().rev()).take(most).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let moved = |at: usize| at + new_end - old_end;
    styles
        .iter()
        .filter_map(|span| {
            let (start, end) = (span.start, span.start + span.len);
            let (start, end) = if end <= prefix {
                (start, end)
            } else if start >= old_end {
                (moved(start), moved(end))
            } else {
                (start.min(prefix), if end > old_end { moved(end) } else { new_end })
            };
            (end > start && end <= new.len()).then_some(StyleSpan { start, len: end - start, style: span.style })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use signal_store::{ConversationId, DeliveryStatus};

    fn ours(sent_at: i64, body: &str) -> Message {
        Message {
            id: 1,
            conversation_id: ConversationId::direct("a"),
            sent_at,
            received_at: sent_at,
            direction: Direction::Outgoing,
            author: None,
            author_name: None,
            body: body.into(),
            status: DeliveryStatus::Delivered,
            reactions: Vec::new(),
            quote: None,
            attachments: Vec::new(),
            link_preview: None,
            deleted: false,
            kept_deleted: false,
            edited: false,
            expires_in: 0,
            expire_start: None,
            edit_count: 0,
            notice: None,
            mentions: Vec::new(),
            styles: Vec::new(),
            cta: None,
            deleted_by_admin: None,
            long_text: None,
            poll: None,
            view_once: None,
            content: None,
            sealed_sender: Vec::new(),
            is_read: true,
        }
    }

    #[test]
    fn a_day_ten_times_text_only() {
        let now = 10 * DAY_MS;
        assert!(can_edit(&ours(now - DAY_MS, "hi"), false, now));
        assert!(!can_edit(&ours(now - DAY_MS - 1, "hi"), false, now));
        assert!(can_edit(&ours(now - 30 * DAY_MS, "hi"), true, now), "Note to Self: any time");
        assert!(!can_edit(&ours(now, ""), false, now), "a photo without a caption");
        let poll = Message { poll: Some(signal_store::Poll::new("Q".into(), vec!["A".into(), "B".into()], false)), ..ours(now, "Q") };
        assert!(!can_edit(&poll, false, now), "a poll");
        assert!(!can_edit(&Message { edit_count: MAX_EDITS, ..ours(now, "hi") }, false, now));
        assert!(!can_edit(&Message { direction: Direction::Incoming, ..ours(now, "hi") }, false, now));
        assert!(!can_edit(&Message { deleted: true, ..ours(now, "hi") }, false, now));
    }

    #[test]
    fn styles_move_with_the_edited_text() {
        use signal_store::TextStyle::{Bold, Spoiler};
        let span = |start, len, style| StyleSpan { start, len, style };
        // "the killer is X": X a spoiler, "killer" bold.
        let styles = [span(4, 6, Bold), span(14, 1, Spoiler)];
        // A typo fixed before both: they move.
        assert_eq!(carry_styles("teh killer is X", "the killer is X", &styles), styles);
        assert_eq!(carry_styles("the killer is X", "so the killer is X", &styles), vec![span(7, 6, Bold), span(17, 1, Spoiler)]);
        // Text after them changes: they stay.
        assert_eq!(carry_styles("the killer is X", "the killer is X!", &styles), styles);
        // The spoiler's own text changed: it covers the new text.
        assert_eq!(carry_styles("the killer is X", "the killer is Yvonne", &styles), vec![span(4, 6, Bold), span(14, 6, Spoiler)]);
        // A change inside the bold word keeps it bold; text typed right
        // after it isn't.
        assert_eq!(carry_styles("the killer is X", "the kiler is X", &styles), vec![span(4, 5, Bold), span(13, 1, Spoiler)]);
        assert_eq!(carry_styles("the killer is X", "the killers is X", &styles), vec![span(4, 6, Bold), span(15, 1, Spoiler)]);
        // Removed with its text, a span goes.
        assert_eq!(carry_styles("the killer is X", "the killer is ", &styles), vec![span(4, 6, Bold)]);
        // Multibyte text stays on character boundaries.
        let emoji = [span(0, 4, Spoiler)];
        assert_eq!(carry_styles("🥾 hike", "🥾 hikes", &emoji), emoji);
        assert_eq!(carry_styles("🥾 hike", "🎒 hike", &emoji), emoji);
    }
}
