//! `/stories`: the GUI's Stories tab as a box over the chats. A list of
//! who has stories up, in the order Desktop's `getStories` gives (unviewed
//! first, hidden ones apart), with ours at the top; a viewer that shows a
//! person's or group's stories one after another as the GUI's
//! `StoryViewer` does (each for Desktop's time, then the next person's),
//! to reply to or react to; our stories' views and replies; and a form to
//! post a text story or a photo or video, to the GUI's choices of where.
//! The rules are `signal_backend::story_feed`'s, which the GUI follows
//! too. Drawing is `crate::stories_ui`.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use signal_backend::story_feed::{self, StoryGroup, StorySettings};
use signal_backend::{ChatChange, Command, OutgoingStory, StoryTarget};
use signal_store::{Conversation, ConversationId, Story, StoryContent, StoryFont, TextStory};

use super::{App, NOTICE_SHOWN};
use crate::input::Input;

/// How often the viewer's progress moves while a story shows.
pub const TICK: Duration = Duration::from_millis(100);

/// The box and what it shows.
pub struct Stories {
    /// The stories up now (the store's, newest first), once read.
    pub all: Option<Vec<Story>>,
    pub settings: StorySettings,
    /// The list's chosen row, and whether the hidden ones show.
    pub cursor: usize,
    pub show_hidden: bool,
    pub viewer: Option<Viewer>,
    pub creator: Option<Creator>,
    /// The latest read of the settings asked for: an older one's answer,
    /// read before a change was saved, isn't taken.
    settings_asked: u64,
    /// The settings were read once: till then the list waits, rather than
    /// showing "Views off" for a moment.
    pub settings_loaded: bool,
}

/// A row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// Ours: "My Stories" (or, with none up, "My Story" to add one).
    Mine,
    /// A person's or group's stories.
    Chat(ConversationId),
    /// "Hidden stories", which shows or hides them.
    HiddenToggle,
}

/// The tabs of Desktop's `StoryViewsNRepliesModal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sheet {
    Views,
    Replies,
}

/// Whose stories, in the list's order.
pub struct Section {
    /// `None`: ours.
    pub chat: Option<ConversationId>,
    pub title: String,
    pub stories: Vec<Story>,
}

/// The GUI's story viewer.
pub struct Viewer {
    pub sections: Vec<Section>,
    pub section: usize,
    pub story: usize,
    /// When the current story (re)started counting, and how far it had got
    /// before a pause.
    started: Instant,
    shown_before: Duration,
    pub paused: bool,
    /// Our story's views or a group story's replies, open (the story
    /// waits).
    pub sheet: Option<Sheet>,
    /// A reply being typed (the story waits).
    pub reply: Option<Input>,
    /// A video's length once read, by story id (`None`: unknown, shown
    /// for Desktop's default).
    pub video_length: Option<(i64, Option<f64>)>,
    /// Delete asked about, for the story with this id.
    pub asked_delete: Option<(i64, Instant)>,
}

impl Viewer {
    pub fn current(&self) -> Option<&Story> {
        self.sections.get(self.section)?.stories.get(self.story)
    }

    pub fn title(&self) -> &str {
        self.sections.get(self.section).map_or("", |s| s.title.as_str())
    }

    /// How long this story shows (Desktop's `getStoryDuration`); `None`
    /// while that isn't known (a photo or video still downloading, a
    /// video's length still being read).
    pub fn duration(&self) -> Option<f64> {
        let story = self.current()?;
        match &story.content {
            StoryContent::Text(text) => Some(story_feed::text_seconds(&text.text, text.preview.is_some())),
            StoryContent::Media { attachment, caption, .. } => {
                attachment.local_path.as_ref()?;
                if attachment.content_type.starts_with("video/") {
                    let (id, length) = self.video_length?;
                    (id == story.id).then(|| length.map_or(story_feed::DEFAULT_SECONDS, story_feed::video_seconds))
                } else {
                    Some(story_feed::photo_seconds(caption))
                }
            }
        }
    }

    pub fn elapsed(&self) -> Duration {
        if self.paused { self.shown_before } else { self.shown_before + self.started.elapsed() }
    }

    /// How far through the current story, 0 to 1.
    pub fn progress(&self) -> f64 {
        self.duration().map_or(0., |d| (self.elapsed().as_secs_f64() / d).clamp(0., 1.))
    }

    fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        if paused {
            self.shown_before += self.started.elapsed();
        } else {
            self.started = Instant::now();
        }
        self.paused = paused;
    }

    /// Paused by hand, or waiting on something over it.
    fn waiting(&self) -> bool {
        self.sheet.is_some() || self.reply.is_some() || self.asked_delete.is_some()
    }

    /// Takes in the stories as they are now, as the GUI's viewer does:
    /// changed ones updated, deleted ones gone (the next one shows if it
    /// was the one showing). Returns false when none are left.
    fn refresh(&mut self, fresh: &[Story]) -> Refreshed {
        let showing = self.current().map(|s| s.id);
        for section in &mut self.sections {
            section.stories.retain(|story| fresh.iter().any(|s| s.id == story.id));
            for story in &mut section.stories {
                if let Some(new) = fresh.iter().find(|s| s.id == story.id) {
                    *story = new.clone();
                }
            }
        }
        let showing_section = self.sections.get(self.section).map(|s| s.chat.clone());
        self.sections.retain(|s| !s.stories.is_empty());
        if self.sections.is_empty() {
            return Refreshed::Empty;
        }
        if let Some(at) = self.sections.iter().position(|s| Some(&s.chat) == showing_section.as_ref()) {
            self.section = at;
        } else {
            self.section = self.section.min(self.sections.len() - 1);
            self.story = 0;
        }
        let stories = &self.sections[self.section].stories;
        match showing.and_then(|id| stories.iter().position(|s| s.id == id)) {
            Some(at) => {
                self.story = at;
                Refreshed::Same
            }
            None => {
                self.story = self.story.min(stories.len() - 1);
                Refreshed::Moved
            }
        }
    }
}

enum Refreshed {
    Same,
    Moved,
    Empty,
}

/// What the creator makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreatorKind {
    Text,
    /// A photo or video from a file.
    Media,
}

/// Where a story can go, as the GUI's send list offers it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    MyStory,
    List(String),
    Group(ConversationId),
}

/// A row of the creator's form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormRow {
    /// The text story's text, or the file's path.
    Text,
    Caption,
    Background,
    Font,
    Target(Target),
    Send,
}

/// The GUI's story creator and its "Send to" list, as one form.
pub struct Creator {
    pub kind: CreatorKind,
    pub text: Input,
    pub caption: Input,
    /// Desktop's backgrounds (`story_feed::text_backgrounds`) and styles,
    /// by index.
    pub background: usize,
    pub font: usize,
    pub targets: BTreeSet<Target>,
    pub row: FormRow,
    /// Why Send didn't, till the next change.
    pub error: Option<String>,
    /// My Story's first post asked who it goes to (Desktop's
    /// `hasFirstStoryPostExperience`), and when.
    pub asked_privacy: Option<Instant>,
    /// A file being read to post.
    pub reading: bool,
}

impl Creator {
    fn new(kind: CreatorKind) -> Self {
        Self {
            kind,
            text: Input::default(),
            caption: Input::default(),
            background: 0,
            font: 0,
            targets: BTreeSet::new(),
            row: FormRow::Text,
            error: None,
            asked_privacy: None,
            reading: false,
        }
    }

    /// The text story as it would go: Desktop's defaults for what the
    /// terminal can't choose (white text, no pill).
    pub fn text_story(&self) -> TextStory {
        TextStory {
            text: self.text.text().to_owned(),
            font: story_feed::TEXT_FONTS[self.font].0,
            foreground: Some(story_feed::TEXT_WHITE),
            text_background: None,
            background: story_feed::text_backgrounds()[self.background].clone(),
            preview: None,
        }
    }

    /// The field being typed in, if the row is one.
    fn field(&mut self) -> Option<&mut Input> {
        match self.row {
            FormRow::Text => Some(&mut self.text),
            FormRow::Caption => Some(&mut self.caption),
            _ => None,
        }
    }
}

impl App {
    /// `/stories`: opens the box, reading the stories and their settings.
    pub(super) fn open_stories(&mut self) {
        self.later = None;
        self.stories = Some(Stories {
            all: None,
            settings: StorySettings::default(),
            cursor: 0,
            show_hidden: false,
            viewer: None,
            creator: None,
            settings_asked: 0,
            settings_loaded: false,
        });
        self.reload_story_settings();
        self.reload_stories();
    }

