//! Searching from the chat list, as the GUI's sidebar search does (and
//! Desktop's left pane search): chats by name or number, then contacts
//! and groups without a chat, then messages.

use signal_store::{Conversation, DirectoryEntry, SearchHit};

use crate::input::Input;

/// Messages and contacts are searched from this many characters, as the
/// GUI's `run_search` does; chats are filtered from the first.
pub const SEARCH_FROM: usize = 2;
/// How many of each the GUI's search asks for.
pub const MESSAGE_HITS: u32 = 50;
pub const CONTACT_HITS: u32 = 20;

#[derive(Default)]
pub struct Search {
    pub input: Input,
    /// The query the results are for: answers to an older one are dropped.
    pub asked: u64,
    /// Contacts and groups that have no chat yet.
    pub contacts: Vec<DirectoryEntry>,
    pub hits: Vec<SearchHit>,
    /// The highlighted result.
    pub cursor: usize,
}

/// A result, in the list's order.
pub enum Found<'a> {
    Chat(&'a Conversation),
    Contact(&'a DirectoryEntry),
    Message(&'a SearchHit),
}

impl Search {
    pub fn query(&self) -> String {
        self.input.text().trim().to_owned()
    }

    /// The chats `chats` that match, as the GUI's `visible_conversations`
    /// matches them: by title or number, ignoring case.
    pub fn chats<'a>(&self, chats: &'a [Conversation]) -> Vec<&'a Conversation> {
        let query = self.query().to_lowercase();
        chats
            .iter()
            .filter(|c| query.is_empty() || c.title.to_lowercase().contains(&query) || c.phone.as_deref().is_some_and(|p| p.contains(&query)))
            .collect()
    }

    /// Every result: the chats from `chats`, then contacts, then messages.
    pub fn results<'a>(&'a self, chats: &'a [Conversation]) -> Vec<Found<'a>> {
        let mut found: Vec<Found> = self.chats(chats).into_iter().map(Found::Chat).collect();
        found.extend(self.contacts.iter().map(Found::Contact));
        found.extend(self.hits.iter().map(Found::Message));
        found
    }
}

/// A snippet's text, with the matched words (between `\u{2}` and `\u{3}`,
/// as the store marks them) flagged, on one line.
pub fn snippet_parts(snippet: &str) -> Vec<(String, bool)> {
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut matched = false;
    let mut text = String::new();
    for c in snippet.chars() {
        match c {
            '\u{2}' | '\u{3}' => {
                if !text.is_empty() {
                    parts.push((std::mem::take(&mut text), matched));
                }
                matched = c == '\u{2}';
            }
            '\n' | '\r' => text.push(' '),
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        parts.push((text, matched));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snippet_flags_its_matches() {
        assert_eq!(
            snippet_parts("…the \u{2}trail\u{3}head at\nsix"),
            vec![("…the ".to_owned(), false), ("trail".to_owned(), true), ("head at six".to_owned(), false)]
        );
    }
}
