//! What can be done with the message selected in the timeline: the GUI's
//! message menu (Desktop's `MessageContextMenu`), its reaction bar, and the
//! dialogs those open, as boxes over the chat.

use signal_store::ConversationId;

use crate::search::Search;

/// A message action, in the menu's order. The rules for which apply are
/// the backend's (`signal_backend::message_actions` and its neighbours),
/// as the GUI's menu asks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Reply,
    React,
    /// The GUI votes by clicking a poll's options; here the options are
    /// picked in a box.
    Vote,
    /// Plays or pauses the message's audio (the GUI's play button).
    Play,
    Pause,
    /// The audio playing: Desktop's rate button, 1×, 1.5×, 2×, 0.5×.
    Speed,
    Forward,
    Edit,
    Pin,
    Unpin,
    EndPoll,
    /// The GUI's "Save for Later" and "Remove from Later" (the Later tab's;
    /// Desktop has no such thing).
    SaveForLater,
    RemoveFromLater,
    Delete,
    RetrySend,
    RetryDelete,
}

impl Action {
    pub const ALL: [Action; 16] = [
        Action::Reply,
        Action::React,
        Action::Vote,
        Action::Play,
        Action::Pause,
        Action::Speed,
        Action::Forward,
        Action::Edit,
        Action::Pin,
        Action::Unpin,
        Action::EndPoll,
        Action::SaveForLater,
        Action::RemoveFromLater,
        Action::Delete,
        Action::RetrySend,
        Action::RetryDelete,
    ];

    /// The menu's words, the GUI's (Desktop's).
    pub fn label(self) -> &'static str {
        match self {
            Action::Reply => "Reply",
            Action::React => "React",
            Action::Vote => "Vote",
            Action::Play => "Play",
            Action::Pause => "Pause",
            Action::Speed => "Playback speed",
            Action::Forward => "Forward",
            Action::Edit => "Edit",
            Action::Pin => "Pin",
            Action::Unpin => "Unpin",
            Action::EndPoll => "End poll",
            Action::SaveForLater => "Save for Later",
            Action::RemoveFromLater => "Remove from Later",
            Action::Delete => "Delete",
            Action::RetrySend => "Retry Send",
            Action::RetryDelete => "Retry Delete for Everyone",
        }
    }

    /// The key that does it with a message selected (and in the menu).
    pub fn key(self) -> char {
        match self {
            Action::Reply => 'r',
            Action::React => 'e',
            Action::Vote => 'v',
            Action::Play | Action::Pause => 'l',
            Action::Speed => 's',
            Action::Forward => 'f',
            Action::Edit => 'c',
            Action::Pin | Action::Unpin => 'p',
            Action::EndPoll => 'x',
            Action::SaveForLater | Action::RemoveFromLater => 'b',
            Action::Delete => 'd',
            Action::RetrySend | Action::RetryDelete => 't',
        }
    }
}

/// What the composer is doing besides writing a new message: replying to
/// one, or editing one of ours (the GUI's composer's `reply_to` and
/// `editing`).
#[derive(Debug, Clone)]
pub enum Composing {
    Reply(signal_store::Message),
    Edit(signal_store::Message),
}

impl Composing {
    pub fn message(&self) -> &signal_store::Message {
        match self {
            Composing::Reply(message) | Composing::Edit(message) => message,
        }
    }
}

/// A box over the chat, for the message `message_id` of the open chat.
pub enum Overlay {
    /// The message's menu.
    Menu { message_id: i64, cursor: usize },
    /// The reaction bar's six.
    React { message_id: i64, cursor: usize },
    /// A poll's options, to vote with.
    Vote { message_id: i64, cursor: usize },
    /// Desktop's "Delete selected message?".
    Delete { message_id: i64, cursor: usize },
    /// Desktop's admin delete confirmation, until it's been confirmed once.
    AdminDelete { message_id: i64, cursor: usize },
    /// Desktop's "Pin message for...".
    Pin { message_id: i64, cursor: usize },
    /// Desktop's "Replace oldest pin?", with the pins full.
    ReplacePin { message_id: i64, duration: Option<u32>, cursor: usize },
    /// Desktop's "Forward To": chats picked, searched by name.
    Forward { message_id: i64, search: Search, picked: Vec<ConversationId> },
}

impl Overlay {
    pub fn message_id(&self) -> i64 {
        match self {
            Overlay::Menu { message_id, .. }
            | Overlay::React { message_id, .. }
            | Overlay::Vote { message_id, .. }
            | Overlay::Delete { message_id, .. }
            | Overlay::AdminDelete { message_id, .. }
            | Overlay::Pin { message_id, .. }
            | Overlay::ReplacePin { message_id, .. }
            | Overlay::Forward { message_id, .. } => *message_id,
        }
    }
}

/// A dialog's buttons, in order, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    ForMe,
    ForEveryone,
    Cancel,
}

/// The delete dialog's buttons: Desktop's, "Delete for me" ("Delete" in
/// Note to Self) and, while it's allowed, "Delete for everyone".
pub fn delete_choices(note_to_self: bool, everyone: bool) -> Vec<(Choice, &'static str)> {
    let mut choices = vec![(Choice::ForMe, if note_to_self { "Delete" } else { "Delete for me" })];
    if everyone && !note_to_self {
        choices.push((Choice::ForEveryone, "Delete for everyone"));
    }
    choices.push((Choice::Cancel, "Cancel"));
    choices
}

/// The delete dialog's question, in Desktop's words.
pub fn delete_question(note_to_self: bool) -> &'static str {
    if note_to_self { "This message will be deleted from all your devices." } else { "Who would you like to delete this message for?" }
}
