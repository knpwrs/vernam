//! What a chat's menu and its message request bar offer, and how they
//! word their confirmations, as Signal Desktop does: the app's menus and
//! dialogs and the terminal app's commands both read them from here.
//! Wording is Desktop's English (`ConversationHeader.dom.tsx`,
//! `MessageRequestActions.dom.tsx`, `MessageRequestActionsConfirmation.dom.tsx`).

use signal_store::{Conversation, ConversationKind, MessageRequestResponse};

const HOUR_MS: i64 = 60 * 60 * 1000;
/// Desktop's mute choices ("Until…" with a date picker isn't here yet);
/// "Always" is [`crate::MUTED_ALWAYS`].
pub const MUTE_FOR: [(&str, i64); 4] =
    [("1 hour", HOUR_MS), ("8 hours", 8 * HOUR_MS), ("1 day", 24 * HOUR_MS), ("1 week", 7 * 24 * HOUR_MS)];

const MINUTE: u32 = 60;
const HOUR: u32 = 60 * MINUTE;
const DAY: u32 = 24 * HOUR;
const WEEK: u32 = 7 * DAY;
/// Desktop's timer choices (`DEFAULT_DURATIONS_IN_SECONDS`).
pub const TIMER_CHOICES: [u32; 8] = [0, 4 * WEEK, WEEK, DAY, 8 * HOUR, HOUR, 5 * MINUTE, 30];
/// Desktop's custom-time ranges for each of [`crate::notice_text::TIMER_UNITS`]
/// (the upper bound is exclusive).
pub const CUSTOM_TIME_RANGES: [(u32, u32); 5] = [(1, 60), (1, 60), (1, 24), (1, 7), (1, 5)];

/// Whether a chat's disappearing-message timer can't be changed: the
/// Signal chat, blocked, left, and Desktop's `canChangeTimer` (not in an
/// ended group, and in a group only for those allowed to edit its details).
pub fn timer_locked(chat: &Conversation) -> bool {
    chat.id.is_signal() || chat.blocked || chat.left || chat.ended || (chat.kind == ConversationKind::Group && !chat.can_edit_info)
}

/// Desktop's `isConversationUnread`: marked unread, or anything unread.
pub fn is_unread(chat: &Conversation) -> bool {
    unread(chat.marked_unread, chat.unread_count)
}

pub fn unread(marked_unread: bool, unread_count: u32) -> bool {
    marked_unread || unread_count > 0
}

/// What a chat adds to the unread badges, as Desktop's `countUnreadStats`:
/// its unread messages, or one when it's marked unread; nothing when it's
/// muted, a group we left, or blocked (`_canCountConversation`, which skips
/// blocked chats from commit e0b7792).
pub fn badge_count(chat: &Conversation) -> u32 {
    // The deleted-account chat can't be opened to read (Desktop always
    // mutes it, commit 66e6083).
    if chat.muted || chat.left || chat.blocked || chat.id.is_deleted_account() {
        return 0;
    }
    if chat.unread_count > 0 { chat.unread_count } else { u32::from(chat.marked_unread) }
}

/// Desktop's toast when the pinned chats are full (`pinnedConversationsFull`).
pub fn pinned_full(limit: usize) -> String {
    format!("You can only pin up to {limit} chats")
}

/// A confirmation: its title, what it says, and its button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub title: String,
    pub body: String,
    pub ok: &'static str,
}

/// The chat menu's Block and Unblock confirmations.
pub fn block_chat(title: &str, group: bool, block: bool) -> Confirmation {
    let (heading, body, ok) = match (block, group) {
        (true, false) => (format!("Block {title}?"), "Blocked people won't be able to call you or send you messages.", "Block"),
        (true, true) => (
            format!("Block {title}?"),
            "You will no longer receive messages or updates from this group and members won't be able to add you to this group again.",
            "Block",
        ),
        (false, false) => (format!("Unblock {title}?"), "You will be able to message and call each other.", "Unblock"),
        (false, true) => (format!("Unblock {title}?"), "Group members will be able to add you to this group again.", "Unblock"),
    };
    Confirmation { title: heading, body: body.into(), ok }
}

/// The chat menu's "Delete chat?": gone here and from your other devices.
/// A group we're still in says so (Desktop's
/// `DeleteMessagesConfirmationDialog`, `areWeMember`).
pub fn delete_chat(chat: &Conversation) -> Confirmation {
    Confirmation {
        title: "Delete chat?".into(),
        body: if chat.kind == ConversationKind::Group && crate::group_actions::in_group(chat) {
            "All messages in this chat will be deleted from all your devices. You will still be a member of this group."
        } else {
            "All messages in this chat will be deleted from all your devices."
        }
        .into(),
        ok: "Delete",
    }
}

/// The name Desktop's `ContactName` shows with `preferFirstName`: here, the
/// title's first word.
pub fn first_name(title: &str) -> &str {
    title.split_whitespace().next().unwrap_or(title)
}

/// A chat as Desktop's request confirmations name it: a person's first
/// name, a group's whole title.
pub fn short_title(chat: &Conversation) -> &str {
    if chat.kind == ConversationKind::Group { &chat.title } else { first_name(&chat.title) }
}

