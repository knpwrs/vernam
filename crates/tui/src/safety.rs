//! A contact's safety number, as the GUI's safety number dialog
//! (`views::safety_number`, after Desktop's `SafetyNumberViewer`) shows
//! it: the 60 digits in twelve blocks, what comparing them means, the QR
//! code where there's room, and marking them verified or clearing it.
//! `/safety` in a 1:1 chat, or `s` on a member in `/group`.
//!
//! Not here yet: the GUI's automatic key verification (key transparency).

use ratatui::style::{Modifier, Style};
use signal_backend::{Command, Event, SafetyNumber};
use signal_store::{ConversationId, ConversationKind};

use super::App;
use crate::panel::{self, Kind, Row, View};

impl App {
    pub(super) fn safety_command(&mut self, name: &str, _rest: &str) -> Option<bool> {
        if name != "safety" {
            return None;
        }
        match self.open_conversation().cloned() {
            Some(chat) if chat.kind == ConversationKind::Direct && !chat.id.is_reserved() => self.open_safety(chat.id, chat.title),
            Some(chat) if chat.kind == ConversationKind::Group => self.say("In a group, /group then s on a member shows theirs"),
            Some(_) => self.say("This chat has no safety number"),
            None => self.say("Open a chat first"),
        }
        Some(true)
    }

    /// Their safety number in a box, once it's computed.
    pub(super) fn open_safety(&mut self, conversation: ConversationId, name: String) {
        self.open_panel(Kind::Safety { conversation: conversation.clone(), name, number: None });
        self.send(Command::LoadSafetyNumber { conversation });
    }

    pub(super) fn safety_view(&self, name: &str, number: Option<&Result<SafetyNumber, String>>, width: usize) -> View {
        use signal_backend::safety_number as text;
        let title = "Safety number".to_owned();
        let close = "Esc close".to_owned();
        let number = match number {
            None => return View { title, rows: vec![Row::text("Loading…", panel::muted())], hint: close, footer: Vec::new(), qr: None },
            Some(Err(error)) => return View { title, rows: vec![Row::text(error.clone(), panel::muted())], hint: close, footer: Vec::new(), qr: None },
            Some(Ok(number)) => number,
        };
        let mut rows: Vec<Row> = text::blocks(&number.digits)
            .chunks(text::BLOCKS_PER_ROW)
            .map(|row| Row::text(row.join("  "), Style::default().add_modifier(Modifier::BOLD)))
            .collect();
        rows.push(Row::blank());
        rows.extend(panel::paragraph(&text::explanation(name), width, panel::muted()));
        if number.verified {
            rows.push(Row::blank());
            rows.push(Row::text(text::verified(name), Style::default().add_modifier(Modifier::BOLD)));
        }
        let hint = format!("v {} · {close}", text::toggle_label(number.verified).to_lowercase());
        View { title, rows, hint, footer: Vec::new(), qr: crate::link::qr_bytes(&number.qr) }
    }

    pub(super) fn on_safety_key(&mut self, conversation: ConversationId, key: char) {
        let verified = match self.panel.as_ref().map(|p| &p.kind) {
            Some(Kind::Safety { number: Some(Ok(number)), .. }) => number.verified,
            _ => return,
        };
        // The GUI's button, which doesn't ask first.
        if key == 'v' {
            self.send(Command::SetVerified { conversation, verified: !verified });
        }
    }

    pub(super) fn on_safety_event(&mut self, event: Event) {
        let Event::SafetyNumber { conversation, result } = event else { return };
        if let Some(panel) = self.panel.as_mut()
            && let Kind::Safety { conversation: shown, number, .. } = &mut panel.kind
            && *shown == conversation
        {
            *number = Some(result);
        }
        // Whose safety numbers stop a send is read with the chats.
        self.conversations_dirty = true;
    }
}
