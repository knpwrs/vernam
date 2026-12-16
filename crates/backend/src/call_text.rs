//! How calls are worded and which chats can be called, as Signal Desktop
//! does: the call history's rows (`CallsList`), call links' titles and
//! confirmations (`CallLinkDetails`, `CallsTab`), and the lobby's note on
//! who's in a call or will be rung (`CallingLobby`). The app's Calls tab
//! and lobby and the terminal app's `/calls` read them from here.

use signal_store::{CallLink, CallOutcome, Conversation, ConversationKind, Notice};

pub use crate::chat_actions::Confirmation;

/// Desktop's default title for a call link without a name.
pub const DEFAULT_LINK_TITLE: &str = "Signal Call";

/// A call link's title.
pub fn link_title(link: Option<&CallLink>) -> String {
    link.map(|l| l.name.trim()).filter(|n| !n.is_empty()).unwrap_or(DEFAULT_LINK_TITLE).to_owned()
}

/// A chat's call in the history: what the row says, whether it was
/// missed, and whether it was a video call. `name` names a service id.
pub fn history_words(notice: &Notice, name: impl Fn(&str) -> String) -> Option<(String, bool, bool)> {
    match notice {
        Notice::Call { incoming, video, outcome, .. } => {
            Some((crate::notice_text::call_text(*incoming, *video, *outcome), *outcome == CallOutcome::Missed, *video))
        }
        notice @ Notice::GroupCall { .. } => Some((crate::notice_text::notice_text(notice, name), false, true)),
        _ => None,
    }
}

/// Chats a call can go to: not blocked, not left, not the Signal chat or
/// Note to Self.
pub fn callable(chat: &Conversation) -> bool {
    !chat.blocked && !chat.left && !chat.id.is_reserved() && chat.kind != ConversationKind::NoteToSelf
}

/// Desktop's "Delete call link?", or removing a link we only joined.
pub fn delete_link(admin: bool) -> Confirmation {
    if admin {
        Confirmation { title: "Delete call link?".into(), body: "This link will no longer work for anyone who has it.".into(), ok: "Delete" }
    } else {
        Confirmation {
            title: "Remove call link?".into(),
            body: "This call link and its calls will be removed from your call history.".into(),
            ok: "Remove",
        }
    }
}

/// Desktop's "Clear call history?", which also deletes our call links
/// for everyone (`links`: we made some).
pub fn clear_history(links: bool) -> Confirmation {
    let body = if links {
        "This will permanently delete all call history. Call links you’ve created will no longer work for people who have them."
    } else {
        "This will permanently delete all call history."
    };
    Confirmation { title: "Clear call history?".into(), body: body.into(), ok: "Clear" }
}

/// "1 call through this link", "3 calls through this link".
pub fn calls_through_link(count: usize) -> String {
    match count {
        1 => "1 call through this link".to_owned(),
        n => format!("{n} calls through this link"),
    }
}

/// Desktop's "Call link copied." toast.
pub const LINK_COPIED: &str = "Call link copied.";

/// The most people a group call rings (Desktop's `MAX_RING_SIZE`); a
/// bigger group is only notified.
pub const MAX_RING_SIZE: usize = 16;

/// "Ana", "Ana and Leo", "Ana, Leo and 2 others" (Desktop's lobby).
pub fn name_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

/// "Ana is in this call", "Ana and Leo are in this call".
pub fn in_this_call(names: &[String]) -> String {
    let verb = if names.len() == 1 { "is" } else { "are" };
    format!("{} {verb} in this call", name_list(names))
}

/// A group's lobby: its note and button. `here`: who's in its call now,
/// by name, without us; `peeked`: whether that's known yet; `others`:
/// the other members, by name.
pub fn group_lobby(here: &[String], peeked: bool, others: &[String]) -> (String, &'static str) {
    if !here.is_empty() {
        (in_this_call(here), "Join")
    } else if !peeked {
        (String::new(), "Start")
    } else if others.len() < MAX_RING_SIZE {
        (format!("Signal will ring {}", name_list(others)), "Start")
    } else {
        ("Members of this group will be notified".to_owned(), "Start")
    }
}

/// Who's in a call, once each (a peek lists every device), without us.
pub fn others_in_call(peek: &[String], me: &str) -> Vec<String> {
    let mut here: Vec<String> = Vec::new();
    for aci in peek.iter().filter(|a| *a != me) {
        if !here.contains(aci) {
            here.push(aci.clone());
        }
    }
    here
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_lobby_says_who_is_here_or_will_be_rung() {
        assert_eq!(group_lobby(&names(&["Ana"]), true, &names(&["Ana", "Leo"])), ("Ana is in this call".into(), "Join"));
        assert_eq!(group_lobby(&[], false, &names(&["Ana"])), (String::new(), "Start"));
        assert_eq!(group_lobby(&[], true, &names(&["Ana", "Leo", "Sam", "Kim"])).0, "Signal will ring Ana, Leo and 2 others");
        let crowd: Vec<String> = (0..MAX_RING_SIZE).map(|n| n.to_string()).collect();
        assert_eq!(group_lobby(&[], true, &crowd).0, "Members of this group will be notified");
        assert_eq!(in_this_call(&names(&["Ana"])), "Ana is in this call");
        assert_eq!(in_this_call(&names(&["Ana", "Leo"])), "Ana and Leo are in this call");
        assert_eq!(name_list(&names(&["Ana", "Leo", "Maya"])), "Ana, Leo and Maya");
    }

    #[test]
    fn a_peek_counts_each_person_once_and_not_us() {
        assert_eq!(others_in_call(&names(&["a", "me", "a", "b"]), "me"), names(&["a", "b"]));
    }
}