    fn reload_stories(&mut self) {
        let db = self.backend.db().clone();
        self.query_then(
            async move { db.stories(chrono::Utc::now().timestamp_millis()).await.map_err(|error| format!("{error:#}")) },
            |app, stories| match stories {
                Ok(stories) => app.on_stories(stories),
                Err(error) => tracing::warn!(%error, "couldn't read the stories"),
            },
        );
    }

    fn reload_story_settings(&mut self) {
        let Some(stories) = self.stories.as_mut() else { return };
        stories.settings_asked += 1;
        let asked = stories.settings_asked;
        let db = self.backend.db().clone();
        self.query_then(
            async move { StorySettings::load(&db).await.map_err(|error| format!("{error:#}")) },
            move |app, settings| match settings {
                Ok(settings) => {
                    let Some(stories) = app.stories.as_mut().filter(|s| s.settings_asked == asked) else { return };
                    // Turned off (here or on another device): nothing shows,
                    // as the GUI's tab goes.
                    if settings.disabled {
                        app.stories = None;
                        return app.say("Stories are turned off");
                    }
                    stories.settings = settings;
                    stories.settings_loaded = true;
                }
                Err(error) => tracing::warn!(%error, "couldn't read the story settings"),
            },
        );
    }

    fn on_stories(&mut self, fresh: Vec<Story>) {
        let Some(stories) = self.stories.as_mut() else { return };
        stories.all = Some(fresh.clone());
        let Some(viewer) = stories.viewer.as_mut() else { return };
        match viewer.refresh(&fresh) {
            Refreshed::Same => {}
            Refreshed::Moved => self.show_story(),
            Refreshed::Empty => stories.viewer = None,
        }
    }

    /// The backend's story events, while the box is open.
    pub(super) fn on_story_event(&mut self, settings: bool) {
        if self.stories.is_none() {
            return;
        }
        if settings {
            self.reload_story_settings();
        } else {
            self.reload_stories();
        }
    }

    /// Everyone's stories but ours, by chat, as the GUI's list orders them.
    pub fn story_groups(&self) -> Vec<StoryGroup> {
        let Some(stories) = &self.stories else { return Vec::new() };
        let all = stories.all.as_deref().unwrap_or_default();
        story_feed::story_groups(all, &stories.settings.hidden, |chat| self.conversation(chat).map(|c| c.title.clone()))
    }

    /// The list's rows, in order.
    pub fn story_rows(&self) -> Vec<Row> {
        let Some(stories) = &self.stories else { return Vec::new() };
        let groups = self.story_groups();
        let mut rows = vec![Row::Mine];
        rows.extend(groups.iter().filter(|g| !g.hidden).map(|g| Row::Chat(g.chat.clone())));
        if groups.iter().any(|g| g.hidden) {
            rows.push(Row::HiddenToggle);
            if stories.show_hidden {
                rows.extend(groups.iter().filter(|g| g.hidden).map(|g| Row::Chat(g.chat.clone())));
            }
        }
        rows
    }

    /// The chats a story can be posted to as a group story (Desktop's
    /// `getGroupStories`), not blocked.
    pub fn story_group_targets(&self) -> Vec<Conversation> {
        let Some(stories) = &self.stories else { return Vec::new() };
        let all = stories.all.as_deref().unwrap_or_default();
        story_feed::group_stories(self.conversations.iter().chain(&self.archived), &stories.settings, all)
            .into_iter()
            .filter(|c| !c.blocked)
            .collect()
    }

    /// The creator's rows, in order.
    pub fn creator_rows(&self) -> Vec<FormRow> {
        let Some(creator) = self.stories.as_ref().and_then(|s| s.creator.as_ref()) else { return Vec::new() };
        let settings = &self.stories.as_ref().expect("creator open").settings;
        let mut rows = vec![FormRow::Text];
        match creator.kind {
            CreatorKind::Text => rows.extend([FormRow::Background, FormRow::Font]),
            CreatorKind::Media => rows.push(FormRow::Caption),
        }
        rows.push(FormRow::Target(Target::MyStory));
        rows.extend(settings.custom_lists().into_iter().map(|l| FormRow::Target(Target::List(l.id))));
        rows.extend(self.story_group_targets().into_iter().map(|g| FormRow::Target(Target::Group(g.id))));
        rows.push(FormRow::Send);
        rows
    }

