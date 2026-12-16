//! Notifications for new messages, under the GUI's rules
//! (`AppState::maybe_notify`, from `signal_backend::notifications`): not
//! for the chat you're looking at, a blocked chat, or a muted one (but for
//! a mention or reply in a muted group, as the account says), showing
//! what Settings › Notifications › Show says. During the catch-up they
//! wait, and once it's done the last one shows, as the GUI's do.
//!
//! The GUI posts through macOS's notification center, which only answers
//! a process in an app bundle; a terminal program isn't one. So the
//! terminal shows them, through its own escape sequence: OSC 9 (iTerm2),
//! OSC 777 (WezTerm, Ghostty, foot) or OSC 99 (kitty). Elsewhere, and
//! inside tmux or screen (which would swallow them), there's none, and the
//! bell rings instead if "Terminal bell" is on. Those terminals can't take
//! a notification down, so one stays after its chat is read.

use signal_backend::notifications::{self, Mentions, NotificationSetting};
use signal_store::{Conversation, ConversationId, Message};

use super::{App, Msg};

/// How the terminal shows a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// `ESC ] 9 ; text BEL`: iTerm2's, one line of text.
    Osc9,
    /// `ESC ] 777 ; notify ; title ; body BEL`: rxvt's, in WezTerm,
    /// Ghostty and foot.
    Osc777,
    /// `ESC ] 99 ; … ESC \`: kitty's, a title then a body.
    Osc99,
}

impl Protocol {
    /// The terminal's, from its environment (`var` reads a variable).
    pub fn detect(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        // A multiplexer sets its own TERM; what's outside it can't be told.
        if var("TMUX").is_some() || var("STY").is_some() {
            return None;
        }
        let program = var("TERM_PROGRAM").unwrap_or_default();
        let term = var("TERM").unwrap_or_default();
        match program.as_str() {
            "iTerm.app" => return Some(Self::Osc9),
            "WezTerm" | "ghostty" => return Some(Self::Osc777),
            _ => {}
        }
        if term == "xterm-kitty" || var("KITTY_WINDOW_ID").is_some() {
            Some(Self::Osc99)
        } else if term == "xterm-ghostty" {
            Some(Self::Osc777)
        } else if term.starts_with("foot") {
            Some(Self::Osc777)
        } else {
            None
        }
    }

    /// The escape sequence that shows `title` and `body`; `id` tells
    /// kitty's apart (its chunks of one share it). Control
    /// characters go (one could end the sequence early), and so do the
    /// separators each field can't hold.
    pub fn escape(self, id: u64, title: &str, body: &str) -> String {
        let clean = |text: &str, separator: Option<char>| -> String {
            text.chars().map(|c| if c.is_control() || Some(c) == separator { ' ' } else { c }).collect()
        };
        match self {
            Self::Osc9 => {
                let mut text = clean(&format!("{title}: {body}"), None);
                // `9;4;…` is a progress report to some terminals.
                if text.starts_with(|c: char| c.is_ascii_digit()) {
                    text.insert(0, ' ');
                }
                format!("\x1b]9;{text}\x07")
            }
            Self::Osc777 => format!("\x1b]777;notify;{};{}\x07", clean(title, Some(';')), clean(body, None)),
            Self::Osc99 => {
                format!("\x1b]99;i={id}:d=0:p=title;{}\x1b\\\x1b]99;i={id}:d=1:p=body;{}\x1b\\", clean(title, None), clean(body, None))
            }
        }
    }
}

/// A notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub title: String,
    pub body: String,
}

/// Where notifications go and what waits.
#[derive(Debug, Default)]
pub struct Notify {
    /// How the terminal shows them; `None` (as in tests): not at all.
    pub protocol: Option<Protocol>,
    /// The newest message from the catch-up, for when it's done.
    held: Option<(ConversationId, i64, Mentions)>,
    /// Shown after the next draw, which writes them to the terminal.
    pub posted: Vec<Posted>,
    /// Notifications since the last key, for the terminal's status
    /// (`app::status`): shown in any terminal, as the protocol needs no
    /// detecting.
    pub unseen: Option<Unseen>,
}

/// Notifications not seen yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unseen {
    pub count: usize,
    /// The newest one's text.
    pub newest: String,
    /// Their chats: once all are read (here or on another device), they're
    /// forgotten, as the GUI takes read chats' notifications down.
    pub chats: Vec<ConversationId>,
    /// One says a group is gone: its notice doesn't make the chat unread, so
    /// these wait for a key, whatever is read.
    pub group_gone: bool,
    /// When the newest came: only a chat list read after it can say they're
    /// read (one started before may not have the message yet).
    pub at: std::time::Instant,
}

impl Notify {
    /// Forgets what waits (the account went).
    pub fn clear(&mut self) {
        self.held = None;
        self.posted.clear();
        self.unseen = None;
    }
}

/// A new message's chat and the message, read for its notification.
pub struct Found {
    conversation: ConversationId,
    mentions: Mentions,
    chat: Option<Conversation>,
    message: Option<Message>,
}

