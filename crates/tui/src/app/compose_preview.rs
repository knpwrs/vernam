//! The draft's link preview, as the GUI's composer stages one
//! (`update_link_preview`, after Desktop's `ts/services/LinkPreview`): the
//! first link worth previewing (`signal_backend::link_preview`) is
//! fetched a moment after typing stops, shown over the composer, and sent
//! with the message. The backend answers nothing with the "Generate link
//! previews" setting off. Esc removes it, and it stays gone for that link
//! in the draft (Desktop's ⌘P and the card's ✕). As in the GUI, and unlike
//! Desktop, a link with tracking parameters gets none, since fetching it
//! would send them along; the GUI's offer to remove them isn't here, so
//! such a link goes without a preview. The preview's picture isn't shown
//! here, but goes with the message.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use signal_backend::{Command, LinkPreviewDraft};
use signal_store::ConversationId;

use super::App;

/// Signal Desktop waits this long after typing before fetching a preview.
pub const DEBOUNCE: Duration = Duration::from_millis(200);

pub enum PreviewState {
    Loading,
    Ready(LinkPreviewDraft),
    /// The page has no preview; nothing to show.
    Unavailable,
}

pub struct Staged {
    pub url: String,
    pub state: PreviewState,
    /// When it was staged, and whether it's been asked for.
    since: Instant,
    asked: bool,
}

#[derive(Default)]
pub struct ComposePreview {
    pub staged: Option<Staged>,
    /// Links whose preview was removed in this draft.
    dismissed: HashSet<String>,
    /// The chat and text last looked at.
    seen: Option<(ConversationId, String)>,
    /// The last link checked for tracking, and whether it had any.
    tracking_checked: Option<(String, bool)>,
}

impl ComposePreview {
    /// Waiting to be asked for: the app wakes soon.
    pub fn due(&self) -> bool {
        self.staged.as_ref().is_some_and(|s| !s.asked)
    }

    fn has_tracking(&mut self, link: &str) -> bool {
        if let Some((checked, tracked)) = &self.tracking_checked
            && checked == link
        {
            return *tracked;
        }
        let tracked = signal_backend::tracking::clean_link(link).is_some();
        self.tracking_checked = Some((link.to_owned(), tracked));
        tracked
    }
}

impl App {
    /// Keeps the staged preview in step with the draft's first link, and
    /// asks for it once typing has stopped for a moment.
    pub(super) fn preview_tick(&mut self) {
        let Some(chat) = self.chat.as_ref().map(|chat| chat.id.clone()) else {
            self.preview = ComposePreview::default();
            return;
        };
        let text = self.input.text();
        let changed = self.preview.seen.as_ref().is_none_or(|(at, seen)| *at != chat || seen != text);
        if changed {
            if self.preview.seen.as_ref().is_some_and(|(at, _)| *at != chat) {
                // Another chat's draft: its own previews.
                self.preview = ComposePreview::default();
            }
            let text = text.to_owned();
            // An edit keeps the message's own preview (`submit_edit`), and
            // a command isn't a message.
            let editing = matches!(self.composing(), Some(crate::actions::Composing::Edit(_)));
            let command = text.starts_with('/') && !text.starts_with("//");
            let link = signal_backend::link_preview::first_previewable(&text)
                .filter(|_| !editing && !command)
                .filter(|l| !self.preview.dismissed.contains(l));
            let link = link.filter(|l| !self.preview.has_tracking(l));
            // A link typed on changes with each key, and waits again.
            if self.preview.staged.as_ref().map(|s| &s.url) != link.as_ref() {
                self.preview.staged = link.map(|url| Staged { url, state: PreviewState::Loading, since: Instant::now(), asked: false });
            }
            self.preview.seen = Some((chat, text));
        }
        if let Some(staged) = self.preview.staged.as_mut().filter(|s| !s.asked && s.since.elapsed() >= DEBOUNCE) {
            staged.asked = true;
            let url = staged.url.clone();
            // Tests never reach the network: the demo backend fetches real
            // pages. They hand the answer in as the backend would.
            if !cfg!(test) {
                self.send(Command::FetchLinkPreview { url });
            }
        }
    }

    /// The backend's answer to `FetchLinkPreview`.
    pub(super) fn on_link_preview(&mut self, url: String, preview: Option<LinkPreviewDraft>) {
        let Some(staged) = self.preview.staged.as_mut().filter(|s| s.url == url) else { return };
        staged.state = match preview {
            Some(preview) => PreviewState::Ready(preview),
            None => PreviewState::Unavailable,
        };
    }

    /// Shown over the composer: Esc removes it.
    pub fn preview_shown(&self) -> Option<&Staged> {
        self.preview.staged.as_ref().filter(|s| !matches!(s.state, PreviewState::Unavailable))
    }

    /// Esc: the preview goes, and stays gone for its link in this draft.
    /// False when none shows.
    pub(super) fn remove_link_preview(&mut self) -> bool {
        if self.preview_shown().is_none() {
            return false;
        }
        if let Some(staged) = self.preview.staged.take() {
            self.preview.dismissed.insert(staged.url);
        }
        true
    }

    /// The preview to send with `body`, if it's loaded and its link is
    /// still there; the next draft starts afresh.
    pub(super) fn take_link_preview(&mut self, body: &str) -> Option<LinkPreviewDraft> {
        let staged = self.preview.staged.take();
        self.preview.dismissed.clear();
        match staged?.state {
            PreviewState::Ready(preview) if signal_backend::link_preview::is_valid(body, &preview.url) => Some(preview),
            _ => None,
        }
    }
}
