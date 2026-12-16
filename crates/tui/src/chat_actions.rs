//! The open chat's commands for what the GUI's chat menu and message
//! request bar do (`views::chat_menu`, `views::message_request`): mute,
//! pin, mark read or unread, block, delete, report, the disappearing
//! message timer, and `/new` to start a chat by number or username. Their
//! rules and wording come from `signal_backend::chat_actions`, which the
//! GUI reads too. Where the GUI asks first, a command asks in the status
//! line, and the same command again (Enter, since an unconfirmed command
//! stays in the composer) does it.

use std::time::Instant;

use signal_backend::chat_actions::{self as actions, Confirmation};
use signal_backend::notice_text::{TIMER_UNITS, format_timer_long};
use signal_backend::{ChatChange, Command, Event, MUTED_ALWAYS};
use signal_store::{ConversationId, ConversationKind, MessageRequestResponse as Answer};

use super::{App, NOTICE_SHOWN};

/// What the chat commands wait on.
#[derive(Default)]
pub(super) struct ChatActions {
    /// A confirmation asked: the chat, the command, and when.
    asked: Option<(ConversationId, &'static str, Instant)>,
    /// A `/new` lookup waiting for its answer.
    finding: Option<String>,
}

/// The mute choices as typed: `1h` or `1 hour`, and the rest.
const MUTE_HINT: &str = "Mute this chat for… /mute 1h, 8h, 1d, 1w or always";
const TIMER_HINT: &str = "/timer off, 4w, 1w, 1d, 8h, 1h, 5m or 30s, or a custom time like 3d";

impl App {
    /// Runs a chat command: `None` when `name` isn't one, else whether it
    /// was done (false keeps it in the composer).
    pub(super) fn chat_action(&mut self, name: &str, rest: &str) -> Option<bool> {
        let done = match name {
            "new" => return Some(self.find_recipient(rest)),
            "mute" => self.mute(rest),
            "unmute" => self.unmute(),
            "pinchat" | "unpinchat" => self.pin_chat(name == "pinchat"),
            "unread" => self.mark_unread(),
            "read" => self.mark_read(),
            "block" => self.block(),
            "unblock" => self.unblock(),
            "deletechat" => self.delete_chat(),
            "report" => self.report(rest),
            "timer" => self.timer(rest),
            _ => return None,
        };
        Some(done)
    }

    /// The answers the chat commands wait on.
    pub(super) fn on_chat_action_event(&mut self, event: Event) {
        match event {
            Event::RecipientFound { query, result } => {
                if self.chat_actions.finding.as_deref() != Some(query.as_str()) {
                    return;
                }
                self.chat_actions.finding = None;
                match result {
                    Ok(entry) => self.start_conversation(entry),
                    Err(error) => self.say(error.message()),
                }
            }
            Event::MessageRequestAnswered { answer, .. } => {
                if let Some(toast) = actions::answered_toast(answer) {
                    self.say(toast);
                }
                self.conversations_dirty = true;
            }
            _ => {}
        }
    }

    /// Whether `command` was confirmed for the open chat: asked already,
    /// while the question still shows. Otherwise it asks, saying `asked`
    /// and how to go on (`then`).
    fn confirmed(&mut self, command: &'static str, asked: &Confirmation, then: &str) -> bool {
        let Some(id) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return false };
        let confirmed = self.chat_actions.asked.as_ref().is_some_and(|(chat, name, at)| *chat == id && *name == command && at.elapsed() < NOTICE_SHOWN);
        if confirmed {
            self.chat_actions.asked = None;
            return true;
        }
        self.say(format!("{} {} {then}", asked.title, asked.body));
        self.chat_actions.asked = Some((id, command, Instant::now()));
        false
    }

    /// The open chat, or says there's none.
    fn chat_for_action(&mut self) -> Option<signal_store::Conversation> {
        let chat = self.open_conversation().cloned();
        if chat.is_none() {
            self.say("Open a chat first");
        }
        chat
    }