    /// The chosen destinations still listed: one chosen before it was
    /// deleted, or a group since blocked or taken off the list, isn't sent
    /// to (Desktop's `SendStoryModal`, commit 5f84b7cf).
    pub fn shown_story_targets(&self) -> Vec<Target> {
        let Some(creator) = self.stories.as_ref().and_then(|s| s.creator.as_ref()) else { return Vec::new() };
        let rows = self.creator_rows();
        creator.targets.iter().filter(|t| rows.iter().any(|r| matches!(r, FormRow::Target(shown) if shown == *t))).cloned().collect()
    }

    /// Ticks while the box is open: the viewer's clock.
    pub(super) fn stories_tick(&mut self) {
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        if viewer.asked_delete.is_some_and(|(_, at)| at.elapsed() >= NOTICE_SHOWN) {
            // Not confirmed in time: it goes on, as the GUI's Cancel does.
            viewer.asked_delete = None;
            let waiting = viewer.waiting();
            viewer.set_paused(waiting);
        }
        match viewer.duration() {
            // Not ready: the clock waits (Desktop pauses until it knows).
            None => {
                viewer.started = Instant::now();
                viewer.shown_before = Duration::ZERO;
            }
            Some(seconds) if !viewer.paused && viewer.elapsed().as_secs_f64() >= seconds => self.next_story(),
            Some(_) => {}
        }
        self.read_video_length();
    }

    /// The viewer is up and its clock running: the loop wakes often.
    pub fn stories_playing(&self) -> bool {
        self.stories.as_ref().and_then(|s| s.viewer.as_ref()).is_some_and(|v| !v.paused)
    }

    /// A key while the box is open.
    pub(super) fn on_stories_key(&mut self, key: KeyEvent) {
        let Some(stories) = self.stories.as_ref() else { return };
        if stories.creator.is_some() {
            return self.on_creator_key(key);
        }
        if stories.viewer.is_some() {
            return self.on_viewer_key(key);
        }
        let rows = self.story_rows();
        let Some(stories) = self.stories.as_mut() else { return };
        stories.cursor = stories.cursor.min(rows.len().saturating_sub(1));
        let row = rows.get(stories.cursor).cloned();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.stories = None,
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => stories.cursor = stories.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => stories.cursor = (stories.cursor + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Home => stories.cursor = 0,
            KeyCode::End => stories.cursor = rows.len().saturating_sub(1),
            KeyCode::Enter | KeyCode::Char(' ') => match row {
                Some(Row::Mine) => {
                    let mine = story_feed::my_stories(stories.all.as_deref().unwrap_or_default());
                    // The GUI's: with none up, it adds a text story.
                    if mine.is_empty() { self.new_story(CreatorKind::Text) } else { self.view_stories(None) }
                }
                Some(Row::Chat(chat)) => self.view_stories(Some(chat)),
                Some(Row::HiddenToggle) => stories.show_hidden = !stories.show_hidden,
                None => {}
            },
            KeyCode::Left | KeyCode::Char('h') => self.focus_rail(),
            // The GUI's "Hide story" and "Unhide story".
            KeyCode::Char('x') => {
                if let Some(Row::Chat(chat)) = row {
                    let hidden = !stories.settings.hidden.contains(&chat);
                    if hidden {
                        stories.settings.hidden.insert(chat.clone());
                    } else {
                        stories.settings.hidden.remove(&chat);
                    }
                    self.send(Command::SetChat { conversation: chat, change: ChatChange::HideStory(hidden) });
                    self.say(if hidden { "Story hidden" } else { "Story unhidden" });
                }
            }
            // The GUI's "Go to chat".
            KeyCode::Char('m') => {
                if let Some(Row::Chat(chat)) = row {
                    if self.conversation(&chat).is_none() {
                        return self.say("There's no chat with them yet");
                    }
                    self.stories = None;
                    self.open_chat(chat, None);
                    self.set_focus(super::Focus::Composer);
                }
            }
            KeyCode::Char('t') => self.new_story(CreatorKind::Text),
            KeyCode::Char('p') => self.new_story(CreatorKind::Media),
            _ => {}
        }
    }