/// Whether the message request bar takes the composer's place (Desktop's
/// `CompositionArea`: blocked, or a request not yet accepted).
pub fn shows_bar(chat: &Conversation) -> bool {
    !chat.id.is_reserved() && chat.kind != ConversationKind::NoteToSelf && (chat.blocked || !chat.accepted)
}

/// The message request bar's buttons, as Desktop's
/// `MessageRequestActions` shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestActions {
    pub block: bool,
    pub delete: bool,
    pub report: bool,
    pub unblock: bool,
    pub accept: bool,
}

/// What the bar offers for `chat` (nothing when it isn't shown).
pub fn request_actions(chat: &Conversation) -> RequestActions {
    actions(shows_bar(chat), chat.blocked, chat.reported)
}

fn actions(shown: bool, blocked: bool, reported: bool) -> RequestActions {
    RequestActions {
        block: shown && !blocked,
        delete: shown && (reported || blocked),
        report: shown && !reported,
        unblock: shown && blocked,
        accept: shown && !blocked,
    }
}

/// The bar's `blocking` confirmation.
pub fn request_block(chat: &Conversation) -> Confirmation {
    let name = short_title(chat);
    let (title, body) = if chat.kind == ConversationKind::Group {
        (
            format!("Block and Leave {name}?"),
            "You will no longer receive messages or updates from this group and members won't be able to add you to this group again.",
        )
    } else {
        (format!("Block {name}?"), "Blocked people won't be able to call you or send you messages.")
    };
    Confirmation { title, body: body.into(), ok: "Block" }
}

/// The bar's `unblocking` confirmation, which accepts the request.
pub fn request_unblock(chat: &Conversation) -> Confirmation {
    let body = if chat.kind == ConversationKind::Group {
        "Group members will be able to add you to this group again."
    } else {
        "You will be able to message and call each other."
    };
    Confirmation { title: format!("Unblock {}?", short_title(chat)), body: body.into(), ok: "Unblock" }
}

/// The bar's `deleting` confirmation.
pub fn request_delete(chat: &Conversation) -> Confirmation {
    if chat.kind == ConversationKind::Group {
        Confirmation {
            title: format!("Delete and Leave {}?", short_title(chat)),
            body: "You will leave this group, and it will be deleted from all your devices.".into(),
            ok: "Delete and Leave",
        }
    } else {
        Confirmation { title: "Delete chat?".into(), body: "This chat will be deleted from all of your devices.".into(), ok: "Delete" }
    }
}

/// The `reportingAndMaybeBlocking` confirmation's title.
pub const REPORT_TITLE: &str = "Report as spam?";
/// Its buttons: Report and Block (not offered when blocked already) and
/// Report Spam.
pub const REPORT_AND_BLOCK: &str = "Report and Block";
pub const REPORT_SPAM: &str = "Report Spam";

/// What the report confirmation says: about the person, or for a group,
/// about who invited us (`added_by`, by name, when known).
pub fn report_body(group: bool, added_by: Option<&str>) -> String {
    match (group, added_by) {
        (false, _) => "Signal will be notified that this person may be sending spam. Signal can’t see the content of any chats.".to_owned(),
        (true, None) => "Signal will be notified that the person who invited you to this group may be sending spam. Signal can’t see the content of any chats.".to_owned(),
        (true, Some(name)) => format!(
            "Signal will be notified that {}, who invited you to this group, may be sending spam. Signal can’t see the content of any chats.",
            first_name(name)
        ),
    }
}

/// Desktop's toasts once a spam report is made (`ToastType.ReportedSpam`
/// and `ReportedSpamAndBlocked`).
pub fn answered_toast(answer: MessageRequestResponse) -> Option<&'static str> {
    match answer {
        MessageRequestResponse::Spam => Some("Reported as spam."),
        MessageRequestResponse::BlockAndSpam => Some("Reported as spam and blocked."),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notice_text::format_timer_long;

    #[test]
    fn timer_labels_match_desktop() {
        let labels: Vec<String> = TIMER_CHOICES.iter().map(|s| format_timer_long(*s)).collect();
        assert_eq!(labels, ["Off", "4 weeks", "1 week", "1 day", "8 hours", "1 hour", "5 minutes", "30 seconds"]);
    }

    #[test]
    fn unread_chats_offer_mark_as_read() {
        assert!(!unread(false, 0));
        assert!(unread(true, 0));
        assert!(unread(false, 2));
    }

    #[test]
    fn first_names_are_the_titles_first_word() {
        assert_eq!(first_name("Maya Chen"), "Maya");
        assert_eq!(first_name(""), "");
    }

    #[test]
    fn the_bar_offers_what_desktop_does() {
        let request = actions(true, false, false);
        assert!(request.block && request.report && request.accept && !request.delete && !request.unblock);
        let blocked = actions(true, true, false);
        assert!(blocked.unblock && blocked.delete && blocked.report && !blocked.block && !blocked.accept);
        let reported = actions(true, false, true);
        assert!(reported.delete && !reported.report);
        assert_eq!(actions(false, true, true), RequestActions { block: false, delete: false, report: false, unblock: false, accept: false });
    }
}
