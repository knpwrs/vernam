//! The composer's type-ahead: `/commands`, and as the GUI's composer
//! offers, `:shortcode` emoji and @mentions of a group's members.

use std::ops::Range;

use signal_emoji::{Emoji, SearchOptions};

/// The most suggestions shown (the GUI's `TYPEAHEAD_LIMIT` and `MENTION_LIMIT`).
pub const LIMIT: usize = 8;

/// The composer's commands, with what they take and do.
pub const COMMANDS: &[(&str, &str)] = &[
    ("attach", "<file>  Send a file"),
    ("record", "Record a voice message"),
    ("sticker", "Send a sticker"),
    ("stories", "View, reply to and post stories"),
    ("later", "Messages saved for later"),
    ("call", "Voice call"),
    ("video", "Video call"),
    ("hangup", "End the call"),
    ("history", "Call history"),
    ("createlink", "Make a call link"),
    ("join", "<link>  Join a call link or a group link"),
    ("devices", "Camera, microphone and speakers"),
    ("group", "Group settings and members"),
    ("rename", "<name>  Rename the group"),
    ("description", "[text|-]  The group's description"),
    ("add", "<names>  Add people to the group"),
    ("leave", "Leave the group"),
    ("endgroup", "End the group for everyone"),
    ("link", "[on|off|reset|approval on|off]  The group link"),
    ("permissions", "[add|edit|send] [all|admins]  Who may do what"),
    ("safety", "The safety number"),
    ("poll", "Send a poll"),
    ("vote", "<numbers>  Vote in the newest poll"),
    ("endpoll", "End your newest poll"),
    ("accept", "Accept the message request"),
    ("download", "Download the pictures on screen"),
    ("save", "[path]  Save the file on screen, to Downloads or path"),
    ("archive", "Archive the chat"),
    ("unarchive", "Bring the chat back from the archive"),
    ("new", "<number or username>  Start a chat"),
    ("mute", "<1h|8h|1d|1w|always>  Mute the chat"),
    ("unmute", "Unmute the chat"),
    ("pinchat", "Pin the chat"),
    ("unpinchat", "Unpin the chat"),
    ("unread", "Mark the chat as unread"),
    ("read", "Mark the chat as read"),
    ("timer", "[time]  Disappearing messages"),
    ("block", "Block the chat"),
    ("unblock", "Unblock the chat"),
    ("report", "[block]  Report a message request as spam"),
    ("deletechat", "Delete the chat"),
    ("settings", "Notifications, privacy and more"),
    ("profile", "Your name, about and username"),
    ("help", "The keys"),
    ("quit", "Quit"),
];

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Command { name: &'static str, hint: &'static str },
    Emoji(&'static Emoji),
    /// A group member: service id and name.
    Person { aci: String, name: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Typeahead {
    /// What a pick replaces: from the `/`, `:` or `@` to the cursor.
    pub range: Range<usize>,
    pub query: String,
    pub items: Vec<Item>,
    pub selected: usize,
}

impl Typeahead {
    pub fn up(&mut self) {
        self.selected = self.selected.checked_sub(1).unwrap_or(self.items.len() - 1);
    }

    pub fn down(&mut self) {
        self.selected = (self.selected + 1) % self.items.len();
    }

    /// The text a pick puts in place of `range`.
    pub fn replacement(&self) -> Option<String> {
        Some(match self.items.get(self.selected)? {
            Item::Command { name, .. } => format!("/{name} "),
            Item::Emoji(emoji) => emoji.glyph.to_owned(),
            Item::Person { name, .. } => format!("@{name} "),
        })
    }
}

/// What to suggest for `text` with the cursor at byte `cursor`. `members`:
/// a group's other members, `(service id, name)`, sorted by name.
/// `previous` keeps the highlighted row while the same query is refined.
pub fn find(text: &str, cursor: usize, members: &[(String, String)], previous: Option<&Typeahead>) -> Option<Typeahead> {
    if let Some(found) = command(text, cursor) {
        return Some(found);
    }
    if !members.is_empty()
        && let Some((range, query)) = signal_backend::mentions::mention_query(text, cursor)
    {
        // As the GUI's `update_typeahead`: a name, or a word in it, starts so.
        let needle = query.to_lowercase();
        let items: Vec<Item> = members
            .iter()
            .filter(|(_, name)| {
                let name = name.to_lowercase();
                needle.is_empty() || name.starts_with(&needle) || name.split_whitespace().any(|w| w.starts_with(&needle))
            })
            .take(LIMIT)
            .map(|(aci, name)| Item::Person { aci: aci.clone(), name: name.clone() })
            .collect();
        if !items.is_empty() {
            let selected = previous.map_or(0, |p| p.selected.min(items.len() - 1));
            return Some(Typeahead { range, query, items, selected });
        }
    }
    let completion = signal_emoji::completion_at(text, cursor)?;
    let options = SearchOptions { limit: LIMIT, ..SearchOptions::default() };
    let items: Vec<Item> = signal_emoji::search(&completion.query, &options).into_iter().map(|m| Item::Emoji(m.emoji)).collect();
    if items.is_empty() {
        return None;
    }
    // Keep the highlighted emoji when refining the same query.
    let selected = match previous {
        Some(previous) if completion.query.starts_with(previous.query.as_str()) => {
            previous.items.get(previous.selected).and_then(|e| items.iter().position(|i| i == e)).unwrap_or(0)
        }
        _ => 0,
    };
    Some(Typeahead { range: completion.range, query: completion.query, items, selected })
}

/// A `/command` being typed: the text starts with `/` (not `//`, which
/// sends a `/`), and the cursor is in its first word. A name typed out in
/// full isn't suggested, so Enter runs it.
fn command(text: &str, cursor: usize) -> Option<Typeahead> {
    let typed = text.get(1..cursor).filter(|_| text.starts_with('/'))?;
    if typed.starts_with('/') || typed.contains(char::is_whitespace) || text[cursor..].starts_with(|c: char| !c.is_whitespace()) {
        return None;
    }
    let items: Vec<Item> = COMMANDS
        .iter()
        .filter(|(name, _)| name.starts_with(typed) && *name != typed)
        .map(|&(name, hint)| Item::Command { name, hint })
        .collect();
    (!items.is_empty()).then(|| Typeahead { range: 0..cursor, query: typed.to_owned(), items, selected: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(found: &Option<Typeahead>) -> Vec<String> {
        found
            .iter()
            .flat_map(|t| &t.items)
            .map(|item| match item {
                Item::Command { name, .. } => (*name).to_owned(),
                Item::Emoji(emoji) => emoji.glyph.to_owned(),
                Item::Person { name, .. } => name.clone(),
            })
            .collect()
    }

    #[test]
    fn a_slash_offers_the_commands_that_start_so() {
        assert_eq!(names(&find("/a", 2, &[], None)), ["attach", "add", "accept", "archive"]);
        assert_eq!(names(&find("/ca", 3, &[], None)), ["call"]);
        // Typed in full, so Enter runs it.
        assert!(find("/call", 5, &[], None).is_none());
        // Past the name, a `//` message and the middle of a message aren't commands.
        assert!(find("/attach x", 9, &[], None).is_none());
        assert!(find("//a", 3, &[], None).is_none());
        assert!(find("hi /a", 5, &[], None).is_none());
        assert_eq!(find("/ca", 3, &[], None).unwrap().replacement().as_deref(), Some("/call "));
    }

    #[test]
    fn an_at_offers_the_group_members() {
        let members = [("a".to_owned(), "Alice Liddell".to_owned()), ("b".to_owned(), "Bob".to_owned())];
        assert_eq!(names(&find("hi @", 4, &members, None)), ["Alice Liddell", "Bob"]);
        assert_eq!(names(&find("hi @lid", 7, &members, None)), ["Alice Liddell"]);
        let found = find("@b", 2, &members, None).unwrap();
        assert_eq!((found.range.clone(), found.replacement().as_deref()), (0..2, Some("@Bob ")));
        // Not in a 1:1 chat, and not in an email address.
        assert!(find("hi @", 4, &[], None).is_none());
        assert!(find("me@b", 4, &members, None).is_none());
    }

    #[test]
    fn a_colon_offers_emoji() {
        let found = find("so :thumbsu", 11, &[], None).unwrap();
        assert_eq!(found.range, 3..11);
        assert!(names(&Some(found.clone()))[0].starts_with("👍"));
        let mut moved = found.clone();
        moved.down();
        // Refining keeps the row picked, if it's still offered.
        let refined = find("so :thumbsup", 12, &[], Some(&moved));
        let kept = &moved.items[moved.selected];
        assert_eq!(refined.as_ref().map(|r| &r.items[r.selected] == kept), Some(refined.as_ref().unwrap().items.contains(kept)));
    }
}