    /// Opens the viewer at a person's or group's stories (`None`: ours), as
    /// the GUI's does: theirs go on to the next person's, and a hidden
    /// chat's show only when it's the one opened.
    fn view_stories(&mut self, chat: Option<ConversationId>) {
        let groups = self.story_groups();
        let Some(stories) = self.stories.as_mut() else { return };
        let sections: Vec<Section> = match &chat {
            None => vec![Section { chat: None, title: "My Stories".into(), stories: story_feed::my_stories(stories.all.as_deref().unwrap_or_default()) }],
            Some(_) => groups
                .into_iter()
                .filter(|g| !g.hidden || Some(&g.chat) == chat.as_ref())
                .map(|g| Section { chat: Some(g.chat), title: g.title, stories: g.stories })
                .collect(),
        };
        let section = sections.iter().position(|s| s.chat == chat).unwrap_or(0);
        // Start at the first unviewed one, as Desktop does.
        let story = sections.get(section).and_then(|s| s.stories.iter().position(|st| !st.read)).unwrap_or(0);
        if sections.get(section).is_none_or(|s| s.stories.is_empty()) {
            return;
        }
        stories.viewer = Some(Viewer {
            sections,
            section,
            story,
            started: Instant::now(),
            shown_before: Duration::ZERO,
            paused: false,
            sheet: None,
            reply: None,
            video_length: None,
            asked_delete: None,
        });
        self.show_story();
    }

    /// The story now showing: viewed (with a view receipt, as the backend
    /// sends one), downloaded, its clock from the start.
    fn show_story(&mut self) {
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        if viewer.sheet.take().is_some() || viewer.reply.take().is_some() || viewer.asked_delete.take().is_some() {
            viewer.set_paused(false);
        }
        viewer.started = Instant::now();
        viewer.shown_before = Duration::ZERO;
        let Some(story) = viewer.current().cloned() else { return };
        if story.author.is_some() && !story.read {
            self.send(Command::ViewStory { id: story.id });
        }
        if let StoryContent::Media { attachment, .. } = &story.content
            && attachment.local_path.is_none()
        {
            self.send(Command::FetchStory { id: story.id });
        }
    }

