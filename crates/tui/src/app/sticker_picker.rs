//! `/sticker`: the GUI's sticker picker (Desktop's `FunPanelStickers`) as a
//! box over the chat. Its sections are the backend's
//! (`signal_backend::stickers::picker_sections`): favorites, recently
//! used, then each installed pack. A sticker shows as its emoji, which
//! the terminal can draw in a grid; the GUI's search, and its "+" to the
//! sticker manager, aren't here.

use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use signal_backend::stickers::{self, PickerSection};
use signal_backend::{Command, FavoriteStickerView, StickerPackView};
use signal_store::ConversationId;

use super::{App, Msg};

/// Stickers a row in the grid.
pub const COLUMNS: usize = 8;

pub struct StickerPicker {
    /// The chat it was opened in, which the sticker goes to.
    pub conversation: ConversationId,
    /// Installed packs, once the backend has said (`Event::Stickers`).
    pub packs: Option<Vec<Arc<StickerPackView>>>,
    pub favorites: Vec<FavoriteStickerView>,
    /// Recently sent, newest first, once read.
    pub recents: Vec<(Vec<u8>, u32)>,
    /// With the `stickerFavorites` flag on, favorites show.
    favorites_on: bool,
    /// The section shown, and the sticker picked in it.
    pub section: usize,
    pub cursor: usize,
}

impl StickerPicker {
    /// What it shows, as the GUI's picker lists it with no search.
    pub fn sections(&self) -> Vec<PickerSection> {
        let Some(packs) = &self.packs else { return Vec::new() };
        let favorites = self.favorites_on.then_some(self.favorites.as_slice());
        stickers::picker_sections(packs, favorites, &self.recents)
    }

    /// Moves within the grid by `by`, staying in the section.
    fn step(&mut self, by: isize) {
        let len = self.sections().get(self.section).map_or(0, |(_, s)| s.len());
        if len == 0 {
            return;
        }
        let at = self.cursor as isize + by;
        if (0..len as isize).contains(&at) {
            self.cursor = at as usize;
        }
    }

    /// The next or previous section, wrapping.
    fn turn(&mut self, by: isize) {
        let count = self.sections().len();
        if count == 0 {
            return;
        }
        self.section = (self.section as isize + by).rem_euclid(count as isize) as usize;
        self.cursor = 0;
    }
}

impl App {
    /// `/sticker`: opens the picker over the open chat, asking for the
    /// installed packs and the recents.
    pub(super) fn open_sticker_picker(&mut self) {
        let Some(conversation) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return self.say("Open a chat first") };
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        let favorites_on = self.backend.remote_config().sticker_favorites();
        self.sticker_picker =
            Some(StickerPicker { conversation, packs: None, favorites: Vec::new(), recents: Vec::new(), favorites_on, section: 0, cursor: 0 });
        self.send(Command::LoadStickers);
        let db = self.backend.db().clone();
        self.query(
            async move {
                let value = db.setting(stickers::RECENT_STICKERS_SETTING).await.ok().flatten();
                value.as_deref().map(stickers::parse_recent_stickers).unwrap_or_default()
            },
            Msg::RecentStickers,
        );
    }

    /// The backend's installed packs, or favorites, for an open picker.
    pub(super) fn on_sticker_packs(&mut self, packs: Option<Vec<StickerPackView>>, favorites: Option<Vec<FavoriteStickerView>>) {
        let Some(picker) = self.sticker_picker.as_mut() else { return };
        if let Some(packs) = packs {
            picker.packs = Some(packs.into_iter().map(Arc::new).collect());
        }
        if let Some(favorites) = favorites {
            picker.favorites = favorites;
        }
        let sections = picker.sections();
        picker.section = picker.section.min(sections.len().saturating_sub(1));
        let len = sections.get(picker.section).map_or(0, |(_, s)| s.len());
        picker.cursor = picker.cursor.min(len.saturating_sub(1));
    }

    pub(super) fn on_recent_stickers(&mut self, recents: Vec<(Vec<u8>, u32)>) {
        if let Some(picker) = self.sticker_picker.as_mut() {
            // Before the packs come the first section is the first either way.
            picker.recents = recents;
            picker.section = 0;
            picker.cursor = 0;
        }
    }

    pub(super) fn on_sticker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.sticker_picker.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.sticker_picker = None,
            KeyCode::Left | KeyCode::Char('h') => picker.step(-1),
            KeyCode::Right | KeyCode::Char('l') => picker.step(1),
            KeyCode::Up | KeyCode::Char('k') => picker.step(-(COLUMNS as isize)),
            KeyCode::Down | KeyCode::Char('j') => picker.step(COLUMNS as isize),
            KeyCode::Tab | KeyCode::PageDown | KeyCode::Char(']') => picker.turn(1),
            KeyCode::BackTab | KeyCode::PageUp | KeyCode::Char('[') => picker.turn(-1),
            KeyCode::Enter | KeyCode::Char(' ') => self.send_picked_sticker(),
            _ => {}
        }
    }

    /// Sends the sticker picked, replying as the GUI's does: with the
    /// `stickerReply.send` flag the reply goes with it, and stays for a
    /// draft still to send (Desktop's `sendStickerMessage`).
    fn send_picked_sticker(&mut self) {
        let Some(picker) = self.sticker_picker.as_ref() else { return };
        let Some((pack, sticker)) = picker.sections().get(picker.section).and_then(|(_, s)| s.get(picker.cursor)).cloned() else { return };
        let conversation = picker.conversation.clone();
        if self.chat.as_ref().is_none_or(|chat| chat.id != conversation) {
            self.sticker_picker = None;
            return;
        }
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        if !self.safety_numbers_confirmed("/sticker") {
            return;
        }
        self.sticker_picker = None;
        let replies = self.backend.remote_config().sticker_reply_send();
        let quote = if replies { self.replying_to() } else { None };
        if quote.is_some() && self.input.is_empty() {
            self.composing = None;
        }
        // The recents as the GUI keeps them, read again in case another
        // sticker went meanwhile.
        let db = self.backend.db().clone();
        let (pack_id, sticker_id) = (pack.id.clone(), sticker.id);
        drop(self.backend.spawn(async move {
            let stored = db.setting(stickers::RECENT_STICKERS_SETTING).await.ok().flatten();
            let mut recents = stored.as_deref().map(stickers::parse_recent_stickers).unwrap_or_default();
            stickers::note_recent_sticker(&mut recents, &pack_id, sticker_id);
            if let Err(error) = db.set_setting(stickers::RECENT_STICKERS_SETTING, &stickers::format_recent_stickers(&recents)).await {
                tracing::warn!(%error, "couldn't save the recent stickers");
            }
        }));
        self.send(Command::SendSticker { conversation, pack, sticker, quote });
        self.to_latest();
    }
}