    /// `/new <number or username>`: looks them up as the GUI's "Find … on
    /// Signal" does, opening the chat once found.
    fn find_recipient(&mut self, query: &str) -> bool {
        if query.is_empty() {
            self.say("/new <phone number or username>");
            return false;
        }
        let home = self.our_phone.as_deref();
        let Some(lookup) = signal_backend::recipients::username_in(query).or_else(|| signal_backend::recipients::phone_in(query, home)) else {
            // The backend's own answer to anything else.
            self.say("Enter a phone number or a username like name.12");
            return false;
        };
        self.say(format!("Looking up {lookup}…"));
        self.chat_actions.finding = Some(lookup.clone());
        self.send(Command::FindRecipient { query: lookup });
        true
    }

    /// The chat menu's "Mute notifications", for one of its times.
    fn mute(&mut self, choice: &str) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        // The menu offers only Unmute then.
        if chat.muted {
            self.say("This chat is muted: /unmute unmutes it");
            return true;
        }
        let Some(until) = mute_until(choice, chrono::Utc::now().timestamp_millis()) else {
            self.say(MUTE_HINT);
            return false;
        };
        self.send(Command::SetChat { conversation: chat.id, change: ChatChange::MutedUntil(until) });
        true
    }

    fn unmute(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if chat.muted {
            self.send(Command::SetChat { conversation: chat.id, change: ChatChange::MutedUntil(0) });
        } else {
            self.say("This chat isn't muted");
        }
        true
    }

    /// "Pin chat" and "Unpin chat": not an archived chat, which pinning
    /// would hide, and not past the pinned chats' limit.
    fn pin_chat(&mut self, pin: bool) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if chat.pinned == pin {
            self.say(if pin { "This chat is pinned already" } else { "This chat isn't pinned" });
            return true;
        }
        if pin {
            if chat.archived {
                self.say("Unarchive the chat to pin it (/unarchive)");
                return true;
            }
            let pinned = self.conversations.iter().chain(&self.archived).filter(|c| c.pinned).count();
            let limit = self.backend.remote_config().pinned_chat_limit();
            if pinned >= limit {
                self.say(actions::pinned_full(limit));
                return true;
            }
        }
        self.send(Command::SetPinned { conversation: chat.id, pinned: pin });
        true
    }

    /// "Mark as unread", offered while nothing is unread. It stays marked
    /// while the chat shows, as in the GUI, until something new comes; the
    /// next opening reads it.
    fn mark_unread(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if actions::is_unread(&chat) {
            self.say("This chat is unread already");
            return true;
        }
        // Taken as read already, and shown marked till the list is read
        // again: else the next tick, seeing it unread on screen, reads it.
        if let Some(open) = self.chat.as_mut() {
            let state = (chat.unread_count, true, chat.unread_poll_votes, chat.unread_reactions);
            open.mark_read_sent = Some((state, open.messages.last().map(|m| m.id)));
        }
        if let Some(listed) = self.conversations.iter_mut().chain(&mut self.archived).find(|c| c.id == chat.id) {
            listed.marked_unread = true;
        }
        self.send(Command::SetChat { conversation: chat.id, change: ChatChange::MarkedUnread(true) });
        true
    }

    /// "Mark as read", offered while it's unread.
    fn mark_read(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if actions::is_unread(&chat) {
            self.send(Command::MarkRead { conversation: chat.id });
        } else {
            self.say("Nothing is unread here");
        }
        true
    }

    /// Block: the message request bar's when it shows one (a group request
    /// leaves the group too), else the chat menu's.
    fn block(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if chat.kind == ConversationKind::NoteToSelf {
            self.say("Note to Self can't be blocked");
            return true;
        }
        if chat.blocked {
            self.say("This chat is blocked already");
            return true;
        }
        let request = actions::request_actions(&chat).block;
        let group = chat.kind == ConversationKind::Group;
        let asked = if request { actions::request_block(&chat) } else { actions::block_chat(&chat.title, group, true) };
        if !self.confirmed("block", &asked, "Enter again to block") {
            return false;
        }
        if request {
            self.send(Command::AnswerMessageRequest { conversation: chat.id, answer: Answer::Block });
        } else {
            self.send(Command::SetChat { conversation: chat.id, change: ChatChange::Blocked(true) });
        }
        true
    }

    /// Unblock: the bar's, which accepts the request, when it shows; else
    /// the chat menu's.
    fn unblock(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if !chat.blocked {
            self.say("This chat isn't blocked");
            return true;
        }
        let request = actions::request_actions(&chat).unblock;
        let group = chat.kind == ConversationKind::Group;
        let asked = if request { actions::request_unblock(&chat) } else { actions::block_chat(&chat.title, group, false) };
        if !self.confirmed("unblock", &asked, "Enter again to unblock") {
            return false;
        }
        if request {
            self.send(Command::AnswerMessageRequest { conversation: chat.id, answer: Answer::Accept });
        } else {
            self.send(Command::SetChat { conversation: chat.id, change: ChatChange::Blocked(false) });
        }
        true
    }

    /// Delete: the bar's when it offers one (a reported or blocked
    /// request; a group's leaves it), else the chat menu's.
    fn delete_chat(&mut self) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        let request = actions::request_actions(&chat).delete;
        let asked = if request { actions::request_delete(&chat) } else { actions::delete_chat(chat.kind == ConversationKind::Group) };
        let then = format!("Enter again to {}", asked.ok.to_lowercase());
        if !self.confirmed("deletechat", &asked, &then) {
            return false;
        }
        if request {
            self.send(Command::AnswerMessageRequest { conversation: chat.id, answer: Answer::Delete });
        } else {
            self.send(Command::DeleteConversation { conversation: chat.id });
        }
        true
    }

    /// The bar's "Report...": Report Spam, or `/report block`, Report and
    /// Block (not offered when it's blocked already).
    fn report(&mut self, choice: &str) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        if !actions::request_actions(&chat).report {
            self.say("No message request to report here");
            return true;
        }
        let block = match choice {
            "" => false,
            "block" if !chat.blocked => true,
            "block" => {
                self.say("This chat is blocked already: /report reports it as spam");
                return false;
            }
            _ => {
                self.say("/report, or /report block to report and block");
                return false;
            }
        };
        let group = chat.kind == ConversationKind::Group;
        let added_by = chat.inviter().and_then(|aci| self.titles.get(aci).or_else(|| self.chat.as_ref()?.names.get(aci))).cloned();
        let asked = Confirmation { title: actions::REPORT_TITLE.into(), body: actions::report_body(group, added_by.as_deref()), ok: actions::REPORT_SPAM };
        let then = if chat.blocked { "Enter again to report spam" } else { "Enter again to report spam, or /report block to report and block" };
        if !self.confirmed("report", &asked, then) {
            return false;
        }
        let answer = if block { Answer::BlockAndSpam } else { Answer::Spam };
        self.send(Command::AnswerMessageRequest { conversation: chat.id, answer });
        true
    }

    /// The chat menu's "Disappearing messages": with nothing after it, the
    /// timer now; else one of the menu's times, or a custom time in the
    /// GUI's "Custom Time" dialog's range.
    fn timer(&mut self, choice: &str) -> bool {
        let Some(chat) = self.chat_for_action() else { return true };
        let locked = actions::timer_locked(&chat);
        if choice.is_empty() {
            let current = format_timer_long(chat.expire_timer);
            let then = if locked { timer_lock_reason(&chat) } else { TIMER_HINT };
            self.say(format!("Disappearing messages: {current}. {then}"));
            return false;
        }
        if locked {
            self.say(timer_lock_reason(&chat));
            return true;
        }
        let Some(seconds) = timer_seconds(choice) else {
            self.say(TIMER_HINT);
            return false;
        };
        if seconds == chat.expire_timer {
            self.say(format!("Disappearing messages are {} already", format_timer_long(seconds)));
            return true;
        }
        self.send(Command::SetExpireTimer { conversation: chat.id, seconds });
        true
    }
}