    /// A video story's length, read once it's downloaded (the terminal
    /// shows it as a still label, timed as it would play).
    fn read_video_length(&mut self) {
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        let Some(story) = viewer.current() else { return };
        let StoryContent::Media { attachment, .. } = &story.content else { return };
        if !attachment.content_type.starts_with("video/") || viewer.video_length.is_some_and(|(id, _)| id == story.id) {
            return;
        }
        let Some(path) = attachment.local_path.clone() else { return };
        let id = story.id;
        // Asked: unknown until it's read.
        viewer.video_length = Some((id, None));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let length = signal_backend::video::probe(std::path::Path::new(&path)).map(|info| info.duration_secs).filter(|s| *s > 0.);
            let _ = tx.send(super::Msg::Run(Box::new(move |app: &mut App| {
                if let Some(viewer) = app.stories.as_mut().and_then(|s| s.viewer.as_mut())
                    && viewer.current().is_some_and(|s| s.id == id)
                {
                    viewer.video_length = Some((id, length));
                    // Its clock starts now it's known.
                    viewer.started = Instant::now();
                    viewer.shown_before = Duration::ZERO;
                }
            })));
        });
    }

    fn next_story(&mut self) {
        let Some(stories) = self.stories.as_mut() else { return };
        let Some(viewer) = stories.viewer.as_mut() else { return };
        let Some(section) = viewer.sections.get(viewer.section) else {
            stories.viewer = None;
            return;
        };
        if viewer.story + 1 < section.stories.len() {
            viewer.story += 1;
        } else if viewer.section + 1 < viewer.sections.len() {
            viewer.section += 1;
            viewer.story = viewer.sections[viewer.section].stories.iter().position(|s| !s.read).unwrap_or(0);
        } else {
            stories.viewer = None;
            return;
        }
        self.show_story();
    }

    fn previous_story(&mut self) {
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        if viewer.story > 0 {
            viewer.story -= 1;
        } else if viewer.section > 0 {
            viewer.section -= 1;
            viewer.story = viewer.sections[viewer.section].stories.len().saturating_sub(1);
        }
        self.show_story();
    }

    /// Whether the story shown can be replied to here: a group's we're
    /// still in that takes replies, or a person's that does (the GUI's).
    pub fn can_reply_to_story(&self, story: &Story) -> bool {
        if !story.allows_replies {
            return false;
        }
        match &story.group {
            Some(group) => self.conversation(group).is_some_and(|g| !g.left),
            None => story.author.is_some(),
        }
    }

    fn on_viewer_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        if let Some(reply) = viewer.reply.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    viewer.reply = None;
                    let waiting = viewer.waiting();
                    viewer.set_paused(waiting);
                }
                KeyCode::Enter => {
                    let text = reply.take();
                    viewer.reply = None;
                    let waiting = viewer.waiting();
                    viewer.set_paused(waiting);
                    self.send_story_reply(text, None);
                }
                KeyCode::Backspace if alt || ctrl => reply.delete_word_back(),
                KeyCode::Backspace => reply.backspace(),
                KeyCode::Delete => reply.delete(),
                KeyCode::Char('w') if ctrl => reply.delete_word_back(),
                KeyCode::Char('u') if ctrl => reply.delete_to_start(),
                KeyCode::Char('a') if ctrl => reply.home(),
                KeyCode::Char('e') if ctrl => reply.end(),
                KeyCode::Left => reply.left(),
                KeyCode::Right => reply.right(),
                KeyCode::Home => reply.home(),
                KeyCode::End => reply.end(),
                KeyCode::Char(c) if !ctrl => {
                    let mut buf = [0; 4];
                    reply.insert(c.encode_utf8(&mut buf));
                }
                _ => {}
            }
            return;
        }
        let Some(story) = viewer.current().cloned() else { return };
        let ours = story.author.is_none();
        let can_reply = self.can_reply_to_story(&story);
        let receipts = self.stories.as_ref().is_some_and(|s| s.settings.view_receipts_on());
        let Some(viewer) = self.stories.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') if viewer.sheet.is_some() => {
                viewer.sheet = None;
                let waiting = viewer.waiting();
                viewer.set_paused(waiting);
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                if let Some(stories) = self.stories.as_mut() {
                    stories.viewer = None;
                }
            }
            KeyCode::Right | KeyCode::Char('l') => self.next_story(),
            KeyCode::Left | KeyCode::Char('h') => self.previous_story(),
            KeyCode::Char(' ') => {
                let paused = !viewer.paused;
                viewer.set_paused(paused);
            }
            // Our story's views and replies, or a group's replies.
            KeyCode::Char('v') if ours || story.group.is_some() => {
                let tab = if !ours || (!receipts && !story.replies.is_empty()) { Sheet::Replies } else { Sheet::Views };
                viewer.sheet = Some(tab);
                viewer.set_paused(true);
            }
            KeyCode::Tab | KeyCode::BackTab if viewer.sheet.is_some() && ours => {
                viewer.sheet = Some(if viewer.sheet == Some(Sheet::Views) { Sheet::Replies } else { Sheet::Views });
            }
            // A reply: for a group's story, among its replies (the GUI's
            // "Reply to Group" opens them with the reply box).
            KeyCode::Char('r') | KeyCode::Enter if can_reply => {
                if story.group.is_some() {
                    viewer.sheet = Some(Sheet::Replies);
                }
                viewer.reply = Some(Input::default());
                viewer.set_paused(true);
            }
            KeyCode::Char('r') | KeyCode::Enter if story.group.is_some() && story.allows_replies => {
                self.say(story_feed::NOT_A_MEMBER_TEXT);
            }
            KeyCode::Char(c @ '1'..='6') if can_reply => {
                let emoji = story_feed::REACTIONS[c as usize - '1' as usize];
                self.send_story_reply(String::new(), Some(emoji.to_owned()));
            }
            KeyCode::Char('d') if ours => {
                if viewer.asked_delete.is_some_and(|(id, at)| id == story.id && at.elapsed() < NOTICE_SHOWN) {
                    viewer.asked_delete = None;
                    self.send(Command::DeleteStory { id: story.id });
                    if let Some(stories) = self.stories.as_mut() {
                        let fresh: Vec<Story> = stories.all.iter().flatten().filter(|s| s.id != story.id).cloned().collect();
                        stories.all = Some(fresh.clone());
                        // Out of the viewer at once, as the GUI drops it.
                        if let Some(viewer) = stories.viewer.as_mut() {
                            match viewer.refresh(&fresh) {
                                Refreshed::Same => viewer.set_paused(false),
                                Refreshed::Moved => self.show_story(),
                                Refreshed::Empty => stories.viewer = None,
                            }
                        }
                    }
                    self.say("Story deleted");
                } else {
                    viewer.asked_delete = Some((story.id, Instant::now()));
                    viewer.set_paused(true);
                }
            }
            _ => {}
        }
    }

    /// Sends a reply or reaction to the story shown, as the GUI's viewer
    /// does: to the chat with them, or among a group story's replies.
    fn send_story_reply(&mut self, text: String, emoji: Option<String>) {
        let Some(story) = self.stories.as_ref().and_then(|s| s.viewer.as_ref()).and_then(|v| v.current()) else { return };
        if text.trim().is_empty() && emoji.is_none() {
            return;
        }
        let id = story.id;
        // Desktop's toasts (`ToastType.StoryReact`, `StoryReply`).
        self.say(if emoji.is_some() { "Reaction sent" } else { "Reply sent" });
        self.send(Command::ReplyToStory { id, body: text, emoji });
    }

    /// Opens the creator for a text story or a photo or video.
    fn new_story(&mut self, kind: CreatorKind) {
        if let Some(stories) = self.stories.as_mut() {
            stories.creator = Some(Creator::new(kind));
        }
    }

    fn on_creator_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let rows = self.creator_rows();
        let Some(creator) = self.stories.as_mut().and_then(|s| s.creator.as_mut()) else { return };
        if creator.reading {
            return;
        }
        let at = rows.iter().position(|r| *r == creator.row).unwrap_or(0);
        let step = |creator: &mut Creator, by: isize| {
            creator.row = rows[(at as isize + by).rem_euclid(rows.len() as isize) as usize].clone();
        };
        match (key.code, creator.row.clone()) {
            (KeyCode::Esc, _) => {
                if let Some(stories) = self.stories.as_mut() {
                    stories.creator = None;
                }
            }
            (KeyCode::Up | KeyCode::BackTab, _) => step(creator, -1),
            (KeyCode::Down | KeyCode::Tab, _) => step(creator, 1),
            (KeyCode::Enter, FormRow::Send) => self.post_story(),
            (KeyCode::Left | KeyCode::Right, FormRow::Background) => {
                let count = story_feed::text_backgrounds().len();
                let by = if key.code == KeyCode::Left { count - 1 } else { 1 };
                creator.background = (creator.background + by) % count;
            }
            (KeyCode::Left | KeyCode::Right, FormRow::Font) => {
                let count = story_feed::TEXT_FONTS.len();
                let by = if key.code == KeyCode::Left { count - 1 } else { 1 };
                creator.font = (creator.font + by) % count;
            }
            (KeyCode::Enter | KeyCode::Char(' '), FormRow::Target(target)) => self.toggle_story_target(target),
            (KeyCode::Enter, _) => step(creator, 1),
            _ => {
                let Some(field) = creator.field() else { return };
                match key.code {
                    KeyCode::Backspace if alt || ctrl => field.delete_word_back(),
                    KeyCode::Backspace => field.backspace(),
                    KeyCode::Delete => field.delete(),
                    KeyCode::Char('w') if ctrl => field.delete_word_back(),
                    KeyCode::Char('u') if ctrl => field.delete_to_start(),
                    KeyCode::Char('k') if ctrl => field.delete_to_end(),
                    KeyCode::Char('a') if ctrl => field.home(),
                    KeyCode::Char('e') if ctrl => field.end(),
                    KeyCode::Left if alt || ctrl => field.word_left(),
                    KeyCode::Right if alt || ctrl => field.word_right(),
                    KeyCode::Left => field.left(),
                    KeyCode::Right => field.right(),
                    KeyCode::Home => field.home(),
                    KeyCode::End => field.end(),
                    KeyCode::Char(c) if !ctrl => {
                        let mut buf = [0; 4];
                        field.insert(c.encode_utf8(&mut buf));
                    }
                    _ => return,
                }
                creator.error = None;
            }
        }
    }

    /// Text pasted while the creator or a reply is open goes in its field.
    pub(super) fn paste_into_stories(&mut self, text: &str) {
        let Some(stories) = self.stories.as_mut() else { return };
        let text = text.replace(['\r', '\n'], " ");
        if let Some(field) = stories.creator.as_mut().and_then(Creator::field) {
            field.insert(&text);
        } else if let Some(reply) = stories.viewer.as_mut().and_then(|v| v.reply.as_mut()) {
            reply.insert(&text);
        }
    }

    /// Picks or unpicks where the story goes. The first time My Story is
    /// picked, the GUI asks who it goes to (Desktop's
    /// `hasFirstStoryPostExperience`); here it asks once whether it goes
    /// to all Signal connections, My Story's start, and a second press
    /// saves that, as saving the GUI's dialog unchanged does.
    fn toggle_story_target(&mut self, target: Target) {
        let Some(stories) = self.stories.as_mut() else { return };
        let Some(creator) = stories.creator.as_mut() else { return };
        creator.error = None;
        if creator.targets.remove(&target) {
            return;
        }
        if target == Target::MyStory && !stories.settings.my_story_privacy_set {
            if creator.asked_privacy.is_some_and(|at| at.elapsed() < NOTICE_SHOWN) {
                creator.asked_privacy = None;
                let list = stories.settings.my_story();
                match stories.settings.lists.iter_mut().find(|l| l.id == list.id) {
                    Some(existing) => *existing = list.clone(),
                    None => stories.settings.lists.push(list.clone()),
                }
                stories.settings.my_story_privacy_set = true;
                creator.targets.insert(target);
                self.send(Command::SaveStoryList(list));
            } else {
                creator.asked_privacy = Some(Instant::now());
            }
            return;
        }
        creator.targets.insert(target);
    }

    /// The form's Send: a text story at once; a photo or video once its
    /// file is read and checked as the GUI checks it.
    fn post_story(&mut self) {
        let targets: Vec<StoryTarget> = self
            .shown_story_targets()
            .into_iter()
            .map(|t| match t {
                Target::MyStory => StoryTarget::MyStory,
                Target::List(id) => StoryTarget::List(id),
                Target::Group(id) => StoryTarget::Group(id),
            })
            .collect();
        let Some(stories) = self.stories.as_mut() else { return };
        let Some(creator) = stories.creator.as_mut() else { return };
        if targets.is_empty() {
            creator.error = Some("Choose where it goes".into());
            return;
        }
        match creator.kind {
            CreatorKind::Text => {
                // Desktop's `hasChanges`: some text.
                if creator.text.text().trim().is_empty() {
                    creator.error = Some("Add text".into());
                    return;
                }
                let story = OutgoingStory::Text { story: Box::new(creator.text_story()), preview: None };
                stories.creator = None;
                self.send(Command::PostStory { story, targets });
                self.say("Story sent");
            }
            CreatorKind::Media => {
                let Some(path) = super::parse_path(creator.text.text()) else {
                    creator.error = Some("Type the file's path".into());
                    return;
                };
                let caption = creator.caption.text().trim().to_owned();
                creator.reading = true;
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let read = std::fs::read(&path).map_err(|error| format!("Couldn't read {name}: {error}")).and_then(|bytes| {
                        let content_type = story_feed::story_file_type(&name, &bytes);
                        match story_feed::story_file_problem(&bytes, &content_type) {
                            Some(problem) => Err(problem.to_owned()),
                            None => Ok((bytes, content_type)),
                        }
                    });
                    let _ = tx.send(super::Msg::Run(Box::new(move |app: &mut App| app.on_story_file(read, caption, targets))));
                });
            }
        }
    }

    fn on_story_file(&mut self, read: Result<(Vec<u8>, String), String>, caption: String, targets: Vec<StoryTarget>) {
        let Some(stories) = self.stories.as_mut() else { return };
        let Some(creator) = stories.creator.as_mut() else { return };
        creator.reading = false;
        match read {
            Ok((bytes, content_type)) => {
                stories.creator = None;
                let story = OutgoingStory::Media { bytes: std::sync::Arc::new(bytes), content_type, caption, styles: Vec::new() };
                self.send(Command::PostStory { story, targets });
                self.say("Story sent");
            }
            Err(error) => creator.error = Some(error),
        }
    }
}

/// A font's name, for the form.
pub fn font_name(font: StoryFont) -> &'static str {
    story_feed::TEXT_FONTS.iter().find(|(f, _)| *f == font).map_or("Regular", |(_, name)| name)
}
