//! The Later tab: messages saved for later, as the GUI's (`views::later`)
//! keeps them (Desktop has nothing like it). A message is saved from its
//! menu (b); the list, in the chat list's place, shows those in progress or
//! those done, and Enter opens one in its chat beside the list. The list is
//! this account's database's (`signal_store::saved`), so with `--shared`
//! it's the GUI's.

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use signal_store::{ConversationId, Direction, SavedMessage};

use super::{App, Focus};

/// The tab open: which list, and the row chosen.
#[derive(Debug, Default)]
pub struct Later {
    /// The GUI's "Completed" filter, else "In progress".
    pub completed: bool,
    pub cursor: usize,
}

/// The saved messages and their reads.
#[derive(Default)]
pub struct Saved {
    /// Most recently saved first.
    pub list: Vec<SavedMessage>,
    /// The newest read; an older one finishing late is dropped.
    read: u64,
    /// A read hasn't come back: it may predate a change `list` can't tell
    /// concerns it yet.
    loading: bool,
    /// A change came while a read was under way: read again after it.
    stale: bool,
}

impl Saved {
    /// The account's gone: its list goes, and a read under way is dropped.
    pub(super) fn forget(&mut self) {
        self.list.clear();
        self.read += 1;
        self.loading = false;
        self.stale = false;
    }
}

impl App {
    /// The Later tab: the list, read again.
    pub(super) fn open_later(&mut self) {
        self.later = Some(Later::default());
        self.reload_saved();
    }

    /// The rows the filter shows, as the GUI's: most recently saved first,
    /// done ones most recently done first.
    pub fn later_rows(&self) -> Vec<&SavedMessage> {
        let completed = self.later.as_ref().is_some_and(|l| l.completed);
        let mut rows: Vec<&SavedMessage> = self.saved.list.iter().filter(|s| s.done() == completed).collect();
        if completed {
            rows.sort_by_key(|s| std::cmp::Reverse(s.completed_at));
        }
        rows
    }

    /// The tab's badge: those still to do.
    pub fn later_in_progress(&self) -> usize {
        self.saved.list.iter().filter(|s| !s.done()).count()
    }

    pub fn is_saved(&self, id: i64) -> bool {
        self.saved.list.iter().any(|s| s.message.id == id)
    }

    /// After a change to message `id` (or, `None`, to some of `chat`'s),
    /// reads the list again if it's listed (the GUI's `saved_changed`).
    pub(super) fn saved_changed(&mut self, id: Option<i64>, chat: &ConversationId) {
        if self.saved.loading {
            self.saved.stale = true;
            return;
        }
        let listed = match id {
            Some(id) => self.is_saved(id),
            None => self.saved.list.iter().any(|s| s.message.conversation_id == *chat),
        };
        if listed {
            self.reload_saved();
        }
    }

    pub(super) fn reload_saved(&mut self) {
        self.saved.read += 1;
        self.saved.loading = true;
        self.saved.stale = false;
        let read = self.saved.read;
        let db = self.backend.db().clone();
        self.query_then(
            async move { db.saved_messages().await.map_err(|error| format!("{error:#}")) },
            move |app, saved| {
                if read != app.saved.read {
                    return;
                }
                app.saved.loading = false;
                if std::mem::take(&mut app.saved.stale) {
                    app.reload_saved();
                }
                match saved {
                    Ok(saved) => app.saved.list = saved,
                    Err(error) => tracing::warn!(%error, "couldn't read the messages saved for later"),
                }
            },
        );
    }

    /// The GUI's "Save for Later".
    pub(super) fn save_for_later(&mut self, message_id: i64) {
        let db = self.backend.db().clone();
        let now = chrono::Utc::now().timestamp_millis();
        self.change_saved(async move { db.save_for_later(message_id, now).await }, "Saved for later", "Couldn't save the message for later");
    }

    /// The GUI's "Remove from Later".
    pub(super) fn remove_from_later(&mut self, message_id: i64) {
        let db = self.backend.db().clone();
        self.change_saved(async move { db.remove_from_later(message_id).await }, "Removed from Later", "Couldn't remove the message from Later");
    }

    /// The GUI's "Mark complete" and "Move to In progress".
    fn set_later_done(&mut self, message_id: i64, done: bool) {
        let db = self.backend.db().clone();
        let at = done.then(|| chrono::Utc::now().timestamp_millis());
        let said = if done { "Marked complete" } else { "Moved to In progress" };
        self.change_saved(async move { db.set_later_completed(message_id, at).await }, said, "Couldn't change the saved message");
    }

