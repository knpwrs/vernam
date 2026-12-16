//! A new message's notification: whether it shows and what it says, as
//! Desktop decides (`ts/services/notifications.preload.ts`,
//! `isAllowedByConversation`, `getNotificationDataForMessage`). The app
//! posts it to macOS and the terminal app to the terminal; both follow
//! these rules.

use signal_store::{Conversation, ConversationKind, Direction, Message};

use crate::AccountSetting;

/// Settings key: "Push notification sounds", `"true"` when on (off until
/// set, as Desktop's `audioNotification`).
pub const SETTING_NOTIFICATION_SOUNDS: &str = "notification_sounds";

/// What notifications show (Desktop's Settings → Notifications).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationSetting {
    #[default]
    NameAndMessage,
    NameOnly,
    NoNameOrMessage,
    Off,
}

impl NotificationSetting {
    pub const KEY: &str = "notifications.content";

    pub fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("name") => Self::NameOnly,
            Some("none") => Self::NoNameOrMessage,
            Some("off") => Self::Off,
            _ => Self::NameAndMessage,
        }
    }

    pub fn as_setting(self) -> &'static str {
        match self {
            Self::NameAndMessage => "message",
            Self::NameOnly => "name",
            Self::NoNameOrMessage => "none",
            Self::Off => "off",
        }
    }

    /// Title and body for a message from `sender` (in `group`, if any).
    pub fn text(self, sender: &str, group: Option<&str>, preview: &str) -> (String, String) {
        let name = match group {
            Some(group) => format!("{sender} in {group}"),
            None => sender.to_owned(),
        };
        match self {
            Self::NameAndMessage => (name, preview.to_owned()),
            Self::NameOnly => (name, "New Message".into()),
            Self::NoNameOrMessage | Self::Off => ("Signal".into(), "New Message".into()),
        }
    }
}

/// What a new message says about us, for notifications in muted chats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mentions {
    pub mentions_me: bool,
    pub replies_to_me: bool,
}

/// Desktop's `isAllowedByConversation` for a muted chat: never a 1:1
/// chat; in a group, a mention or a reply to us when those notify while
/// muted (on by default). `flag` says whether an account setting is on.
pub fn allowed_while_muted(direct: bool, mentions: Mentions, flag: impl Fn(AccountSetting) -> bool) -> bool {
    !direct
        && ((mentions.mentions_me && flag(AccountSetting::NotifyMentionsIfMuted))
            || (mentions.replies_to_me && flag(AccountSetting::NotifyRepliesIfMuted)))
}

/// A new message's notification, title and body, or `None` where Desktop
/// shows none: notifications off, the message read meanwhile (on another
/// device), its chat blocked, or muted (but for what
/// [`allowed_while_muted`] lets through). Whether its chat is in front
/// is the caller's to check.
pub fn message_notification(
    chat: &Conversation,
    message: &Message,
    mentions: Mentions,
    setting: NotificationSetting,
    flag: impl Fn(AccountSetting) -> bool,
) -> Option<(String, String)> {
    if setting == NotificationSetting::Off || message.is_read {
        return None;
    }
    let group = chat.kind == ConversationKind::Group;
    if chat.blocked || (chat.muted && !allowed_while_muted(!group, mentions, flag)) {
        return None;
    }
    let sender = if group { message.author_name.clone().unwrap_or_else(|| "Unknown".into()) } else { chat.title.clone() };
    // Desktop shows a request's notifications without what it says
    // (`getNotificationTextForMessage`).
    let preview = if chat.accepted { preview(message) } else { "Message Request".into() };
    Some(setting.text(&sender, group.then_some(chat.title.as_str()), &preview))
}

/// The notification for a group ending or an admin removing us
/// (`Event::GroupGone`, Desktop commit 100b0cd7), `by` whoever did it:
/// `None` with notifications off, or in a blocked or muted chat.
pub fn group_gone_notification(chat: &Conversation, message: &Message, by: Option<String>, setting: NotificationSetting) -> Option<(String, String)> {
    let notice = message.notice.as_ref()?;
    if setting == NotificationSetting::Off || chat.blocked || chat.muted {
        return None;
    }
    let by = by.unwrap_or_else(|| "Unknown".into());
    let preview = crate::notice_text::notice_text(notice, |_| by.clone());
    Some(setting.text(&by, Some(&chat.title), &preview))
}

/// What [`group_gone_notification`] needs, read from the database.
pub async fn read_group_gone(
    db: &signal_store::AppDb,
    conversation: &signal_store::ConversationId,
    message_id: i64,
) -> Option<(Conversation, Message, Option<String>)> {
    let (chat, message) = (db.conversation(conversation).await.ok()??, db.message(message_id).await.ok()??);
    let by = match &message.notice {
        Some(signal_store::Notice::Group { by: Some(by), .. }) => db.display_names(std::slice::from_ref(by)).await.ok()?.into_iter().next(),
        _ => None,
    };
    Some((chat, message, by.map(|(_, name)| name)))
}

/// A notification's text for a message: its text, or what it holds.
pub fn preview(message: &Message) -> String {
    // Desktop's "📊 Poll: …" (`getNotificationDataForMessage`).
    if let Some(poll) = &message.poll {
        return signal_store::poll_preview(&poll.question);
    }
    if let Some(view_once) = message.view_once {
        return signal_store::view_once_preview(view_once, message.attachments.first()).into();
    }
    if let Some(content) = &message.content {
        let sender =
            (message.direction == Direction::Incoming).then(|| message.author_name.clone().unwrap_or_else(|| "Unknown contact".into()));
        return signal_store::content_preview(content, sender.as_deref(), None);
    }
    if !message.body.is_empty() {
        // Spoilers stay hidden (Desktop shows "■■■■").
        let body = signal_store::hide_spoilers(&message.body, &message.styles);
        let text: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
        return text.chars().take(300).collect();
    }
    match message.attachments.first() {
        Some(a) => signal_store::attachment_preview(a).into(),
        None => "New Message".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_text_follows_the_setting() {
        let text = |s: NotificationSetting| s.text("Alice", Some("Hikers"), "See you at 9");
        assert_eq!(text(NotificationSetting::NameAndMessage), ("Alice in Hikers".into(), "See you at 9".into()));
        assert_eq!(text(NotificationSetting::NameOnly), ("Alice in Hikers".into(), "New Message".into()));
        assert_eq!(text(NotificationSetting::NoNameOrMessage), ("Signal".into(), "New Message".into()));
        for s in [NotificationSetting::NameOnly, NotificationSetting::NoNameOrMessage, NotificationSetting::Off] {
            assert_eq!(NotificationSetting::from_setting(Some(s.as_setting())), s);
        }
    }

    #[test]
    fn muted_chats_notify_only_for_mentions_and_replies_in_groups() {
        let on = |_| true;
        let mention = Mentions { mentions_me: true, replies_to_me: false };
        let reply = Mentions { mentions_me: false, replies_to_me: true };
        assert!(allowed_while_muted(false, mention, on) && allowed_while_muted(false, reply, on));
        assert!(!allowed_while_muted(true, mention, on), "never a 1:1 chat");
        assert!(!allowed_while_muted(false, Mentions::default(), on));
        assert!(!allowed_while_muted(false, mention, |s| s != AccountSetting::NotifyMentionsIfMuted));
        assert!(allowed_while_muted(false, reply, |s| s != AccountSetting::NotifyMentionsIfMuted));
    }
}