/// Why the timer can't change, as `actions::timer_locked` decides.
fn timer_lock_reason(chat: &signal_store::Conversation) -> &'static str {
    if chat.id.is_signal() {
        "Signal's own chat has no timer"
    } else if chat.blocked {
        "Unblock the chat to change its timer"
    } else if chat.left || chat.ended {
        "You're no longer in this group"
    } else {
        "Only admins can change this group's timer"
    }
}

/// When a mute picked as typed ends (unix millis): `1h` or `1 hour`, and
/// so on, or `always`.
fn mute_until(choice: &str, now: i64) -> Option<i64> {
    let choice = choice.to_lowercase();
    if choice == "always" {
        return Some(MUTED_ALWAYS);
    }
    let typed: String = choice.split_whitespace().collect();
    actions::MUTE_FOR.iter().find(|(label, _)| typed == label.replace(' ', "") || typed == short(label)).map(|(_, ms)| now + ms)
}

/// "8 hours" as `8h`.
fn short(label: &str) -> String {
    let mut words = label.split_whitespace();
    let (count, unit) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    format!("{count}{}", unit.chars().next().unwrap_or_default())
}

/// A timer as typed: `off`, or a count and a unit (`3d`, `3 days`,
/// `30 seconds`). One of the menu's times, or a count in the range the
/// GUI's custom time picker allows for its unit.
fn timer_seconds(choice: &str) -> Option<u32> {
    let choice = choice.to_lowercase();
    if choice == "off" {
        return Some(0);
    }
    let typed: String = choice.split_whitespace().collect();
    let digits = typed.find(|c: char| !c.is_ascii_digit())?;
    let (count, unit) = typed.split_at(digits);
    let count: u32 = count.parse().ok().filter(|&n| n > 0)?;
    let unit = TIMER_UNITS.iter().position(|(_, name)| {
        let first = &name[..1];
        unit == first || unit == *name || unit.strip_suffix('s') == Some(name) || (*name == "minute" && unit == "min") || (*name == "second" && unit == "sec")
    })?;
    let seconds = count.checked_mul(TIMER_UNITS[unit].0)?;
    let (min, max) = actions::CUSTOM_TIME_RANGES[unit];
    (actions::TIMER_CHOICES.contains(&seconds) || (min..max).contains(&count)).then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutes_are_the_menus_times() {
        assert_eq!(mute_until("1h", 0), Some(60 * 60 * 1000));
        assert_eq!(mute_until("8 hours", 0), Some(8 * 60 * 60 * 1000));
        assert_eq!(mute_until("1W", 0), Some(7 * 24 * 60 * 60 * 1000));
        assert_eq!(mute_until("always", 0), Some(MUTED_ALWAYS));
        assert_eq!(mute_until("2h", 0), None);
        assert_eq!(mute_until("", 0), None);
    }

    #[test]
    fn timers_are_the_menus_times_or_a_custom_one() {
        assert_eq!(timer_seconds("off"), Some(0));
        assert_eq!(timer_seconds("4w"), Some(4 * 7 * 24 * 3600));
        assert_eq!(timer_seconds("30 seconds"), Some(30));
        assert_eq!(timer_seconds("5min"), Some(300));
        assert_eq!(timer_seconds("3d"), Some(3 * 24 * 3600));
        assert_eq!(timer_seconds("1 day"), Some(24 * 3600));
        // Past the custom picker's range, unless it's one of the menu's.
        assert_eq!(timer_seconds("8d"), None);
        assert_eq!(timer_seconds("7d"), Some(7 * 24 * 3600));
        assert_eq!(timer_seconds("60m"), Some(3600));
        assert_eq!(timer_seconds("90s"), None);
        assert_eq!(timer_seconds("5 weeks"), None);
        assert_eq!(timer_seconds("0s"), None);
        assert_eq!(timer_seconds("soon"), None);
        assert_eq!(timer_seconds("3"), None);
    }
}