impl App {
    /// A new message came (`Event::Incoming`).
    pub(super) fn on_incoming(&mut self, conversation: ConversationId, message_id: i64, mentions: Mentions) {
        if self.catching_up.is_some() {
            self.notify.held = Some((conversation, message_id, mentions));
            return;
        }
        if self.looking_at(&conversation) {
            return;
        }
        let db = self.backend.db().clone();
        let id = conversation.clone();
        self.query(
            async move { (db.conversation(&id).await.ok().flatten(), db.message(message_id).await.ok().flatten()) },
            move |(chat, message)| Msg::Notification(Found { conversation, mentions, chat, message }),
        );
    }

    /// The catch-up is done: the last message held notifies now.
    pub(super) fn release_held_notification(&mut self) {
        if let Some((conversation, message_id, mentions)) = self.notify.held.take() {
            self.on_incoming(conversation, message_id, mentions);
        }
    }

    /// The chat is in front of someone looking at it.
    fn looking_at(&self, conversation: &ConversationId) -> bool {
        self.present() && !self.call_shown && self.chat_on_screen() && self.chat.as_ref().is_some_and(|chat| chat.id == *conversation)
    }

    /// Shows the notification for what `on_incoming` read, or rings the
    /// bell in its place.
    pub(super) fn on_notification(&mut self, found: Found) {
        let Found { conversation, mentions, chat, message } = found;
        let (Some(chat), Some(message)) = (chat, message) else { return };
        // Opened meanwhile.
        if self.looking_at(&conversation) {
            return;
        }
        let prefs = &self.prefs;
        let showing = prefs.content != NotificationSetting::Off && self.notify.protocol.is_some();
        // With notifications off, the bell follows their rules.
        let rules = if prefs.content == NotificationSetting::Off { NotificationSetting::NameAndMessage } else { prefs.content };
        let Some((title, body)) = notifications::message_notification(&chat, &message, mentions, rules, |s| prefs.flag(s)) else { return };
        self.post(conversation, title, body, showing);
    }

    /// A group ended or an admin removed us (`Event::GroupGone`), under the
    /// GUI's rules (`AppState::notify_group_gone`).
    pub(super) fn on_group_gone(&mut self, conversation: ConversationId, message_id: i64) {
        if self.catching_up.is_some() || self.looking_at(&conversation) {
            return;
        }
        let db = self.backend.db().clone();
        let id = conversation.clone();
        self.query_then(async move { notifications::read_group_gone(&db, &id, message_id).await }, move |app, found| {
            let Some((chat, message, by)) = found else { return };
            let content = app.prefs.content;
            let showing = content != NotificationSetting::Off && app.notify.protocol.is_some();
            let rules = if content == NotificationSetting::Off { NotificationSetting::NameAndMessage } else { content };
            if let Some((title, body)) = notifications::group_gone_notification(&chat, &message, by, rules) {
                app.post(conversation, title, body, showing);
                if let Some(unseen) = &mut app.notify.unseen {
                    unseen.group_gone = true;
                }
            }
        });
    }

    /// Counts a notification as unseen, and shows it or rings the bell.
    fn post(&mut self, conversation: ConversationId, title: String, body: String, showing: bool) {
        let prefs = &self.prefs;
        if prefs.content != NotificationSetting::Off {
            let now = std::time::Instant::now();
            let unseen = self.notify.unseen.get_or_insert_with(|| Unseen { count: 0, newest: String::new(), chats: Vec::new(), group_gone: false, at: now });
            unseen.count += 1;
            unseen.at = now;
            unseen.newest = format!("{title}: {body}");
            if !unseen.chats.contains(&conversation) {
                unseen.chats.push(conversation);
            }
        }
        if showing {
            self.bell |= prefs.sound;
            self.notify.posted.push(Posted { title, body });
        } else if prefs.bell {
            self.bell = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn the_terminal_says_how_it_notifies() {
        assert_eq!(Protocol::detect(env(&[("TERM_PROGRAM", "iTerm.app")])), Some(Protocol::Osc9));
        assert_eq!(Protocol::detect(env(&[("TERM_PROGRAM", "WezTerm")])), Some(Protocol::Osc777));
        assert_eq!(Protocol::detect(env(&[("TERM_PROGRAM", "ghostty")])), Some(Protocol::Osc777));
        assert_eq!(Protocol::detect(env(&[("TERM", "xterm-kitty")])), Some(Protocol::Osc99));
        assert_eq!(Protocol::detect(env(&[("TERM", "foot")])), Some(Protocol::Osc777));
        assert_eq!(Protocol::detect(env(&[("TERM_PROGRAM", "Apple_Terminal")])), None);
        assert_eq!(Protocol::detect(env(&[("TERM_PROGRAM", "iTerm.app"), ("TMUX", "/tmp/tmux")])), None);
    }

    #[test]
    fn escapes_hold_no_control_characters() {
        assert_eq!(Protocol::Osc9.escape(1, "Ana", "Hi\x07\x1b]there"), "\x1b]9;Ana: Hi  ]there\x07");
        assert_eq!(Protocol::Osc9.escape(1, "4", "x"), "\x1b]9; 4: x\x07");
        assert_eq!(Protocol::Osc777.escape(1, "Leo; in House", "a;b"), "\x1b]777;notify;Leo  in House;a;b\x07");
        assert_eq!(
            Protocol::Osc99.escape(3, "Ana", "Hi\nthere"),
            "\x1b]99;i=3:d=0:p=title;Ana\x1b\\\x1b]99;i=3:d=1:p=body;Hi there\x1b\\"
        );
    }
}