    /// The GUI's "Remove all completed".
    fn clear_later_done(&mut self) {
        let db = self.backend.db().clone();
        self.change_saved(async move { db.clear_completed_later().await.map(|n| n > 0) }, "Removed the completed messages", "Couldn't clear the completed messages");
    }

    fn change_saved(&mut self, change: impl Future<Output = signal_store::Result<bool>> + Send + 'static, done: &'static str, failed: &'static str) {
        self.query_then(change, move |app, result| {
            match result {
                Ok(_) => app.say(done),
                Err(error) => {
                    tracing::warn!(%error, "{failed}");
                    app.say(failed);
                }
            }
            app.reload_saved();
        });
    }

    /// A key on the list.
    pub(super) fn on_later_key(&mut self, key: KeyEvent) {
        let rows: Vec<(i64, ConversationId, bool)> =
            self.later_rows().iter().map(|s| (s.message.id, s.message.conversation_id.clone(), s.done())).collect();
        let Some(later) = self.later.as_mut() else { return };
        later.cursor = later.cursor.min(rows.len().saturating_sub(1));
        let chosen = rows.get(later.cursor).cloned();
        match key.code {
            // As Calls' and Stories' do.
            KeyCode::Esc | KeyCode::Char('q') => {
                self.later = None;
                self.set_focus(Focus::Chats);
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Left | KeyCode::Char('h') => self.focus_rail(),
            KeyCode::Up | KeyCode::Char('k') => later.cursor = later.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => later.cursor = (later.cursor + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') => later.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => later.cursor = rows.len().saturating_sub(1),
            // The GUI's filter buttons.
            KeyCode::Char('c') => {
                later.completed = !later.completed;
                later.cursor = 0;
            }
            // Opened in its chat beside the list, at the message.
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                let Some((id, chat, _)) = chosen else { return };
                if self.conversation(&chat).is_none() {
                    return self.say("That chat isn't in the list");
                }
                self.open_chat(chat, Some(id));
                self.set_focus(Focus::Composer);
            }
            KeyCode::Char('d') | KeyCode::Char(' ') => {
                if let Some((id, _, done)) = chosen {
                    self.set_later_done(id, !done);
                }
            }
            KeyCode::Char('x') => {
                if let Some((id, ..)) = chosen {
                    self.remove_from_later(id);
                }
            }
            KeyCode::Char('X') if later.completed && !rows.is_empty() => self.clear_later_done(),
            _ => {}
        }
    }
}

/// Who sent it: "You", or their name; `None` for a notice.
pub fn author(saved: &SavedMessage, app: &App) -> Option<String> {
    let message = &saved.message;
    if message.notice.is_some() {
        return None;
    }
    if message.direction == Direction::Outgoing || message.author.is_none() {
        return Some("You".into());
    }
    let sid = message.author.as_deref()?;
    Some(app.titles.get(sid).cloned().filter(|t| !t.is_empty()).or_else(|| message.author_name.clone()).unwrap_or_else(|| "Unknown".into()))
}

/// The message on one line, as the GUI's list says it (`views::later`'s
/// `preview`).
pub fn preview(saved: &SavedMessage, author: Option<&str>, chat: Option<&str>, app: &App) -> String {
    let message = &saved.message;
    let name = |sid: &str| app.titles.get(sid).cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| "Unknown".into());
    let text = match (&message.notice, &message.poll, &message.content) {
        (Some(notice), _, _) => {
            let me = app.our_aci.as_deref().unwrap_or_default();
            let admin = app.conversation(&message.conversation_id).is_some_and(|c| signal_backend::group_actions::we_are_admin(c, me));
            signal_backend::notice_text::chat_notice_text(notice, admin, name)
        }
        _ if message.deleted => "This message was deleted".into(),
        _ if message.view_once.is_some() => "View-once media".into(),
        (None, Some(poll), _) => signal_store::poll_preview(&poll.question),
        (None, None, Some(content)) => {
            let sender = (message.direction == Direction::Incoming).then_some(author.unwrap_or("Unknown contact"));
            signal_store::content_preview(content, sender, chat)
        }
        (None, None, None) if !message.body.is_empty() => signal_store::hide_spoilers(&message.body, &message.styles),
        (None, None, None) => match message.attachments.first() {
            Some(a) if a.sticker => "Sticker".into(),
            Some(a) if a.gif => "GIF".into(),
            Some(a) if a.content_type.starts_with("image/") => "Photo".into(),
            Some(a) if a.content_type.starts_with("video/") => "Video".into(),
            Some(_) => "File".into(),
            None => String::new(),
        },
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
