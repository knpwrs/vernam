//! Which actions a message's menu offers, following Desktop's
//! `MessageContextMenu` and the rules behind it, for every client of the
//! backend: the app's menu and the terminal app's both ask here. Editing
//! ([`crate::edits`]), deleting ([`crate::deletes`]) and forwarding
//! ([`crate::forwards`]) have their own modules.

use signal_store::{Conversation, DeliveryStatus, Direction, Message};

/// Settings key: `"true"` once Desktop's admin delete confirmation was
/// confirmed; it isn't shown again.
pub const SETTING_ADMIN_DELETE_EDUCATION_SEEN: &str = "admin_delete_education_seen";

/// Desktop's "Pin message for..." choices: how long, in seconds (`None`
/// for forever).
pub const PIN_DURATIONS: [(&str, Option<u32>); 4] =
    [("24 hours", Some(86_400)), ("7 days", Some(7 * 86_400)), ("30 days", Some(30 * 86_400)), ("Forever", None)];

/// Whether replies and reactions are offered in a chat (Desktop's
/// `canReplyOrReact`): not in an ended group, a blocked chat or a message
/// request, nor the Signal chat. A chat not loaded yet offers them.
pub fn can_reply_or_react(chat: Option<&Conversation>) -> bool {
    chat.is_none_or(|c| !c.ended && !c.id.is_signal() && !c.blocked && c.accepted)
}

/// Whether a message itself takes a reply or a reaction: a message, not a
/// timeline notice, and not deleted.
pub fn can_reply_or_react_to(message: &Message) -> bool {
    message.notice.is_none() && !message.deleted
}

/// Whether messages can be pinned in a chat (Desktop's `canPinMessages`):
/// by whoever may change the group's details (anyone in a 1:1 chat), not in
/// an ended group, the Signal chat nor a message request, where nothing is
/// sent (commit 533c68af).
pub fn can_pin(chat: &Conversation) -> bool {
    !chat.id.is_signal() && chat.accepted && chat.can_edit_info && !chat.ended
}

/// Whether a message's menu offers "Pin" or "Unpin" in a chat that allows
/// pins: anything but a deleted message or a notice.
pub fn can_pin_message(message: &Message) -> bool {
    !message.deleted && message.notice.is_none()
}

/// Whether a message's menu offers "Retry Send": ours, failed for some or
/// all, and not deleted since.
pub fn can_retry_send(message: &Message) -> bool {
    message.direction == Direction::Outgoing
        && matches!(message.status, DeliveryStatus::Failed | DeliveryStatus::PartialSent)
        && !message.deleted
}

/// Whether a poll can be voted in: one still open, not deleted (nor only
/// kept from a delete), in a chat we can still send to (not one we left,
/// blocked, an ended group, a message request or the Signal chat).
pub fn can_vote(message: &Message, chat: Option<&Conversation>) -> bool {
    message.poll.as_ref().is_some_and(|p| !p.ended) && can_vote_in(message, chat)
}

/// [`can_vote`] but for the poll being open: what lets a poll's options be
/// clicked while it's open.
pub fn can_vote_in(message: &Message, chat: Option<&Conversation>) -> bool {
    !message.deleted
        && !message.kept_deleted
        && !message.conversation_id.is_signal()
        && chat.is_none_or(|c| !c.left && !c.blocked && !c.ended && c.accepted)
}

/// Whether a message's menu offers "End poll": our own poll, until it's
/// ended, in a group that hasn't.
pub fn can_end_poll(message: &Message, chat: Option<&Conversation>) -> bool {
    message.direction == Direction::Outgoing
        && message.poll.as_ref().is_some_and(|p| !p.ended)
        && !message.deleted
        && !chat.is_some_and(|c| c.ended)
}
