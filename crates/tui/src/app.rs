//! The terminal app's state: what it shows, and what it does with keys,
//! the backend's events and what it reads from the database.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use signal_backend::{Backend, CallStatus, CallUpdate, Command, ConnectionState, Event, HistoryProgress};
use signal_store::{Conversation, ConversationId, ConversationKind, DirectoryEntry, Membership, Message, MessageRequestResponse, SearchHit};

use crate::actions::{self, Action, Choice, Composing, Overlay};
use crate::graphics::Graphics;
use crate::images::{self, Images};
use crate::complete::{self, Typeahead};
use crate::input::Input;
use crate::poll::{self, PollForm};
use crate::search::{self, Found, Search};
use crate::timeline::Laid;
use crate::video::Video;

// A child of this module, for the app's state it reads and changes.
#[path = "chat_actions.rs"]
mod chat_actions;
pub mod compose_preview;
pub mod later;
pub mod notify;
pub mod own_profile;
pub mod settings;
pub mod status;
pub mod sticker_picker;
pub mod stories;
pub mod voice;
// Group settings, calls beyond the open chat's and safety numbers, with
// the boxes they show (`crate::panel`).
#[path = "panels.rs"]
pub(crate) mod panels;
#[path = "group.rs"]
mod group;
#[path = "calls.rs"]
mod calls;
#[path = "safety.rs"]
mod safety;

/// Messages loaded at a time.
const PAGE: u32 = 60;
/// How often the chat list is read again, at most, while it changes.
const RELOAD_EVERY: Duration = Duration::from_millis(150);
/// Desktop's typing indicator lasts this long without another.
const TYPING_SHOWN: Duration = Duration::from_secs(15);
/// The composer says we're still typing this often (the GUI's
/// `TYPING_REFRESH`).
const TYPING_REFRESH: Duration = Duration::from_secs(10);
/// How long a passing notice stays in the status line.
const NOTICE_SHOWN: Duration = Duration::from_secs(6);
/// How long quitting waits for a hang-up to reach the other side, as the
/// GUI does (`main_window::HANG_UP_WAIT`).
const HANG_UP_WAIT: Duration = Duration::from_secs(2);
/// Without word from the terminal on focus, how long after the last input
/// someone counts as there.
const AWAY_AFTER: Duration = Duration::from_secs(60);
/// A wait between ticks this long means the Mac slept (the loop wakes at
/// least every half second).
const SLEPT_AFTER: Duration = Duration::from_secs(30);
/// Rows a mouse wheel step scrolls.
const WHEEL_ROWS: usize = 3;
/// How long a message jumped to from search stays highlighted.
const FOUND_SHOWN: Duration = Duration::from_secs(4);
/// A file read to send.
pub struct Attachment {
    bytes: Vec<u8>,
    file_name: Option<String>,
    /// Sent as a photo (see [`is_picture`]), else as a file.
    picture: bool,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment").field("len", &self.bytes.len()).field("file_name", &self.file_name).finish()
    }
}

/// Checks a file to send against Signal's limits and reads it (off the UI
/// thread). The size first, so a file far over the limit isn't read at
/// all. A video the backend re-encodes is judged as the GUI's `add_video`
/// judges it: by its length, and by its size once re-encoded (or as it
/// is, when that's small enough already); one that can't be read as a
/// video is judged as a file.
fn read_attachment(path: &Path, config: &signal_backend::RemoteConfig, phone: Option<&str>) -> Result<Attachment, String> {
    let too_big = |len: u64| signal_backend::too_big_to_send(usize::try_from(len).unwrap_or(usize::MAX), config);
    let over = || format!("That's over Signal's limit of {}", signal_backend::size_limit_label(config.attachment_max_bytes()));
    let len = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => return Err(format!("{} isn't a file", path.display())),
        Err(error) => return Err(format!("Can't read {}: {error}", path.display())),
    };
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
    let video = name
        .as_deref()
        .filter(|name| signal_backend::video::transcodes(signal_backend::media::content_type_for_file(name)))
        .and_then(|_| signal_backend::video::probe(path));
    if let Some(info) = &video {
        if info.duration_secs > signal_backend::video::max_duration_secs(phone) {
            return Err("That video is too long to send".into());
        }
        let target = signal_backend::video::target_for(phone, info.duration_secs);
        if too_big(signal_backend::video::estimated_size(info, &target)) && too_big(len) {
            return Err(over());
        }
    } else if too_big(len) {
        return Err(over());
    }
    let bytes = std::fs::read(path).map_err(|error| format!("Can't read {}: {error}", path.display()))?;
    // Again, as it was read: the file may have grown since (a video's
    // re-encoding decides, as above).
    if video.is_none() && too_big(bytes.len() as u64) {
        return Err(over());
    }
    let picture = video.is_none() && is_picture(&bytes);
    Ok(Attachment { bytes, file_name: name, picture })
}

/// Whether a file to send is a picture, by its signature, as the GUI's
/// composer decides (`image_format`): only a picture goes the photo way,
/// through the image optimizer, whatever its name says.
fn is_picture(bytes: &[u8]) -> bool {
    matches!(
        bytes,
        [0x89, b'P', b'N', b'G', ..]
            | [0xFF, 0xD8, 0xFF, ..]
            | [b'G', b'I', b'F', b'8', ..]
            | [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..]
            | [b'I', b'I', b'*', 0, ..]
            | [b'M', b'M', 0, b'*', ..]
            | [b'B', b'M', ..]
    )
}

/// What comes to the UI thread.
pub enum Msg {
    Term(TermEvent),
    Backend(Event),
    /// The backend's events stopped: it's gone.
    BackendGone,
    /// The chat list, and whose safety numbers changed since we verified
    /// them; an error leaves what's shown as it is.
    Conversations(Result<(Vec<Conversation>, Vec<Conversation>, HashSet<String>), String>),
    /// A file `/attach` read, or why it won't go.
    /// `command` is what was typed, back in the composer if it won't go;
    /// `quote`, the message being replied to when it was attached.
    Attached { conversation: ConversationId, file: Result<Attachment, String>, command: String, quote: Option<i64> },
    /// SIGHUP or SIGTERM (the terminal closed, or a shutdown): quit as
    /// Ctrl-Q does, hanging up first.
    Quit,
    /// A page of a chat's messages: the latest (`before` none) or older.
    /// `generation`: the [`OpenChat`] that asked.
    /// A page of messages; an error changes nothing, so it's asked again.
    Messages { conversation: ConversationId, generation: u64, before: Option<i64>, messages: Result<Vec<Message>, String> },
    /// One message, read again after it changed (`None`: it's gone).
    /// A message read again (`None`: deleted); an error leaves it as shown.
    Message { conversation: ConversationId, generation: u64, id: i64, message: Result<Option<Message>, String> },
    Names { conversation: ConversationId, names: Vec<(String, String)> },
    Picture(images::Loaded),
    /// The messages around `target`, a search result, for the chat opened
    /// at it.
    Around { conversation: ConversationId, generation: u64, target: i64, messages: Result<Vec<Message>, String> },
    /// The messages after `after`, for a chat showing older ones.
    Newer { conversation: ConversationId, generation: u64, after: i64, messages: Result<Vec<Message>, String> },
    /// What search `asked` found: messages, and contacts and groups
    /// without a chat.
    Found { asked: u64, found: Result<(Vec<SearchHit>, Vec<DirectoryEntry>), String> },
    /// A chat with a contact or group from search made, to open.
    Started { conversation: ConversationId, result: Result<(), String> },
    /// What `/save` did, for the status line.
    Saved(String),
    /// A chat's pinned messages, newest pin first.
    Pins { conversation: ConversationId, pins: Result<Vec<i64>, String> },
    /// The account's settings the message actions follow: the reaction
    /// bar's six, and whether the admin delete confirmation was confirmed.
    Settings { reactions: Vec<String>, admin_delete_seen: bool },
    /// Audio: a waveform decoded, or what plays next.
    Voice(voice::VoiceMsg),
    /// The stickers sent last, for the sticker picker.
    RecentStickers(Vec<(Vec<u8>, u32)>),
    /// Something to do with a result that came back (`panels::query_then`).
    Run(Box<dyn FnOnce(&mut App) + Send>),
    /// The settings `/settings` shows and notifications follow, read.
    /// With the number of changes made here when its read began
    /// (`App::load_prefs`).
    Prefs(u64, settings::Prefs),
    /// A new message's chat and the message, for its notification.
    Notification(notify::Found),
    /// Our profile, for `/profile`.
    OwnProfile(signal_backend::OwnProfile),
}

/// The catch-up after starting, as the GUI's `CatchUp`.
#[derive(Debug, Clone)]
pub struct CatchUp {
    /// When it started (unix millis): the bar runs from the first queued
    /// message's server time to this.
    pub since: i64,
    started: Instant,
    /// Server times of the first queued message and the latest one read.
    pub first: Option<i64>,
    pub latest: Option<i64>,
}

impl CatchUp {
    fn new() -> Self {
        Self { since: chrono::Utc::now().timestamp_millis(), started: Instant::now(), first: None, latest: None }
    }

    /// 0 to 1, or `None` before the first message.
    pub fn fraction(&self) -> Option<f64> {
        let (first, latest) = (self.first?, self.latest?);
        let span = (self.since - first).max(1) as f64;
        Some(((latest - first).max(0) as f64 / span).clamp(0., 1.))
    }
}

/// How long to wait for the connection before showing the app anyway (the
/// GUI's `CATCH_UP_CONNECT_TIMEOUT`).
const CATCH_UP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// Waiting for the backend to say whether it's linked.
    Starting,
    Link { url: Option<String>, error: Option<String> },
    Main,
}

/// The rail's tabs, left of the chats: the GUI's navigation tabs
/// (`views::nav`), in its order. Calls, Stories and Later take the chat
/// list's place, as the GUI's do (`/history`, `/stories` and `/later` show
/// them too); Settings is the box `/settings` opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailTab {
    Chats,
    Calls,
    Stories,
    Later,
    Settings,
}

impl RailTab {
    pub const ALL: [RailTab; 5] = [RailTab::Chats, RailTab::Calls, RailTab::Stories, RailTab::Later, RailTab::Settings];

    pub fn label(self) -> &'static str {
        match self {
            RailTab::Chats => "Chats",
            RailTab::Calls => "Calls",
            RailTab::Stories => "Stories",
            RailTab::Later => "Later",
            RailTab::Settings => "Settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The tab's list: the chats, or the calls, stories or saved messages
    /// in their place.
    Chats,
    Composer,
    /// A message is selected in the timeline (Desktop's targeted message).
    Timeline,
    /// The rail: ↑↓ switch tabs, → goes back to the tab's list.
    Rail,
}

/// The chat on screen.
/// A chat's unread count, marked unread, unread votes and reactions, and
/// its newest message.
type UnreadState = ((u32, bool, bool, bool), Option<i64>);

pub struct OpenChat {
    pub id: ConversationId,
    /// Which opening of the chat this is: the same chat opened again (once
    /// cleared, say) takes no answers to what the last one asked.
    generation: u64,
    pub messages: Vec<Message>,
    /// People's names, looked up for the chat's members and authors.
    pub names: HashMap<String, String>,
    /// Rows scrolled up from the newest.
    pub scroll: usize,
    pub loading_older: bool,
    /// Its first message is loaded.
    pub at_start: bool,
    /// Its newest message is loaded. Not when it was opened at a search
    /// result: newer pages load as it scrolls down.
    pub at_end: bool,
    pub loading_newer: bool,
    /// A message jumped to from search, to scroll to once laid out.
    pub found: Option<i64>,
    /// It, highlighted for a moment.
    pub highlight: Option<(i64, Instant)>,
    /// Rows laid out before a newer page came: the view keeps its place,
    /// counted from the bottom, by the rows the page adds.
    pub rows_before_newer: Option<usize>,
    /// Attachments asked for (message id, index): shown as downloading.
    pub fetched: HashSet<(i64, usize)>,
    /// The message selected in the timeline, for its actions.
    pub selected: Option<i64>,
    /// The selection moved: the next draw scrolls it into view.
    pub reveal: bool,
    /// Once the newest page is here, the newest message is selected (End
    /// in a chat opened at a search result).
    select_newest: bool,
    /// The chat's pinned messages, newest pin first.
    pub pins: Vec<i64>,
    /// Bumped whenever what's laid out changes.
    pub version: u64,
    /// The layout, for ((width, height), version).
    pub laid: Option<((u16, u16), u64, Laid)>,
    /// The first page has come. Until then, and while an older page
    /// loads, removals are remembered so the page can't bring them back.
    first_page_loaded: bool,
    removed_while_loading: HashSet<i64>,
    /// What was unread when MarkRead last went out (see `unread_state`):
    /// sent again only for something new, never for a flag that stays
    /// (marked unread, while offline, clears only on the server).
    mark_read_sent: Option<UnreadState>,
}

impl OpenChat {
    fn new(id: ConversationId) -> Self {
        static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id,
            generation: OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            messages: Vec::new(),
            names: HashMap::new(),
            scroll: 0,
            loading_older: false,
            at_start: false,
            at_end: true,
            loading_newer: false,
            found: None,
            highlight: None,
            rows_before_newer: None,
            fetched: HashSet::new(),
            selected: None,
            reveal: false,
            select_newest: false,
            pins: Vec::new(),
            version: 0,
            laid: None,
            mark_read_sent: None,
            first_page_loaded: false,
            removed_while_loading: HashSet::new(),
        }
    }

    fn changed(&mut self) {
        self.version += 1;
    }

    /// Takes out of `messages` any removed while a page was being read,
    /// and forgets the removals once no page is.
    fn drop_removed(&mut self, messages: &mut Vec<Message>) {
        messages.retain(|m| !self.removed_while_loading.contains(&m.id));
        if !self.loading_older && !self.loading_newer {
            self.removed_while_loading.clear();
        }
    }
}

pub struct App {
    backend: Backend,
    tx: Sender<Msg>,
    pub graphics: Graphics,
    pub images: Images,
    pub video: Video,
    pub screen: Screen,
    pub focus: Focus,
    pub connection: Option<ConnectionState>,
    pub history: Option<HistoryProgress>,
    /// The queue of messages that came while the app was closed, being
    /// read: the app waits on it, as the GUI does (`views::syncing`).
    pub catching_up: Option<CatchUp>,
    /// Notifications for new messages (held during the catch-up).
    pub notify: notify::Notify,
    /// The settings notifications follow and `/settings` shows.
    pub prefs: settings::Prefs,
    /// `/settings`, over the chat.
    pub settings: Option<settings::SettingsView>,
    /// Settings reads and this device's settings writes, run one at a time
    /// in the order asked (`App::save_setting` in `app/settings.rs`).
    setting_jobs: std::cell::OnceCell<futures::channel::mpsc::UnboundedSender<futures::future::BoxFuture<'static, ()>>>,
    /// Changes made in `/settings` so far: a read begun before the latest
    /// is older than what shows.
    pub(crate) prefs_changes: u64,
    /// `/profile`, over the chat.
    pub profile_view: Option<own_profile::ProfileView>,
    /// A passing notice for the status line.
    pub notice: Option<(String, Instant)>,
    pub conversations: Vec<Conversation>,
    /// Direct chats' titles by service id: people's names.
    pub titles: HashMap<String, String>,
    /// The highlighted row of the chat list.
    pub cursor: usize,
    pub chat: Option<OpenChat>,
    pub input: Input,
    /// Unsent text of the chats not open, as Desktop keeps a draft per
    /// chat (one entry per chat with text; none for an empty one).
    drafts: HashMap<ConversationId, (String, Vec<(String, String)>)>,
    /// The "@Name"s picked from the type-ahead, with who each is (the
    /// GUI's `Composer::mentions`): sent as mentions while still in the text.
    mentions: Vec<(String, String)>,
    /// What's suggested for the word at the composer's cursor.
    pub typeahead: Option<Typeahead>,
    /// The text the suggestions were put away for (Esc), till it changes.
    typeahead_dismissed: Option<String>,
    typing_sent: Option<Instant>,
    /// Who's typing where, and since when.
    pub typing: HashMap<ConversationId, Vec<(String, Instant)>>,
    pub call: Option<CallUpdate>,
    pub call_audio: bool,
    pub call_video: bool,
    /// The call screen is up (rather than the chats, with the call going on).
    pub call_shown: bool,
    /// Our ACI, once the account is ready (admins-only groups need it).
    pub(crate) our_aci: Option<String>,
    /// Our number, once ready: video limits depend on its country.
    our_phone: Option<String>,
    /// People whose safety number changed since we verified it.
    pub(crate) unverified: HashSet<String>,
    /// Archived chats: not listed, but a chat open when it's archived (on
    /// the phone, say) is still checked before sending, and mutes count.
    pub(crate) archived: Vec<Conversation>,
    /// The list shows the archived chats (the GUI's and Desktop's
    /// "Archived chats" button at the end of the list).
    pub archive_open: bool,
    /// Searching, in place of the list: `/` in the chats.
    pub search: Option<Search>,
    /// A chat just made from search, to open once it's listed.
    pending_open: Option<ConversationId>,
    /// A send stopped for safety numbers: the chat, the people, what was
    /// being sent, and when. The same send again, while the warning shows,
    /// goes anyway (the GUI's "Send anyway", for the draft it was asked on).
    safety_asked: Option<(ConversationId, Vec<String>, String, Instant)>,
    /// The group call's video asked for (demux ids), as last sent.
    group_video: Vec<u32>,
    /// Whether the terminal is in front, once it has said (not all do:
    /// tmux without `focus-events`, for one).
    focus_reported: Option<bool>,
    /// The last key, click or paste.
    last_input: Instant,
    /// The last tick, by the wall clock: `Instant` stops while the Mac
    /// sleeps.
    last_tick: std::time::SystemTime,
    pub help: bool,
    /// Where the rail's tabs were drawn, for clicks; empty when the screen
    /// is too narrow for the rail.
    pub rail_hits: Vec<(ratatui::layout::Rect, RailTab)>,
    /// The Later tab, open.
    pub later: Option<later::Later>,
    /// The messages saved for later.
    pub saved: later::Saved,
    /// The "New poll" form, open over the chat, and the chat it's for.
    pub poll_form: Option<(ConversationId, PollForm)>,
    /// A reply or an edit the composer is writing, and the chat it's in.
    pub composing: Option<(ConversationId, Composing)>,
    /// A message's menu or one of its dialogs, over the open chat.
    pub overlay: Option<Overlay>,
    /// The reaction bar's six, as the account has them.
    pub reactions: Vec<String>,
    /// Desktop's admin delete confirmation was confirmed once.
    admin_delete_seen: bool,
    /// Audio playing, and a voice message recording.
    pub voice: voice::Voice,
    /// `/sticker`'s picker, over the chat.
    pub sticker_picker: Option<sticker_picker::StickerPicker>,
    /// `/stories`'s box, over the chats.
    pub stories: Option<stories::Stories>,
    /// The draft's link preview.
    pub preview: compose_preview::ComposePreview,
    pub quit: bool,
    /// Quitting once the call we hung up on ends (or `HANG_UP_WAIT` passes).
    quit_after_call: Option<Instant>,
    /// Ring the terminal's bell after the next draw.
    pub bell: bool,
    /// The timeline's height as last drawn, for paging.
    pub timeline_rows: u16,
    /// Asked for by the last draw: older messages.
    pub want_older: bool,
    /// And newer ones, in a chat opened at a search result.
    pub want_newer: bool,
    /// Pictures on screen in the last draw that aren't downloaded, for
    /// /download.
    pub want_fetch: Vec<(i64, usize)>,
    conversations_dirty: bool,
    loading_conversations: bool,
    pub(crate) last_load: Option<Instant>,
    /// Where `/save` saves without a path: Downloads, as the GUI's Save
    /// starts there.
    pub downloads: PathBuf,
    /// The chat commands' confirmations and lookups (`chat_actions`).
    chat_actions: chat_actions::ChatActions,
    /// A box of `crate::panel` over the chat, and what its commands wait on.
    pub panel: Option<crate::panel::Panel>,
    extras: panels::Extras,
}

impl App {
    pub fn new(backend: Backend, tx: Sender<Msg>, graphics: Graphics) -> Self {
        let picture_tx = tx.clone();
        let picture_tx = std::sync::Mutex::new(picture_tx);
        let images = Images::new(graphics.clone(), move |loaded| {
            let _ = picture_tx.lock().map(|tx| tx.send(Msg::Picture(loaded)));
        });
        Self {
            backend,
            tx,
            graphics,
            images,
            video: Video::default(),
            screen: Screen::Starting,
            focus: Focus::Chats,
            connection: None,
            history: None,
            catching_up: None,
            notify: Default::default(),
            prefs: Default::default(),
            setting_jobs: Default::default(),
            prefs_changes: 0,
            settings: None,
            profile_view: None,
            notice: None,
            our_aci: None,
            our_phone: None,
            unverified: HashSet::new(),
            archived: Vec::new(),
            archive_open: false,
            search: None,
            pending_open: None,
            safety_asked: None,
            quit_after_call: None,
            conversations: Vec::new(),
            titles: HashMap::new(),
            cursor: 0,
            chat: None,
            input: Input::default(),
            drafts: HashMap::new(),
            mentions: Vec::new(),
            typeahead: None,
            typeahead_dismissed: None,
            typing_sent: None,
            typing: HashMap::new(),
            call: None,
            call_audio: true,
            call_video: false,
            call_shown: false,
            group_video: Vec::new(),
            focus_reported: None,
            last_input: Instant::now(),
            last_tick: std::time::SystemTime::now(),
            help: false,
            poll_form: None,
            composing: None,
            overlay: None,
            reactions: signal_emoji::default_reactions(None),
            admin_delete_seen: false,
            voice: voice::Voice::default(),
            sticker_picker: None,
            stories: None,
            preview: compose_preview::ComposePreview::default(),
            quit: false,
            bell: false,
            timeline_rows: 20,
            want_older: false,
            want_newer: false,
            want_fetch: Vec::new(),
            conversations_dirty: false,
            loading_conversations: false,
            last_load: None,
            downloads: directories::UserDirs::new()
                .and_then(|dirs| dirs.download_dir().map(Path::to_owned))
                .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().join("Downloads")))
                .unwrap_or_default(),
            chat_actions: Default::default(),
            panel: None,
            rail_hits: Vec::new(),
            later: None,
            saved: Default::default(),
            extras: Default::default(),
        }
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub(crate) fn send(&self, command: Command) {
        self.backend.send(command);
    }

    /// Runs `query` on the backend's runtime (where the database is read)
    /// and hands its result back as a message.
    fn query<T, F>(&self, query: F, into: impl FnOnce(T) -> Msg + Send + 'static)
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let tx = self.tx.clone();
        // Spawned already; its result comes back through `tx`.
        drop(self.backend.spawn(async move {
            let _ = tx.send(into(query.await));
        }));
    }

    /// The history transfer is running, and the app waits on it, as the
    /// GUI does (its `AppState::syncing_history`): nothing is read or sent
    /// from a half-loaded database.
    /// The app waits on the history transfer or the catch-up, showing
    /// their screen in place of the chats.
    pub fn waiting(&self) -> bool {
        self.syncing_history().is_some() || self.catching_up.is_some()
    }

    fn end_catch_up(&mut self) {
        if self.catching_up.take().is_some() {
            self.release_held_notification();
        }
    }

    pub fn syncing_history(&self) -> Option<&HistoryProgress> {
        self.history
            .as_ref()
            .filter(|p| matches!(p, HistoryProgress::Waiting | HistoryProgress::Downloading { .. } | HistoryProgress::Importing { .. }))
    }

    fn on_history(&mut self, progress: HistoryProgress) {
        match &progress {
            HistoryProgress::Failed(error) => {
                self.history = None;
                self.say(format!("Couldn't transfer your messages from your phone: {error}"));
            }
            HistoryProgress::Skipped => self.history = None,
            HistoryProgress::Done { messages, .. } => {
                self.history = None;
                self.conversations_dirty = true;
                self.last_load = None;
                self.say(format!("Synced {messages} messages from your phone"));
            }
            _ => self.history = Some(progress),
        }
    }

    /// Empties the composer, with its picks and suggestions.
    fn take_input(&mut self) -> String {
        self.mentions.clear();
        self.typeahead = None;
        self.typeahead_dismissed = None;
        self.input.take()
    }

    /// The suggestions for where the composer's cursor is now.
    fn refresh_typeahead(&mut self) {
        let text = self.input.text();
        // Nothing left to mention: forget picks, so "@Name" typed later is
        // text (as the GUI does).
        if !text.contains('@') {
            self.mentions.clear();
        }
        if self.typeahead_dismissed.as_deref() == Some(text) {
            self.typeahead = None;
            return;
        }
        self.typeahead_dismissed = None;
        let members = self.mention_candidates();
        let cursor = self.input.before_cursor().len();
        self.typeahead = complete::find(self.input.text(), cursor, &members, self.typeahead.as_ref());
    }

    /// The open group's other members with their names, by name (the
    /// GUI's `Composer::load_members`); none in a 1:1 chat.
    fn mention_candidates(&self) -> Vec<(String, String)> {
        let (Some(chat), Some(conversation)) = (&self.chat, self.open_conversation()) else { return Vec::new() };
        if conversation.kind != ConversationKind::Group {
            return Vec::new();
        }
        let mut members: Vec<(String, String)> = conversation
            .members
            .iter()
            .filter(|m| Some(*m) != self.our_aci.as_ref())
            .filter_map(|m| Some((m.clone(), chat.names.get(m)?.clone())))
            .collect();
        members.sort_by_key(|(_, name)| name.to_lowercase());
        members
    }

    /// Puts the highlighted suggestion in place of what it completes.
    fn accept_typeahead(&mut self) {
        let Some(typeahead) = self.typeahead.take() else { return };
        let Some(replacement) = typeahead.replacement() else { return };
        if let Some(complete::Item::Person { aci, name }) = typeahead.items.get(typeahead.selected) {
            self.mentions.push((format!("@{name}"), aci.clone()));
        }
        self.input.replace(typeahead.range, &replacement);
        self.refresh_typeahead();
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    /// The open chat's row in the list.
    pub fn open_conversation(&self) -> Option<&Conversation> {
        let chat = self.chat.as_ref()?;
        self.conversation(&chat.id)
    }

    /// The chats the list shows: the inbox or the archive.
    pub fn listed(&self) -> &[Conversation] {
        if self.archive_open { &self.archived } else { &self.conversations }
    }

    /// The list's rows: its chats, and in the inbox, with any archived, the
    /// "Archived chats" button after them.
    pub fn list_rows(&self) -> usize {
        self.listed().len() + usize::from(self.archive_button())
    }

    pub fn archive_button(&self) -> bool {
        !self.archive_open && !self.archived.is_empty()
    }

    /// Shows the archive or the inbox, the highlight on the first chat (or,
    /// back in the inbox, on the archive button it was opened from).
    fn set_archive_open(&mut self, open: bool) {
        self.archive_open = open;
        self.cursor = if open { 0 } else { self.conversations.len() };
        self.cursor = self.cursor.min(self.list_rows().saturating_sub(1));
    }

    /// A chat, listed or archived.
    fn conversation(&self, id: &ConversationId) -> Option<&Conversation> {
        self.conversations.iter().chain(&self.archived).find(|c| c.id == *id)
    }

    /// Desktop's `withPreSendChecks`, as the GUI's composer does it: a send
    /// to someone whose safety number changed since we verified it waits
    /// for a second try, which sends anyway, marking them unverified. True
    /// when the send can go.
    fn safety_numbers_confirmed(&mut self, sending: &str) -> bool {
        let Some(chat) = self.open_conversation() else { return true };
        let stopping = signal_backend::stopping_send(chat, &self.unverified);
        if stopping.is_empty() {
            return true;
        }
        let id = chat.id.clone();
        let confirmed = self.safety_asked.as_ref().is_some_and(|(asked, people, what, at)| {
            *asked == id && *people == stopping && what == sending && at.elapsed() < NOTICE_SHOWN
        });
        if confirmed {
            self.safety_asked = None;
            for sid in stopping {
                self.unverified.remove(&sid);
                self.send(Command::SetVerified { conversation: ConversationId::direct(&sid), verified: false });
            }
            return true;
        }
        let names: Vec<String> = stopping
            .iter()
            .map(|sid| {
                let direct = ConversationId::direct(sid);
                self.conversations
                    .iter()
                    .find(|c| c.id == direct)
                    .map(|c| c.title.clone())
                    .unwrap_or_else(|| sid.get(..8).unwrap_or(sid).to_owned())
            })
            .collect();
        self.say(format!("Safety number changed for {} since you verified it: send again to send anyway", names.join(", ")));
        self.safety_asked = Some((id, stopping, sending.to_owned(), Instant::now()));
        false
    }

    /// Why the open chat takes no messages, when it doesn't: the GUI's
    /// composer gives way to a bar in the same cases (a message request,
    /// blocked, left, ended, not yet a member, admins only, Signal's own
    /// chat).
    pub fn cant_send(&self) -> Option<&'static str> {
        self.chat.as_ref()?;
        // Unchecked is unsent: one that's gone (deleted) takes nothing.
        let Some(chat) = self.open_conversation() else { return Some("This chat is gone") };
        if chat.id.is_signal() {
            return Some("Signal's own chat takes no replies");
        }
        if chat.ended {
            return Some("This group has ended");
        }
        if chat.blocked {
            return Some("You blocked this chat: /unblock to message it");
        }
        if chat.left {
            return Some("You're no longer in this group");
        }
        if chat.kind == ConversationKind::Group {
            match &chat.group_state.membership {
                Membership::Invited { .. } => return Some("You're invited to this group: answer on your phone or in the app"),
                Membership::Requesting { .. } => return Some("Your request to join waits for an admin"),
                Membership::Member => {}
            }
        }
        if !chat.accepted {
            return Some("A message request: /accept to reply, or /block, /report or /deletechat");
        }
        if chat.kind == ConversationKind::Group
            && chat.group_state.announcements_only
            && !self.our_aci.as_ref().is_some_and(|me| chat.admins.contains(me))
        {
            return Some("Only admins can send messages");
        }
        None
    }

    /// Whether someone is looking, as reading chats needs (the GUI's
    /// `window_active`): what the terminal says, or where it doesn't say,
    /// input in the last `AWAY_AFTER`.
    pub fn present(&self) -> bool {
        self.focus_reported.unwrap_or_else(|| self.last_input.elapsed() < AWAY_AFTER)
    }

    /// Whether a call is ringing us.
    pub fn ringing(&self) -> bool {
        self.call.as_ref().is_some_and(|call| call.incoming && call.status == CallStatus::Ringing)
    }

    /// How long until something changes on its own: soon while video
    /// plays, else for clocks and indicators.
    pub fn next_wake(&self) -> Duration {
        let video = self.call_shown
            && self.call.as_ref().is_some_and(|call| call.remote_video || self.call_video || call.participants.iter().any(|p| p.video));
        if video || self.video.active() {
            Duration::from_millis(16)
        } else if self.voice.busy() || self.preview.due() {
            voice::POLL
        } else if self.stories_playing() {
            stories::TICK
        } else if self.conversations_dirty || self.quit_after_call.is_some() {
            RELOAD_EVERY
        } else {
            Duration::from_millis(500)
        }
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Term(event) => self.on_term(event),
            Msg::Backend(event) => self.on_backend(event),
            Msg::BackendGone => {
                tracing::warn!("the backend stopped");
                self.quit = true;
            }
            Msg::Conversations(conversations) => self.on_conversations(conversations),
            Msg::Quit => self.request_quit(),
            Msg::Attached { conversation, file, command, quote } => self.on_attached(conversation, file, command, quote),
            Msg::Messages { conversation, generation, before, messages } => self.on_messages(conversation, generation, before, messages),
            Msg::Message { conversation, generation, id, message } => self.on_message(conversation, generation, id, message),
            Msg::Names { conversation, names } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation) {
                    chat.names.extend(names);
                    chat.changed();
                }
            }
            Msg::Picture(loaded) => self.images.loaded(loaded),
            Msg::Around { conversation, generation, target, messages } => self.on_around(conversation, generation, target, messages),
            Msg::Newer { conversation, generation, after, messages } => self.on_newer(conversation, generation, after, messages),
            Msg::Found { asked, found } => self.on_found(asked, found),
            Msg::Started { conversation, result } => self.on_started(conversation, result),
            Msg::Saved(said) => self.say(said),
            Msg::Pins { conversation, pins } => match pins {
                Ok(pins) => {
                    if let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation) {
                        chat.pins = pins;
                        chat.changed();
                    }
                }
                Err(error) => tracing::warn!(%error, "couldn't read the pinned messages"),
            },
            Msg::Settings { reactions, admin_delete_seen } => {
                self.reactions = reactions;
                self.admin_delete_seen = admin_delete_seen;
            }
            Msg::Voice(msg) => self.on_voice(msg),
            Msg::RecentStickers(recents) => self.on_recent_stickers(recents),
            Msg::Run(then) => then(self),
            Msg::Prefs(changes, prefs) => self.on_prefs(changes, prefs),
            Msg::Notification(found) => self.on_notification(found),
            Msg::OwnProfile(profile) => self.on_own_profile(profile),
        }
    }

    /// The open chat's pinned messages, read again.
    fn load_pins(&mut self) {
        let Some(chat) = &self.chat else { return };
        let (db, id) = (self.backend.db().clone(), chat.id.clone());
        let conversation = id.clone();
        self.query(
            async move { db.pinned_messages(&id).await.map(|pins| pins.iter().map(|m| m.id).collect()).map_err(|error| format!("{error:#}")) },
            move |pins| Msg::Pins { conversation, pins },
        );
    }

    /// The settings the message actions follow, read again: the reaction
    /// bar's six as the GUI shows them (the account's, else Signal's in the
    /// skin tone picked), and the admin delete confirmation's.
    fn load_settings(&mut self) {
        let db = self.backend.db().clone();
        self.query(
            async move {
                let stored: Vec<String> = db
                    .setting(signal_backend::SETTING_PREFERRED_REACTIONS)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|json| serde_json::from_str(&json).ok())
                    .unwrap_or_default();
                let tone = db.setting(signal_emoji::SKIN_TONE_SETTING).await.ok().flatten();
                let tone = signal_emoji::tone_from_setting(tone.as_deref());
                let seen = db.setting(signal_backend::message_actions::SETTING_ADMIN_DELETE_EDUCATION_SEEN).await.ok().flatten();
                (signal_emoji::preferred_reactions(&stored, tone), seen.as_deref() == Some("true"))
            },
            |(reactions, admin_delete_seen)| Msg::Settings { reactions, admin_delete_seen },
        );
    }

    /// What runs between events: reading the list again, typing
    /// indicators running out, what the last draw asked for.
    pub fn tick(&mut self) {
        // After sleep, the connection is checked at once rather than at its
        // next keepalive, as the GUI does on wake (`power::on_wake`).
        let now = std::time::SystemTime::now();
        if now.duration_since(self.last_tick).is_ok_and(|gap| gap >= SLEPT_AFTER) {
            self.send(Command::Resumed);
        }
        self.last_tick = now;
        if let Some(at) = self.quit_after_call
            && (self.call.is_none() || at.elapsed() >= HANG_UP_WAIT)
        {
            self.quit = true;
        }
        if self.conversations_dirty && !self.loading_conversations && self.last_load.is_none_or(|at| at.elapsed() >= RELOAD_EVERY) {
            self.load_conversations();
        }
        self.typing.retain(|_, who| {
            who.retain(|(_, since)| since.elapsed() < TYPING_SHOWN);
            !who.is_empty()
        });
        // A connection that never opens doesn't keep the app closed.
        if self.catching_up.as_ref().is_some_and(|c| c.started.elapsed() >= CATCH_UP_CONNECT_TIMEOUT)
            && matches!(self.connection, None | Some(ConnectionState::Connecting))
        {
            self.end_catch_up();
        }
        if self.notice.as_ref().is_some_and(|(_, at)| at.elapsed() > NOTICE_SHOWN) {
            self.notice = None;
        }
        if std::mem::take(&mut self.want_older) {
            self.load_older();
        }
        if std::mem::take(&mut self.want_newer) {
            self.load_newer();
        }
        if let Some(chat) = &mut self.chat
            && chat.highlight.is_some_and(|(_, at)| at.elapsed() >= FOUND_SHOWN)
        {
            chat.highlight = None;
            chat.changed();
        }
        self.show_group_video();
        self.maybe_mark_read();
        self.voice_tick();
        self.preview_tick();
        self.extras_tick();
        self.profile_tick();
        self.stories_tick();
    }

    fn load_conversations(&mut self) {
        self.conversations_dirty = false;
        self.loading_conversations = true;
        self.last_load = Some(Instant::now());
        let db = self.backend.db().clone();
        self.query(
            async move {
                let conversations = db.conversations().await.map_err(|error| format!("{error:#}"))?;
                let archived = db.archived_conversations().await.map_err(|error| format!("{error:#}"))?;
                Ok((conversations, archived, signal_backend::unverified_people(&db).await))
            },
            Msg::Conversations,
        );
    }

    fn on_conversations(&mut self, conversations: Result<(Vec<Conversation>, Vec<Conversation>, HashSet<String>), String>) {
        self.loading_conversations = false;
        // Not an empty list in its place: the next change reads it again.
        let conversations = match conversations {
            Ok(lists) => lists,
            Err(error) => {
                tracing::warn!(%error, "couldn't read the chats");
                return self.say("Couldn't read the chats");
            }
        };
        let (conversations, archived, unverified) = conversations;
        // The highlight stays on its chat as the list reorders: what it's
        // on is read before either list is replaced.
        let highlighted = self.listed().get(self.cursor).map(|c| c.id.clone());
        let on_button = self.archive_button() && self.cursor == self.conversations.len();
        // The deleted-account chat isn't listed, archived or not: it can't
        // be opened (as the GUI's sidebar's `visible_conversations`).
        let shown = |list: Vec<Conversation>| list.into_iter().filter(|c| !c.id.is_deleted_account()).collect::<Vec<_>>();
        let conversations = shown(conversations);
        self.archived = shown(archived);
        self.unverified = unverified;
        self.titles = conversations.iter().chain(&self.archived).filter_map(|c| Some((c.id.as_direct()?.to_owned(), c.title.clone()))).collect();
        self.conversations = conversations;
        // New messages all read (on another device too): the terminal's
        // status stops announcing them.
        // (The list read in flight is one at a time, started at `last_load`.)
        if let Some(unseen) = &self.notify.unseen
            && !unseen.group_gone
            && self.last_load.is_some_and(|started| started > unseen.at)
            && !unseen.chats.iter().any(|id| self.conversation(id).is_some_and(signal_backend::chat_actions::is_unread))
        {
            self.notify.unseen = None;
        }
        // Everything unarchived (on the phone) while the archive was open.
        if self.archive_open && self.archived.is_empty() {
            self.archive_open = false;
        }
        self.cursor = highlighted
            .and_then(|id| self.listed().iter().position(|c| c.id == id))
            .or(on_button.then_some(self.conversations.len()))
            .unwrap_or(0)
            .min(self.list_rows().saturating_sub(1));
        if let Some(chat) = &mut self.chat {
            // Names may have changed; the unread count is new.
            chat.changed();
        }
        if let Some(id) = self.pending_open.take_if(|id| self.conversations.iter().chain(&self.archived).any(|c| c.id == *id)) {
            self.open_found_chat(id, None);
        }
        self.maybe_mark_read();
    }

    /// Marks the open chat read when it's on screen with its newest
    /// messages showing and the terminal in front: what Desktop marks read
    /// is what's been seen.
    fn maybe_mark_read(&mut self) {
        if self.screen != Screen::Main || !self.present() || self.call_shown || self.waiting() || !self.chat_on_screen() {
            return;
        }
        // The GUI's `mark_read` and `read_open_votes_and_reactions`, and a
        // chat marked unread, which opening clears.
        let state = self.open_conversation().map(|c| (c.unread_count, c.marked_unread, c.unread_poll_votes, c.unread_reactions));
        let unread = state.filter(|&(count, marked, votes, reactions)| count > 0 || marked || votes || reactions);
        let Some(chat) = self.chat.as_mut() else { return };
        let Some(unread) = unread.map(|state| (state, chat.messages.last().map(|m| m.id))) else {
            chat.mark_read_sent = None;
            return;
        };
        // The newest messages on screen, not older ones opened from search.
        if chat.scroll == 0 && chat.at_end && chat.mark_read_sent != Some(unread) && !chat.messages.is_empty() {
            chat.mark_read_sent = Some(unread);
            let conversation = chat.id.clone();
            self.backend.send(Command::MarkRead { conversation });
        }
    }

    /// Opens the chat at `index` in the list (the archive button opens the
    /// archive).
    pub fn open(&mut self, index: usize) {
        if self.archive_button() && index == self.conversations.len() {
            return self.set_archive_open(true);
        }
        let Some(conversation) = self.listed().get(index) else { return };
        let id = conversation.id.clone();
        self.cursor = index;
        self.open_chat(id, None);
    }

    /// Opens a chat, at its newest messages or around `at` (a search
    /// result, highlighted). The same chat opened at a message loads again
    /// around it; opened plainly, it stays as it is.
    fn open_chat(&mut self, id: ConversationId, at: Option<i64>) {
        if let Some(index) = self.listed().iter().position(|c| c.id == id) {
            self.cursor = index;
        }
        let group = self.conversation(&id).filter(|c| c.id.as_group().is_some()).cloned();
        let same = self.chat.as_ref().is_some_and(|chat| chat.id == id);
        if same && at.is_none() {
            return;
        }
        if !same {
            self.stop_typing();
            // An edit isn't a draft: it ends with the chat, as a reply does.
            self.end_edit();
            self.composing = None;
            self.overlay = None;
            if self.focus == Focus::Timeline {
                self.focus = Focus::Composer;
            }
            // The composer's text stays with its chat: Enter sends to the
            // chat it was written for, never the one switched to.
            let mentions = std::mem::take(&mut self.mentions);
            let text = self.take_input();
            if let Some(chat) = &self.chat
                && !text.trim().is_empty()
            {
                self.drafts.insert(chat.id.clone(), (text, mentions));
            }
            if let Some((draft, mentions)) = self.drafts.remove(&id) {
                self.input.set(&draft);
                self.mentions = mentions;
            }
        }
        let mut chat = OpenChat::new(id.clone());
        // The first page is on its way: no other until it's here.
        chat.loading_older = true;
        if same && let Some(open) = &self.chat {
            chat.pins = open.pins.clone();
        }
        let generation = chat.generation;
        let (db, page_of, conversation) = (self.backend.db().clone(), id.clone(), id.clone());
        match at {
            None => self.query(
                async move { db.messages(&page_of, None, PAGE).await.map_err(|error| format!("{error:#}")) },
                move |messages| Msg::Messages { conversation, generation, before: None, messages },
            ),
            Some(target) => {
                chat.at_end = false;
                chat.found = Some(target);
                let half = PAGE / 2;
                self.query(
                    async move { db.messages_around(&page_of, target, half, half).await.map_err(|error| format!("{error:#}")) },
                    move |messages| Msg::Around { conversation, generation, target, messages },
                );
            }
        }
        self.chat = Some(chat);
        self.load_pins();
        if let Some(group) = group {
            let db = self.backend.db().clone();
            let conversation = id.clone();
            let names = async move {
                let people = signal_backend::notice_text::people_to_name(&db, &group).await;
                db.display_names(&people).await.unwrap_or_default()
            };
            self.query(names, move |names| Msg::Names { conversation, names });
        }
    }

    /// The page after the newest loaded, in a chat opened at a search
    /// result.
    fn load_newer(&mut self) {
        let Some(chat) = self.chat.as_mut() else { return };
        if chat.loading_newer || chat.at_end || !chat.first_page_loaded {
            return;
        }
        let Some(after) = chat.messages.last().map(|m| m.id) else { return };
        chat.loading_newer = true;
        let (db, id, generation) = (self.backend.db().clone(), chat.id.clone(), chat.generation);
        let conversation = id.clone();
        self.query(
            async move { db.messages_after(&id, after, PAGE).await.map_err(|error| format!("{error:#}")) },
            move |messages| Msg::Newer { conversation, generation, after, messages },
        );
    }

    fn on_newer(&mut self, conversation: ConversationId, generation: u64, after: i64, messages: Result<Vec<Message>, String>) {
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation && chat.generation == generation) else { return };
        chat.loading_newer = false;
        let mut newer = match messages {
            Ok(messages) => messages,
            Err(error) => {
                tracing::warn!(%error, "couldn't read messages");
                return self.say("Couldn't read this chat's messages");
            }
        };
        let full = newer.len() as u32 >= PAGE;
        chat.drop_removed(&mut newer);
        // Read after its newest message's place: gone since, the page is
        // empty without being the end, so it's asked again from the new
        // newest.
        if newer.is_empty() && full {
            return;
        }
        if newer.is_empty() && !chat.messages.iter().any(|m| m.id == after) {
            chat.changed();
            return;
        }
        newer.retain(|m| !chat.messages.iter().any(|n| n.id == m.id));
        chat.rows_before_newer = chat.laid.as_ref().map(|(_, _, laid)| laid.rows.len());
        chat.messages.append(&mut newer);
        chat.at_end = !full;
        chat.changed();
        self.maybe_mark_read();
    }

    fn on_around(&mut self, conversation: ConversationId, generation: u64, target: i64, messages: Result<Vec<Message>, String>) {
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation && chat.generation == generation) else { return };
        chat.loading_older = false;
        let messages = match messages {
            Ok(messages) => messages,
            Err(error) => {
                tracing::warn!(%error, "couldn't read messages");
                chat.found = None;
                self.say("Couldn't read this chat's messages");
                return self.to_latest();
            }
        };
        let half = (PAGE / 2) as usize;
        // Deleted since it was found: the chat as it opens plainly.
        let Some(ix) = messages.iter().position(|m| m.id == target) else {
            chat.found = None;
            self.say("That message is gone");
            return self.to_latest();
        };
        chat.at_start = ix < half;
        chat.at_end = messages.len() - ix - 1 < half;
        let mut messages = messages;
        chat.drop_removed(&mut messages);
        chat.messages = messages;
        chat.first_page_loaded = true;
        chat.highlight = Some((target, Instant::now()));
        chat.changed();
        self.maybe_mark_read();
    }

    /// Back to the open chat's newest messages: they're loaded again when
    /// it was showing older ones, from search.
    fn to_latest(&mut self) {
        let Some(chat) = self.chat.as_mut() else { return };
        chat.scroll = 0;
        if chat.at_end && chat.first_page_loaded {
            return;
        }
        let names = std::mem::take(&mut chat.names);
        let pins = std::mem::take(&mut chat.pins);
        let id = chat.id.clone();
        let mut chat = OpenChat::new(id.clone());
        chat.names = names;
        chat.pins = pins;
        chat.loading_older = true;
        let generation = chat.generation;
        self.chat = Some(chat);
        let (db, conversation) = (self.backend.db().clone(), id.clone());
        self.query(
            async move { db.messages(&id, None, PAGE).await.map_err(|error| format!("{error:#}")) },
            move |messages| Msg::Messages { conversation, generation, before: None, messages },
        );
    }

    fn load_older(&mut self) {
        let Some(chat) = self.chat.as_mut() else { return };
        if chat.loading_older || chat.at_start {
            return;
        }
        // With none loaded (the first page failed), the first page again.
        let oldest = chat.messages.first().map(|m| m.id);
        chat.loading_older = true;
        let (db, id, generation) = (self.backend.db().clone(), chat.id.clone(), chat.generation);
        let conversation = id.clone();
        self.query(
            async move { db.messages(&id, oldest, PAGE).await.map_err(|error| format!("{error:#}")) },
            move |messages| Msg::Messages { conversation, generation, before: oldest, messages },
        );
    }

    fn on_messages(&mut self, conversation: ConversationId, generation: u64, before: Option<i64>, messages: Result<Vec<Message>, String>) {
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation && chat.generation == generation) else { return };
        chat.loading_older = false;
        // Not "no more messages": nothing changes, and the next draw that
        // wants them asks again.
        let messages = match messages {
            Ok(messages) => messages,
            Err(error) => {
                tracing::warn!(%error, "couldn't read messages");
                return self.say("Couldn't read this chat's messages");
            }
        };
        let full = messages.len() as u32 >= PAGE;
        match before {
            None => {
                // Merged with what changed while the page was read: a
                // message reloaded meanwhile is newer than the page's copy,
                // and one removed meanwhile stays removed.
                let mut page = messages;
                chat.drop_removed(&mut page);
                let key = |m: &Message| (m.sent_at, m.id);
                let oldest = page.first().map(key);
                for message in std::mem::take(&mut chat.messages) {
                    match page.iter_mut().find(|m| m.id == message.id) {
                        Some(slot) => *slot = message,
                        None if !full || oldest.is_none_or(|oldest| key(&message) > oldest) => page.push(message),
                        None => {}
                    }
                }
                page.sort_by_key(key);
                chat.messages = page;
                chat.first_page_loaded = true;
                if std::mem::take(&mut chat.select_newest) {
                    chat.selected = chat.messages.last().map(|m| m.id);
                    chat.reveal = true;
                }
            }
            Some(before) => {
                // Read before by its oldest message's place: gone since (it
                // disappeared, or was deleted), the page is empty without
                // being the start, so it's asked again from the new oldest.
                let mut older = messages;
                chat.drop_removed(&mut older);
                if older.is_empty() && !chat.messages.iter().any(|m| m.id == before) {
                    chat.changed();
                    return;
                }
                older.retain(|m| !chat.messages.iter().any(|n| n.id == m.id));
                older.append(&mut chat.messages);
                chat.messages = older;
            }
        }
        chat.at_start = !full;
        chat.changed();
        self.maybe_mark_read();
    }

    fn reload_message(&mut self, conversation: ConversationId, id: i64) {
        let Some(generation) = self.chat.as_ref().filter(|chat| chat.id == conversation).map(|chat| chat.generation) else { return };
        let db = self.backend.db().clone();
        self.query(async move { db.message(id).await.map_err(|error| format!("{error:#}")) }, move |message| Msg::Message { conversation, generation, id, message });
    }

    fn on_message(&mut self, conversation: ConversationId, generation: u64, id: i64, message: Result<Option<Message>, String>) {
        // Not a deletion: the next change reads it again.
        let message = match message {
            Ok(message) => message,
            Err(error) => return tracing::warn!(id, error, "reading a changed message"),
        };
        let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == conversation && chat.generation == generation) else { return };
        match message.filter(|m| m.conversation_id == conversation) {
            Some(message) => {
                if let Some(slot) = chat.messages.iter_mut().find(|m| m.id == id) {
                    *slot = message;
                } else {
                    // One older than what's loaded stays out: it's loaded
                    // with its page.
                    let key = |m: &Message| (m.sent_at, m.id);
                    let older_than_loaded = !chat.at_start && chat.messages.first().is_some_and(|first| key(&message) < key(first));
                    // And one newer, while the newest aren't loaded (opened
                    // at a search result): it comes with a newer page.
                    let newer_than_loaded = !chat.at_end && chat.messages.last().is_some_and(|last| key(&message) > key(last));
                    // What quotes it can be loaded when it isn't.
                    let quoted = signal_backend::message_actions::original_came(&mut chat.messages, &message);
                    if older_than_loaded || newer_than_loaded {
                        if quoted {
                            chat.changed();
                        }
                        return;
                    }
                    let at = chat.messages.partition_point(|m| key(m) < key(&message));
                    chat.messages.insert(at, message);
                }
            }
            None => {
                // A selected message gone: the one after it, else the one
                // before, is selected instead.
                if chat.selected == Some(id)
                    && let Some(at) = chat.messages.iter().position(|m| m.id == id)
                {
                    let next = chat.messages.get(at + 1).or_else(|| at.checked_sub(1).and_then(|at| chat.messages.get(at)));
                    chat.selected = next.map(|m| m.id);
                    chat.reveal = true;
                }
                if self.overlay.as_ref().is_some_and(|overlay| overlay.message_id() == id) {
                    self.overlay = None;
                }
                chat.messages.retain(|m| m.id != id);
                // A page still on its way may hold it.
                if !chat.first_page_loaded || chat.loading_older || chat.loading_newer {
                    chat.removed_while_loading.insert(id);
                }
            }
        }
        chat.changed();
    }

    fn on_backend(&mut self, event: Event) {
        match event {
            Event::NeedsLinking => {
                self.screen = Screen::Link { url: None, error: None };
                self.send(Command::Link);
            }
            Event::LinkUrl(url) => self.screen = Screen::Link { url: Some(url.to_string()), error: None },
            Event::LinkFailed(error) => self.screen = Screen::Link { url: None, error: Some(error) },
            Event::Ready { aci, phone } => {
                self.our_aci = Some(aci);
                self.our_phone = phone;
                self.screen = Screen::Main;
                self.conversations_dirty = true;
                self.catching_up = Some(CatchUp::new());
                self.load_settings();
                self.load_prefs();
                // For the Later tab's badge.
                self.reload_saved();
            }
            Event::Unlinked => {
                self.chat = None;
                self.composing = None;
                self.overlay = None;
                self.sticker_picker = None;
                self.stories = None;
                self.voice = voice::Voice::default();
                self.panel = None;
                self.take_input();
                self.drafts.clear();
                self.conversations.clear();
                self.archived.clear();
                self.archive_open = false;
                // A call ends with the account: no `Call(None)` follows.
                self.call = None;
                self.call_shown = false;
                self.group_video.clear();
                self.typing.clear();
                self.history = None;
                self.catching_up = None;
                self.notify.clear();
                self.settings = None;
                self.profile_view = None;
                self.later = None;
                self.saved.forget();
                self.screen = Screen::Link { url: None, error: Some("This device was unlinked.".into()) };
                self.send(Command::Link);
            }
            Event::Connection(state) => {
                // The GUI shows the app once the queue is drained, or when
                // it can't connect at all.
                if matches!(state, ConnectionState::Online | ConnectionState::Offline) {
                    self.end_catch_up();
                }
                self.connection = Some(state);
            }
            Event::CatchingUp { first, latest } => {
                if let Some(catch_up) = &mut self.catching_up {
                    catch_up.first = Some(first);
                    catch_up.latest = Some(latest);
                }
            }
            Event::History(progress) => self.on_history(progress),
            Event::ConversationsChanged | Event::ContactsSynced | Event::ChatFoldersChanged => self.conversations_dirty = true,
            Event::ConversationRemoved(id) => {
                self.saved_changed(None, &id);
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    // Before it's closed, which `stop_typing` needs to say where.
                    self.stop_typing();
                    self.chat = None;
                    self.overlay = None;
                    self.take_input();
                    if self.focus == Focus::Timeline {
                        self.focus = Focus::Chats;
                    }
                }
                self.composing.take_if(|(chat, _)| *chat == id);
                self.drafts.remove(&id);
                self.drop_recording_in(&id);
                if self.poll_form.as_ref().is_some_and(|(chat, _)| *chat == id) {
                    self.poll_form = None;
                }
                self.conversations_dirty = true;
            }
            Event::ConversationCleared(id) => {
                self.saved_changed(None, &id);
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    // Its draft stays: opened again below. The messages a
                    // reply or an edit was for are gone.
                    self.stop_typing();
                    self.end_edit();
                    self.composing = None;
                    self.overlay = None;
                    let mentions = std::mem::take(&mut self.mentions);
                    let text = self.take_input();
                    if !text.trim().is_empty() {
                        self.drafts.insert(id.clone(), (text, mentions));
                    }
                    self.chat = None;
                    if let Some(index) = self.listed().iter().position(|c| c.id == id) {
                        self.open(index);
                    }
                }
            }
            // Edited, or deleted (which takes it off the list).
            Event::MessageChanged { conversation, message_id } => {
                self.saved_changed(Some(message_id), &conversation);
                self.reload_message(conversation, message_id);
            }
            Event::MessageRemoved { conversation, message_id } => {
                self.saved_changed(Some(message_id), &conversation);
                let generation = self.chat.as_ref().map_or(0, |chat| chat.generation);
                let pinned = self.chat.as_ref().is_some_and(|chat| chat.id == conversation && chat.pins.contains(&message_id));
                self.on_message(conversation, generation, message_id, Ok(None));
                if pinned {
                    self.load_pins();
                }
            }
            Event::PinsChanged(conversation) => {
                if self.chat.as_ref().is_some_and(|chat| chat.id == conversation) {
                    self.load_pins();
                }
            }
            Event::AuthorNamesChanged(names) => {
                if let Some(chat) = &mut self.chat {
                    for message in &mut chat.messages {
                        if let Some((_, name)) = names.iter().find(|(sid, _)| message.author.as_ref() == Some(sid)) {
                            message.author_name = Some(name.clone());
                        }
                    }
                    chat.names.extend(names);
                    chat.changed();
                }
            }
            Event::Typing { conversation, author, started } => {
                let who = self.typing.entry(conversation).or_default();
                who.retain(|(sid, _)| *sid != author);
                if started {
                    who.push((author, Instant::now()));
                }
            }
            Event::Incoming { conversation, message_id, mentions_me, replies_to_me } => {
                self.on_incoming(conversation, message_id, signal_backend::notifications::Mentions { mentions_me, replies_to_me })
            }
            Event::GroupGone { conversation, message_id } => self.on_group_gone(conversation, message_id),
            Event::AccountSettingsChanged => self.load_prefs(),
            event @ (Event::OwnProfileChanged
            | Event::ProfileSaved(_)
            | Event::UsernameReserved { .. }
            | Event::UsernameSaved(_)
            | Event::UsernameLinkReset(_)) => self.on_profile_event(event),
            Event::Call(update) => self.on_call(update),
            Event::CallMuted { target: None, .. } => {
                self.call_audio = false;
                self.say("You were muted");
            }
            Event::CameraFailed(why) => {
                self.call_video = false;
                self.say(format!("Camera: {why}"));
            }
            event @ (Event::RecipientFound { .. } | Event::MessageRequestAnswered { .. }) => self.on_chat_action_event(event),
            Event::Stickers(packs) => self.on_sticker_packs(Some(packs), None),
            Event::FavoriteStickers(favorites) => self.on_sticker_packs(None, Some(favorites)),
            Event::LinkPreview { url, preview } => self.on_link_preview(url, preview),
            Event::StoriesChanged => self.on_story_event(false),
            Event::StorySettingsChanged => self.on_story_event(true),
            event @ (Event::GroupPeek { .. }
            | Event::CallLinksChanged
            | Event::CallLinkCreated(_)
            | Event::CallLinkOpened(_)
            | Event::CallLinkRefused { .. }
            | Event::CallDevices(_)
            | Event::SafetyNumber { .. }
            | Event::GroupLinkPreview(_)
            | Event::GroupOpened { .. }
            | Event::GroupLinkFailed { .. }) => self.on_extra_event(event),
            Event::Error(error) => self.say(error),
            Event::BackfillFailed(failure) => {
                self.say(format!("{}. {}", signal_backend::BackfillFailure::TITLE, failure.text()));
            }
            Event::CaptchaRequired => self.say("Signal wants a captcha: send from the Vernam app or your phone to finish it"),
            _ => {}
        }
    }

    fn on_call(&mut self, update: Option<CallUpdate>) {
        let ringing = update.as_ref().is_some_and(|call| call.incoming && call.status == CallStatus::Ringing);
        let was = self.call.take();
        match &update {
            None => {
                self.call_audio = true;
                self.call_video = false;
                self.call_shown = false;
                self.group_video.clear();
                if was.is_some() {
                    self.say("Call ended");
                }
            }
            // Ours, or answered: on screen.
            Some(_) if !ringing && was.as_ref().is_none_or(|was| was.incoming && was.status == CallStatus::Ringing) => self.call_shown = true,
            Some(_) => {}
        }
        if ringing && !was.as_ref().is_some_and(|was| was.incoming && was.status == CallStatus::Ringing) {
            self.bell = true;
        }
        self.call = update;
    }

    /// A group call's video: who to receive it from, as the GUI's call
    /// view asks once it knows what it shows.
    fn show_group_video(&mut self) {
        let Some(call) = self.call.as_ref().filter(|call| call.group && self.call_shown) else { return };
        // The tiles drawn, and only those.
        let visible: Vec<u32> = group_tiles(call).into_iter().filter(|p| p.video).map(|p| p.demux_id).collect();
        if visible != self.group_video {
            let main = call.participants.iter().find(|p| p.presenting).or(call.participants.first()).map(|p| p.demux_id);
            self.group_video = visible.clone();
            self.send(Command::ShowGroupVideo { visible, main });
        }
    }

    fn update_typing(&mut self) {
        let can_send = self.cant_send().is_none();
        let Some(chat) = &self.chat else { return };
        if !can_send || self.input.text().trim().is_empty() || self.input.text().starts_with('/') {
            self.stop_typing();
        } else if self.typing_sent.is_none_or(|at| at.elapsed() > TYPING_REFRESH) {
            self.backend.send(Command::Typing { conversation: chat.id.clone(), started: true });
            self.typing_sent = Some(Instant::now());
        }
    }

    fn stop_typing(&mut self) {
        if self.typing_sent.take().is_some()
            && let Some(chat) = &self.chat
        {
            self.backend.send(Command::Typing { conversation: chat.id.clone(), started: false });
        }
    }

    fn on_term(&mut self, event: TermEvent) {
        let input = matches!(event, TermEvent::Key(_) | TermEvent::Mouse(_) | TermEvent::Paste(_));
        if input {
            self.last_input = Instant::now();
        }
        // Seen: the terminal's status stops saying so. Not for the pointer
        // only passing over the terminal (mouse capture reports motion).
        let acted = match &event {
            TermEvent::Key(_) | TermEvent::Paste(_) => true,
            TermEvent::Mouse(mouse) => !matches!(mouse.kind, MouseEventKind::Moved),
            _ => false,
        };
        if acted {
            self.notify.unseen = None;
        }
        self.on_term_event(event);
        // Back after a while away: what came meanwhile is read now.
        if input {
            self.maybe_mark_read();
        }
    }

    fn on_term_event(&mut self, event: TermEvent) {
        match event {
            TermEvent::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            TermEvent::Paste(_) if self.waiting() => {}
            TermEvent::Paste(text) if self.poll_form.is_some() && !self.call_shown => {
                if let Some((_, form)) = self.poll_form.as_mut()
                    && let Some(field) = form.field()
                {
                    field.insert(&text.replace(['\r', '\n'], " "));
                    form.changed();
                }
            }
            TermEvent::Paste(_) if self.settings.is_some() && !self.call_shown => {}
            TermEvent::Paste(text) if self.profile_view.is_some() && !self.call_shown => self.paste_into_profile(&text),
            TermEvent::Paste(text) if self.stories.is_some() && !self.call_shown => {
                self.paste_into_stories(&text);
            }
            // Boxes without a text field take none, rather than it going
            // into the composer hidden behind them.
            TermEvent::Paste(_) if (self.panel.is_some() || self.sticker_picker.is_some()) && !self.call_shown => {}
            // Into "Forward To"'s search; the other boxes take no text.
            TermEvent::Paste(text) if self.overlay.is_some() && !self.call_shown => {
                if let Some(Overlay::Forward { search, .. }) = self.overlay.as_mut() {
                    search.input.insert(&text.replace(['\r', '\n'], " "));
                    search.cursor = 0;
                }
            }
            TermEvent::Paste(text) => {
                if self.screen == Screen::Main && self.focus == Focus::Chats && !self.call_shown && let Some(search) = self.search.as_mut() {
                    // Into the search, on one line.
                    search.input.insert(&text.replace(['\r', '\n'], " "));
                    search.cursor = 0;
                    self.run_search();
                } else if self.screen == Screen::Main && self.chat.is_some() && !self.call_shown {
                    self.set_focus(Focus::Composer);
                    self.input.insert(&text);
                    self.refresh_typeahead();
                    self.update_typing();
                }
            }
            TermEvent::FocusGained => {
                self.focus_reported = Some(true);
                // As the GUI does when its window comes to the front.
                self.send(Command::RefreshRemoteConfig);
                self.maybe_mark_read();
            }
            TermEvent::FocusLost => self.focus_reported = Some(false),
            TermEvent::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => self.click(mouse.column, mouse.row),
            TermEvent::Mouse(_)
                if self.waiting()
                    || self.poll_form.is_some()
                    || self.overlay.is_some()
                    || self.settings.is_some()
                    || self.profile_view.is_some()
                    || !self.chat_on_screen() => {}
            TermEvent::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll_by(WHEEL_ROWS as isize),
                MouseEventKind::ScrollDown => self.scroll_by(-(WHEEL_ROWS as isize)),
                _ => {}
            },
            _ => {}
        }
    }

    /// Rows a page scrolls: the timeline's, less two to keep for context.
    fn page(&self) -> isize {
        isize::try_from(self.timeline_rows.saturating_sub(2).max(1)).unwrap_or(1)
    }

    fn scroll_by(&mut self, rows: isize) {
        if let Some(chat) = &mut self.chat {
            chat.scroll = chat.scroll.saturating_add_signed(rows);
        }
        self.maybe_mark_read();
    }

    /// The rail's tab shown: the box it opens, else the chats.
    pub fn rail_tab(&self) -> RailTab {
        if self.settings.is_some() {
            RailTab::Settings
        } else if self.stories.is_some() {
            RailTab::Stories
        } else if self.calls_open() {
            RailTab::Calls
        } else if self.later.is_some() {
            RailTab::Later
        } else {
            RailTab::Chats
        }
    }

    /// Whether the open chat is drawn: not with Calls or Stories in its
    /// place, as the GUI's tabs hide it (Settings is a box over it).
    pub fn chat_on_screen(&self) -> bool {
        matches!(self.rail_tab(), RailTab::Chats | RailTab::Later | RailTab::Settings)
    }

    /// The call history is open, in the chat list's place.
    pub fn calls_open(&self) -> bool {
        matches!(self.panel, Some(crate::panel::Panel { kind: crate::panel::Kind::Calls { .. }, .. }))
    }

    /// Moves the keyboard to the rail, where it's drawn.
    fn focus_rail(&mut self) {
        if !self.rail_hits.is_empty() && self.rail_free() {
            self.set_focus(Focus::Rail);
        }
    }

    /// A key on the rail: ↑↓ show the tab above or below, → (or Enter, or
    /// Esc) goes to its list.
    fn on_rail_key(&mut self, key: KeyEvent) {
        let at = RailTab::ALL.iter().position(|tab| *tab == self.rail_tab()).unwrap_or(0);
        let to = match key.code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => (at + 1).min(RailTab::ALL.len() - 1),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => RailTab::ALL.len() - 1,
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter | KeyCode::Esc => return self.set_focus(Focus::Chats),
            KeyCode::Char('?') => {
                self.help = true;
                return;
            }
            KeyCode::Char('q') => return self.request_quit(),
            _ => return,
        };
        self.show_tab(RailTab::ALL[to]);
        self.focus = Focus::Rail;
    }

    /// Whether the rail can switch tabs: not under a dialog (a menu, the
    /// poll form, a group's settings, a story open or being made), as the
    /// GUI's dialogs cover its rail, nor while a question waits for Enter.
    pub fn rail_free(&self) -> bool {
        // A question counts while it shows; after, the next key drops it.
        let calls_only = match &self.panel {
            None => true,
            Some(panel) => {
                matches!(panel.kind, crate::panel::Kind::Calls { .. }) && panel.asked.as_ref().is_none_or(|(.., at)| at.elapsed() >= NOTICE_SHOWN)
            }
        };
        self.screen == Screen::Main
            && !self.waiting()
            && !self.call_shown
            && !self.help
            && !self.ringing()
            && self.overlay.is_none()
            && self.poll_form.is_none()
            && self.sticker_picker.is_none()
            && self.profile_view.is_none()
            && calls_only
            && self.stories.as_ref().is_none_or(|s| s.viewer.is_none() && s.creator.is_none())
            && self.settings.as_ref().is_none_or(|s| s.asked.as_ref().is_none_or(|(.., at)| at.elapsed() >= NOTICE_SHOWN))
    }

    /// A click: on the rail, its tab.
    fn click(&mut self, column: u16, row: u16) {
        let at = ratatui::layout::Position { x: column, y: row };
        let Some(&(_, tab)) = self.rail_hits.iter().find(|(area, _)| area.contains(at)) else { return };
        if self.rail_free() {
            self.show_tab(tab);
        }
    }

    /// Shows a tab of the rail, closing the one shown.
    pub fn show_tab(&mut self, tab: RailTab) {
        if self.rail_tab() == tab {
            return;
        }
        // Under another tab too (a call link made, then Stories shown).
        if self.calls_open() {
            self.panel = None;
        }
        self.stories = None;
        self.settings = None;
        self.later = None;
        // The chat list's search goes with the list.
        self.search = None;
        match tab {
            RailTab::Chats => self.set_focus(Focus::Chats),
            RailTab::Calls => {
                self.open_calls(None);
            }
            RailTab::Stories => self.open_stories(),
            RailTab::Later => self.open_later(),
            RailTab::Settings => self.open_settings(),
        }
        // The list has the keys, not the chat behind.
        if tab != RailTab::Chats && self.focus != Focus::Rail {
            self.set_focus(Focus::Chats);
        }
    }

    /// Whether a bare letter answers a ringing call (else only with Ctrl):
    /// not where letters are typed or are actions of their own (the
    /// composer, every box, the timeline's message actions, the Later
    /// list's).
    pub fn bare_keys_answer(&self) -> bool {
        !matches!(self.focus, Focus::Composer | Focus::Timeline) && !self.box_open() && !(self.later.is_some() && self.focus == Focus::Chats)
    }

    /// A box over the chat, or the chat list's search, has the keys.
    fn box_open(&self) -> bool {
        (self.focus == Focus::Chats && self.search.is_some())
            || self.overlay.is_some()
            || self.poll_form.is_some()
            || self.sticker_picker.is_some()
            || self.panel.is_some()
            || self.settings.is_some()
            || self.profile_view.is_some()
            || self.stories.is_some()
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Anywhere.
        match key.code {
            KeyCode::Char('q') if ctrl => return self.request_quit(),
            // In a box, Ctrl-C cancels as Esc does there, rather than
            // clearing the draft hidden behind it or quitting.
            KeyCode::Char('c') if ctrl && self.screen == Screen::Main && !self.call_shown && self.box_open() => {
                return self.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            }
            KeyCode::Char('c') if ctrl => {
                if self.input.is_empty() {
                    self.request_quit();
                } else {
                    self.take_input();
                    self.stop_typing();
                }
                return;
            }
            KeyCode::F(1) => {
                self.help = !self.help;
                return;
            }
            _ => {}
        }
        if self.help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter) {
                self.help = false;
            }
            return;
        }
        if self.ringing() {
            // With Ctrl anywhere; bare letters only outside the composer and
            // every box (several take typing: the forward search, a story
            // reply, the profile's fields, the chat list's search), so
            // typing "and" as the call comes in doesn't answer it. Other
            // keys go on to the composer or the box.
            let bare = !ctrl && !alt && self.bare_keys_answer();
            match key.code {
                KeyCode::Char('a') if ctrl || bare => return self.accept_call(false),
                KeyCode::Char('v') if ctrl || bare => return self.accept_call(true),
                KeyCode::Char('d') if ctrl || bare => return self.send(Command::DeclineCall),
                KeyCode::Esc if bare => return self.send(Command::DeclineCall),
                _ if bare => return,
                _ => {}
            }
        }
        if self.call.is_some() && self.call_shown {
            match key.code {
                KeyCode::Char('m') => self.toggle_audio(),
                KeyCode::Char('v') | KeyCode::Char('c') => self.toggle_video(),
                KeyCode::Char('h') | KeyCode::Char('x') => self.send(Command::HangUp),
                KeyCode::Esc | KeyCode::Tab => self.call_shown = false,
                _ => {}
            }
            return;
        }
        if let Screen::Link { url, error } = &self.screen {
            match key.code {
                KeyCode::Char('r') if url.is_none() && error.is_some() => {
                    self.screen = Screen::Link { url: None, error: None };
                    self.send(Command::Link);
                }
                KeyCode::Char('q') | KeyCode::Esc => self.request_quit(),
                _ => {}
            }
            return;
        }
        if self.screen != Screen::Main {
            return;
        }
        if self.poll_form.is_some() && !self.call_shown {
            return self.on_poll_key(key);
        }
        if self.waiting() {
            let progress = self.syncing_history();
            // Calls still show through it (the GUI's do too).
            match key.code {
                KeyCode::F(2) if self.call.is_some() => self.call_shown = true,
                // Skipping mid-import would leave a partial history.
                KeyCode::Char('s') if matches!(progress, Some(HistoryProgress::Waiting | HistoryProgress::Downloading { .. })) => {
                    self.send(Command::SkipHistory);
                }
                _ => {}
            }
            return;
        }
        if self.focus == Focus::Rail {
            if self.rail_free() && !self.rail_hits.is_empty() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
                return self.on_rail_key(key);
            }
            // Covered (a dialog opened over it) or gone (too narrow): the
            // tab's list has the keys.
            if self.focus == Focus::Rail {
                self.set_focus(Focus::Chats);
            }
        }
        if self.settings.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_settings_key(key);
        }
        if self.profile_view.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_profile_key(key);
        }
        if self.stories.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_stories_key(key);
        }
        // The box stays for after the call.
        if self.panel.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_panel_key(key);
        }
        if self.overlay.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_overlay_key(key);
        }
        if self.sticker_picker.is_some() && !(key.code == KeyCode::F(2) && self.call.is_some()) {
            return self.on_sticker_key(key);
        }
        match key.code {
            KeyCode::F(2) if self.call.is_some() => {
                self.call_shown = true;
                return;
            }
            KeyCode::Char('n') if ctrl => return self.step_chat(1),
            KeyCode::Char('p') if ctrl => return self.step_chat(-1),
            KeyCode::Down if alt => return self.step_chat(1),
            KeyCode::Up if alt => return self.step_chat(-1),
            // With a message selected, the selection moves a page instead.
            KeyCode::PageUp if self.focus != Focus::Timeline => return self.scroll_by(self.page()),
            KeyCode::PageDown if self.focus != Focus::Timeline => return self.scroll_by(-self.page()),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => return self.scroll_by(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => return self.scroll_by(-1),
            KeyCode::Tab if self.focus == Focus::Composer && self.typeahead.is_some() => return self.accept_typeahead(),
            KeyCode::Tab | KeyCode::BackTab => {
                let focus = match self.focus {
                    Focus::Chats if self.chat.is_some() => Focus::Composer,
                    _ => Focus::Chats,
                };
                return self.set_focus(focus);
            }
            _ => {}
        }
        match self.focus {
            Focus::Chats if self.later.is_some() => self.on_later_key(key),
            Focus::Chats | Focus::Rail => self.on_list_key(key),
            Focus::Composer => self.on_composer_key(key),
            Focus::Timeline => self.on_timeline_key(key),
        }
    }

    /// Moves the keyboard; leaving the timeline drops its selection.
    fn set_focus(&mut self, focus: Focus) {
        if focus != Focus::Timeline
            && let Some(chat) = self.chat.as_mut()
            && chat.selected.take().is_some()
        {
            chat.changed();
        }
        self.focus = focus;
    }

    fn request_quit(&mut self) {
        self.stop_typing();
        if self.call.is_some() {
            // Stopping the backend at once would cancel the hang-up, leaving
            // the other side in the call until it times out: the GUI waits
            // for it too (`main_window::quit`).
            if self.quit_after_call.is_none() {
                self.send(Command::HangUp);
                self.quit_after_call = Some(Instant::now());
            }
            return;
        }
        self.quit = true;
    }

    fn step_chat(&mut self, by: isize) {
        if self.listed().is_empty() {
            return;
        }
        let current = self
            .chat
            .as_ref()
            .and_then(|chat| self.listed().iter().position(|c| c.id == chat.id))
            .unwrap_or(self.cursor);
        // Chats only, never onto the archive button.
        let next = current.saturating_add_signed(by).min(self.listed().len() - 1);
        self.open(next);
    }

    fn on_list_key(&mut self, key: KeyEvent) {
        if self.search.is_some() {
            return self.on_search_key(key);
        }
        let last = self.list_rows().saturating_sub(1);
        match key.code {
            KeyCode::Char('/') => self.search = Some(Search::default()),
            // Back from the archive, as its back button.
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') if self.archive_open => self.set_archive_open(false),
            KeyCode::Left | KeyCode::Char('h') => self.focus_rail(),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = last,
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                let button = self.archive_button() && self.cursor == self.conversations.len();
                self.open(self.cursor);
                if self.chat.is_some() && !button {
                    self.focus = Focus::Composer;
                }
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('q') => self.request_quit(),
            _ => {}
        }
    }

    /// Keys while searching: typing goes to the query, the arrows move
    /// through what it found.
    fn on_search_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some(search) = self.search.as_mut() else { return };
        let before = search.input.text().to_owned();
        match key.code {
            KeyCode::Esc => {
                self.search = None;
                return;
            }
            // Backspace with nothing left to delete ends it, too.
            KeyCode::Backspace if search.input.is_empty() => {
                self.search = None;
                return;
            }
            KeyCode::Up => search.cursor = search.cursor.saturating_sub(1),
            KeyCode::Down => search.cursor += 1,
            KeyCode::Enter => return self.open_found(),
            KeyCode::Backspace if alt || ctrl => search.input.delete_word_back(),
            KeyCode::Backspace => search.input.backspace(),
            KeyCode::Delete => search.input.delete(),
            KeyCode::Char('w') if ctrl => search.input.delete_word_back(),
            KeyCode::Char('u') if ctrl => search.input.delete_to_start(),
            KeyCode::Char('a') if ctrl => search.input.home(),
            KeyCode::Char('e') if ctrl => search.input.end(),
            KeyCode::Left => search.input.left(),
            KeyCode::Right => search.input.right(),
            KeyCode::Home => search.input.home(),
            KeyCode::End => search.input.end(),
            KeyCode::Char(c) if !ctrl && !alt => {
                let mut buf = [0; 4];
                search.input.insert(c.encode_utf8(&mut buf));
            }
            _ => {}
        }
        if search.input.text() != before {
            search.cursor = 0;
            self.run_search();
        }
        let rows = self.search.as_ref().map_or(0, |search| search.results(self.listed()).len());
        if let Some(search) = self.search.as_mut() {
            search.cursor = search.cursor.min(rows.saturating_sub(1));
        }
    }

    /// Searches messages and contacts for the query, as the GUI's sidebar
    /// does; a query too short clears them.
    fn run_search(&mut self) {
        let Some(search) = self.search.as_mut() else { return };
        search.asked += 1;
        let query = search.query();
        if query.chars().count() < search::SEARCH_FROM {
            search.hits.clear();
            search.contacts.clear();
            return;
        }
        let asked = search.asked;
        let db = self.backend.db().clone();
        self.query(
            async move {
                let hits = db.search_messages(&query, search::MESSAGE_HITS).await.map_err(|error| format!("{error:#}"))?;
                let contacts = db.search_directory(&query, search::CONTACT_HITS).await.map_err(|error| format!("{error:#}"))?;
                Ok((hits, contacts))
            },
            move |found| Msg::Found { asked, found },
        );
    }

    fn on_found(&mut self, asked: u64, found: Result<(Vec<SearchHit>, Vec<DirectoryEntry>), String>) {
        let Some(search) = self.search.as_mut().filter(|search| search.asked == asked) else { return };
        match found {
            Ok((hits, contacts)) => {
                search.hits = hits;
                // In the archive, chats only, as the GUI's sidebar.
                search.contacts = if self.archive_open { Vec::new() } else { contacts };
            }
            Err(error) => {
                tracing::warn!(%error, "search failed");
                search.hits.clear();
                search.contacts.clear();
                return self.say("Couldn't search");
            }
        }
        let rows = search.results(if self.archive_open { &self.archived } else { &self.conversations }).len();
        search.cursor = search.cursor.min(rows.saturating_sub(1));
    }

    /// Enter on a search result: a chat opens, a message opens its chat
    /// there, and a contact or group without a chat gets one (the GUI's
    /// `start_conversation`).
    fn open_found(&mut self) {
        let Some(search) = self.search.as_ref() else { return };
        let found = search.results(self.listed()).into_iter().nth(search.cursor);
        let (id, at) = match found {
            None => return,
            Some(Found::Chat(chat)) => (chat.id.clone(), None),
            Some(Found::Message(hit)) => (hit.conversation_id.clone(), Some(hit.message_id)),
            Some(Found::Contact(entry)) => {
                let entry = entry.clone();
                // As the GUI's, starting a chat ends the search.
                self.search = None;
                return self.start_conversation(entry);
            }
        };
        self.open_found_chat(id, at);
    }

    /// Opens the chat with a contact or group, making it first when there's
    /// none (the GUI's `start_conversation`).
    fn start_conversation(&mut self, entry: DirectoryEntry) {
        if self.conversation(&entry.id).is_some() {
            return self.open_found_chat(entry.id, None);
        }
        let db = self.backend.db().clone();
        let conversation = entry.id.clone();
        self.query(
            async move {
                let update = signal_store::ConversationUpdate { kind: Some(entry.kind), title: Some(entry.title), phone: entry.phone, ..Default::default() };
                db.upsert_conversation(&entry.id, update).await.map_err(|error| format!("{error:#}"))
            },
            move |result| Msg::Started { conversation, result },
        );
    }

    fn open_found_chat(&mut self, id: ConversationId, at: Option<i64>) {
        self.open_chat(id, at);
        self.focus = Focus::Composer;
    }

    fn on_started(&mut self, conversation: ConversationId, result: Result<(), String>) {
        if let Err(error) = result {
            tracing::warn!(%error, "couldn't start a chat");
            return self.say("Couldn't start the chat");
        }
        // Opened once the list has it.
        self.pending_open = Some(conversation);
        self.conversations_dirty = true;
        self.last_load = None;
    }

    fn on_composer_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // A voice message recording here takes Enter and Esc.
        if self.on_recording_key(key) {
            return;
        }
        if let Some(typeahead) = self.typeahead.as_mut() {
            match key.code {
                KeyCode::Up => return typeahead.up(),
                KeyCode::Down => return typeahead.down(),
                KeyCode::Enter if !alt && !shift => return self.accept_typeahead(),
                KeyCode::Esc => {
                    self.typeahead = None;
                    self.typeahead_dismissed = Some(self.input.text().to_owned());
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            // A reply or an edit ends first (Desktop's Esc in the composer).
            KeyCode::Esc if self.composing().is_some() => {
                self.end_edit();
                self.composing = None;
                return;
            }
            // Then the link preview goes, then the audio playing stops.
            KeyCode::Esc => {
                if !self.remove_link_preview() && !self.stop_audio() {
                    self.focus = Focus::Chats;
                }
                return;
            }
            // Up from an empty composer selects the newest message, for its
            // actions. (The GUI targets messages with Desktop's ⌘J; Ctrl-J
            // is a new line here.)
            KeyCode::Up if self.input.is_empty() => return self.start_selecting(),
            KeyCode::Enter if alt || shift => self.input.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('j') if ctrl => self.input.insert("\n"),
            KeyCode::Backspace if alt || ctrl => self.input.delete_word_back(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_back(),
            KeyCode::Char('u') if ctrl => self.input.delete_to_start(),
            KeyCode::Char('k') if ctrl => self.input.delete_to_end(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('b') if alt => self.input.word_left(),
            KeyCode::Char('f') if alt => self.input.word_right(),
            KeyCode::Left if alt || ctrl => self.input.word_left(),
            KeyCode::Right if alt || ctrl => self.input.word_right(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Char(c) if !ctrl => {
                let mut buf = [0; 4];
                self.input.insert(c.encode_utf8(&mut buf));
            }
            _ => return,
        }
        self.refresh_typeahead();
        self.update_typing();
    }

    /// The reply or edit being written in the open chat.
    pub fn composing(&self) -> Option<&Composing> {
        let chat = self.chat.as_ref()?;
        self.composing.as_ref().filter(|(id, _)| *id == chat.id).map(|(_, composing)| composing)
    }

    /// The message being replied to in the open chat.
    fn replying_to(&self) -> Option<i64> {
        match self.composing() {
            Some(Composing::Reply(message)) => Some(message.id),
            _ => None,
        }
    }

    /// Ends an edit, its text with it (the GUI's `cancel_edit`).
    fn end_edit(&mut self) {
        if matches!(self.composing, Some((_, Composing::Edit(_)))) {
            self.composing = None;
            self.take_input();
            self.stop_typing();
        }
    }

    /// The message selected in the timeline, while it's loaded.
    pub fn selected_message(&self) -> Option<&Message> {
        let chat = self.chat.as_ref()?;
        let id = chat.selected?;
        chat.messages.iter().find(|m| m.id == id)
    }

    /// Selects the newest message, the keyboard going to the timeline.
    fn start_selecting(&mut self) {
        let Some(chat) = self.chat.as_mut() else { return };
        let Some(newest) = chat.messages.last().map(|m| m.id) else { return };
        chat.selected = Some(newest);
        chat.reveal = true;
        chat.changed();
        self.typeahead = None;
        self.stop_typing();
        self.focus = Focus::Timeline;
    }

    /// Selects the loaded message at `ix`, clamped to those loaded; at
    /// either end, the next page is asked for (as the GUI's list loads
    /// older messages near its top).
    fn select_index(&mut self, ix: isize) {
        let Some(chat) = self.chat.as_mut() else { return };
        if chat.messages.is_empty() {
            return;
        }
        let last = chat.messages.len() - 1;
        let at = ix.clamp(0, last as isize) as usize;
        let (older, newer) = (ix < 0 || at == 0, ix > last as isize || at == last);
        chat.selected = Some(chat.messages[at].id);
        chat.reveal = true;
        chat.changed();
        if older {
            self.load_older();
        }
        if newer {
            self.load_newer();
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let chat = self.chat.as_ref()?;
        let id = chat.selected?;
        chat.messages.iter().position(|m| m.id == id)
    }

    /// PgUp and PgDn: the message about a screen away (Desktop's
    /// `page_target`), by the rows laid out.
    fn page_selection(&mut self, up: bool) {
        let Some(at) = self.selected_index() else { return };
        let Some(chat) = self.chat.as_ref() else { return };
        let page = usize::from(self.timeline_rows.max(1));
        let start = |ix: usize| chat.laid.as_ref().and_then(|(_, _, laid)| laid.starts.get(&chat.messages[ix].id).copied());
        let Some(from) = start(at) else { return self.select_index(at as isize + if up { -5 } else { 5 }) };
        let mut ix = at;
        loop {
            let next = if up { ix.checked_sub(1) } else { Some(ix + 1).filter(|&n| n < chat.messages.len()) };
            let Some(next) = next else { break };
            ix = next;
            if start(ix).is_none_or(|row| row.abs_diff(from) >= page) {
                break;
            }
        }
        self.select_index(ix as isize);
    }

    /// Keys with a message selected: moving the selection, and its
    /// actions, by the menu or their own keys (Desktop's message shortcuts
    /// are ⌘⇧R reply, ⌘⇧E react and ⌘⇧D delete; plain letters here).
    fn on_timeline_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.chat.as_ref().is_some_and(|chat| chat.select_newest) {
            // The newest page is on its way, to select its last message.
            if key.code == KeyCode::Esc {
                self.set_focus(Focus::Composer);
            }
            return;
        }
        let Some(message) = self.selected_message().cloned() else {
            // Gone, or the chat with it.
            return self.set_focus(if self.chat.is_some() { Focus::Composer } else { Focus::Chats });
        };
        let Some(at) = self.selected_index() else { return };
        match key.code {
            // The audio playing stops first.
            KeyCode::Esc => {
                if !self.stop_audio() {
                    self.set_focus(Focus::Composer);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.select_index(at as isize - 1),
            KeyCode::Down | KeyCode::Char('j') => self.select_index(at as isize + 1),
            KeyCode::PageUp => self.page_selection(true),
            KeyCode::PageDown => self.page_selection(false),
            KeyCode::Home | KeyCode::Char('g') => self.select_index(0),
            KeyCode::End | KeyCode::Char('G') => self.select_newest(),
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('m') => {
                if self.actions(&message).is_empty() {
                    self.say("Nothing to do with this");
                } else {
                    self.overlay = Some(Overlay::Menu { message_id: message.id, cursor: 0 });
                }
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char(c) if !ctrl => self.act_by_key(c, &message),
            _ => {}
        }
    }

    /// End: the newest message, the newest page loaded first when the
    /// chat shows older ones (Desktop's `#scrollDown`).
    fn select_newest(&mut self) {
        let Some(chat) = self.chat.as_ref() else { return };
        if chat.at_end && chat.first_page_loaded {
            let last = chat.messages.len() as isize - 1;
            return self.select_index(last);
        }
        self.to_latest();
        if let Some(chat) = self.chat.as_mut() {
            chat.select_newest = true;
        }
    }

    /// An action's key: done when it applies, else said why not.
    fn act_by_key(&mut self, key: char, message: &Message) {
        let actions = self.actions(message);
        if let Some(action) = actions.iter().find(|a| a.key() == key) {
            return self.act(*action, message);
        }
        if let Some(action) = Action::ALL.iter().find(|a| a.key() == key) {
            let label = match action {
                Action::Pin | Action::Unpin => "Pinning",
                Action::SaveForLater | Action::RemoveFromLater => "Saving for later",
                Action::RetrySend | Action::RetryDelete => "Retrying",
                other => other.label(),
            };
            self.say(format!("{label} isn't offered for this message"));
        }
    }

    /// Whether the open chat is Note to Self.
    pub fn note_to_self(&self) -> bool {
        self.open_conversation()
            .is_some_and(|c| c.kind == ConversationKind::NoteToSelf || c.id.as_direct().is_some_and(|sid| Some(sid) == self.our_aci.as_deref()))
    }

    /// What the delete-for-everyone rules need to know about the open
    /// chat (the GUI's `delete_chat`).
    fn delete_rules(&self) -> signal_backend::deletes::Chat {
        let chat = self.open_conversation();
        let we_are_admin = chat.is_some_and(|c| !c.left && self.our_aci.as_ref().is_some_and(|me| c.admins.contains(me)));
        signal_backend::deletes::Chat::new(
            self.note_to_self(),
            chat.is_some_and(|c| c.kind == ConversationKind::Group),
            we_are_admin,
            chat.is_some_and(|c| c.ended),
            &self.backend.remote_config(),
        )
    }

    /// Whether `message` can be deleted for everyone, now.
    pub fn everyone_delete(&self, message: &Message) -> signal_backend::deletes::EveryoneDelete {
        let now = chrono::Utc::now().timestamp_millis();
        signal_backend::deletes::everyone(std::slice::from_ref(message), self.delete_rules(), now)
    }

    /// What can be done with `message` in the open chat, in the menu's
    /// order: the GUI's message menu and reaction bar, by the backend's
    /// rules. A timeline notice has none.
    pub fn actions(&self, message: &Message) -> Vec<Action> {
        use signal_backend::message_actions as rules;
        if message.notice.is_some() {
            return Vec::new();
        }
        let chat = self.open_conversation();
        let ended = chat.is_some_and(|c| c.ended);
        // Replies and edits go through the composer, which has to send.
        let can_send = self.cant_send().is_none();
        let now = chrono::Utc::now().timestamp_millis();
        let reply_or_react = rules::can_reply_or_react(chat) && rules::can_reply_or_react_to(message);
        let mut actions = Vec::new();
        if reply_or_react && can_send {
            actions.push(Action::Reply);
        }
        if reply_or_react {
            actions.push(Action::React);
        }
        if rules::can_vote(message, chat) {
            actions.push(Action::Vote);
        }
        if let Some((index, _)) = voice::audio_of(message) {
            let loaded = self.voice.playing.as_ref().filter(|p| p.message_id == message.id && p.index == index);
            actions.push(if loaded.is_some_and(|p| p.is_playing()) { Action::Pause } else { Action::Play });
            if loaded.is_some() {
                actions.push(Action::Speed);
            }
        }
        if signal_backend::forwards::can_forward(message) {
            actions.push(Action::Forward);
        }
        if !ended && can_send && signal_backend::edits::can_edit(message, self.note_to_self(), now) {
            actions.push(Action::Edit);
        }
        if chat.is_some_and(rules::can_pin) && rules::can_pin_message(message) {
            let pinned = self.chat.as_ref().is_some_and(|open| open.pins.contains(&message.id));
            actions.push(if pinned { Action::Unpin } else { Action::Pin });
        }
        if rules::can_end_poll(message, chat) {
            actions.push(Action::EndPoll);
        }
        // As the GUI's menu: any message but one deleted with nothing kept.
        if !message.deleted || message.kept_deleted {
            actions.push(if self.is_saved(message.id) { Action::RemoveFromLater } else { Action::SaveForLater });
        }
        actions.push(Action::Delete);
        if rules::can_retry_send(message) {
            actions.push(Action::RetrySend);
        }
        if signal_backend::deletes::retry_kind(message, self.delete_rules(), now).is_some() {
            actions.push(Action::RetryDelete);
        }
        actions
    }

    /// Does `action` to `message`, or opens its dialog.
    fn act(&mut self, action: Action, message: &Message) {
        let Some(conversation) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return };
        let message_id = message.id;
        match action {
            // Desktop's reply: the composer quotes it, and the next send
            // carries the quote.
            Action::Reply => {
                self.end_edit();
                self.composing = Some((conversation, Composing::Reply(message.clone())));
                self.set_focus(Focus::Composer);
            }
            Action::React => {
                // The account's six may have changed on another device.
                self.load_settings();
                let mine = message.reactions.iter().find(|r| r.author.is_none()).map(|r| r.emoji.as_str());
                let cursor = mine.and_then(|mine| self.reactions.iter().position(|e| e == mine)).unwrap_or(0);
                self.overlay = Some(Overlay::React { message_id, cursor });
            }
            Action::Vote => self.overlay = Some(Overlay::Vote { message_id, cursor: 0 }),
            Action::Play | Action::Pause => self.toggle_message_audio(message),
            Action::Speed => self.cycle_audio_rate(),
            Action::Forward => self.overlay = Some(Overlay::Forward { message_id, search: Search::default(), picked: Vec::new() }),
            Action::Edit => self.start_edit(conversation, message.clone()),
            Action::Pin => self.overlay = Some(Overlay::Pin { message_id, cursor: 0 }),
            Action::Unpin => self.send(Command::UnpinMessage { message_id }),
            Action::EndPoll => self.send(Command::EndPoll { message_id }),
            Action::SaveForLater => self.save_for_later(message_id),
            Action::RemoveFromLater => self.remove_from_later(message_id),
            Action::Delete => self.overlay = Some(Overlay::Delete { message_id, cursor: 0 }),
            Action::RetrySend => self.send(Command::RetrySend { message_id }),
            Action::RetryDelete => self.send(Command::RetryDeleteForEveryone { message_id }),
        }
    }

    /// Desktop's "Edit": the message's text in the composer, sent as an
    /// edit (the GUI's `start_edit`). What was being written goes, as there.
    fn start_edit(&mut self, conversation: ConversationId, message: Message) {
        self.stop_typing();
        self.take_input();
        self.input.set(&message.body);
        self.mentions = message
            .mentions
            .iter()
            .filter_map(|m| Some((message.body.get(m.start..m.start + m.len)?.to_owned(), m.aci.clone())))
            .collect();
        self.composing = Some((conversation, Composing::Edit(message)));
        self.set_focus(Focus::Composer);
    }

    /// Enter while editing: the edit goes when the text, or who it
    /// mentions, changed (the GUI's composer's `send` with `editing`). The
    /// terminal can't show or change formatting, so the message's own goes
    /// with the edited text (`edits::carry_styles`); dropping it would
    /// reveal a spoiler to everyone.
    fn submit_edit(&mut self, original: Message) {
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        let current = self.chat.as_ref().and_then(|chat| chat.messages.iter().find(|m| m.id == original.id)).cloned().unwrap_or(original);
        let now = chrono::Utc::now().timestamp_millis();
        if self.open_conversation().is_some_and(|c| c.ended) || !signal_backend::edits::can_edit(&current, self.note_to_self(), now) {
            return self.say("This message can't be edited anymore");
        }
        let text = self.input.text().trim_end().replace(signal_backend::mapping::MENTION_PLACEHOLDER, "");
        if !text.is_empty() {
            // Over the text as shown (names, not placeholders), then moved
            // with the mentions to the body that's sent.
            let carried = signal_backend::edits::carry_styles(&current.body, &text, &current.styles);
            let (body, mentions, styles) = signal_backend::mentions::encode_mentions(&text, &self.mentions, &carried);
            let mut before: Vec<&signal_store::MentionSpan> = current.mentions.iter().collect();
            before.sort_by_key(|m| m.start);
            let same_people = before.iter().map(|m| m.aci.as_str()).eq(mentions.iter().map(String::as_str));
            if text != current.body || !same_people {
                // Its link preview stays while its link does (the GUI's
                // edit stages the message's own).
                let preview = current
                    .link_preview
                    .as_ref()
                    .filter(|p| current.attachments.is_empty() && signal_backend::link_preview::is_valid(&text, &p.url))
                    .map(|p| signal_backend::LinkPreviewDraft {
                        url: p.url.clone(),
                        title: p.title.clone().unwrap_or_default(),
                        description: p.description.clone(),
                        date: p.date,
                        image: None,
                    });
                self.send(Command::EditMessage { message_id: current.id, body, mentions, styles, preview });
            }
        }
        self.end_edit();
    }

    /// Keys over a message's menu or dialog. Each knows its message, which
    /// must still be in the open chat; otherwise the box goes.
    fn on_overlay_key(&mut self, key: KeyEvent) {
        let Some(overlay) = self.overlay.take() else { return };
        let message = self.chat.as_ref().and_then(|chat| chat.messages.iter().find(|m| m.id == overlay.message_id())).cloned();
        let Some(message) = message else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Up and down through `count` rows.
        let step = |cursor: usize, count: usize| match key.code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => Some(cursor.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => Some((cursor + 1).min(count.saturating_sub(1))),
            _ => None,
        };
        // A digit picks the row it numbers.
        let digit = |count: usize| match key.code {
            KeyCode::Char(c) => c.to_digit(10).map(|d| d as usize).filter(|&d| d >= 1 && d <= count).map(|d| d - 1),
            _ => None,
        };
        let message_id = message.id;
        match overlay {
            Overlay::Menu { cursor, .. } => {
                let actions = self.actions(&message);
                let cursor = cursor.min(actions.len().saturating_sub(1));
                if let Some(cursor) = step(cursor, actions.len()) {
                    self.overlay = Some(Overlay::Menu { message_id, cursor });
                    return;
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        if let Some(action) = actions.get(cursor) {
                            self.act(*action, &message);
                        }
                    }
                    KeyCode::Char(c) if !ctrl => match actions.iter().find(|a| a.key() == c) {
                        Some(action) => self.act(*action, &message),
                        None => self.overlay = Some(Overlay::Menu { message_id, cursor }),
                    },
                    _ => self.overlay = Some(Overlay::Menu { message_id, cursor }),
                }
            }
            Overlay::React { cursor, .. } => {
                let count = self.reactions.len();
                let cursor = cursor.min(count.saturating_sub(1));
                let pick = match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter | KeyCode::Char(' ') => Some(cursor),
                    KeyCode::Left | KeyCode::Char('h') | KeyCode::Up | KeyCode::BackTab => {
                        self.overlay = Some(Overlay::React { message_id, cursor: cursor.saturating_sub(1) });
                        return;
                    }
                    KeyCode::Right | KeyCode::Char('l') | KeyCode::Down | KeyCode::Tab => {
                        self.overlay = Some(Overlay::React { message_id, cursor: (cursor + 1).min(count.saturating_sub(1)) });
                        return;
                    }
                    _ => digit(count),
                };
                let Some(emoji) = pick.and_then(|ix| self.reactions.get(ix)).cloned() else {
                    self.overlay = Some(Overlay::React { message_id, cursor });
                    return;
                };
                // Picking your existing reaction removes it (the GUI's `react`).
                let mine = message.reactions.iter().find(|r| r.author.is_none()).map(|r| r.emoji.as_str());
                let remove = mine == Some(emoji.as_str());
                self.send(Command::React { message_id, emoji, remove });
            }
            Overlay::Vote { cursor, .. } => {
                let Some(poll) = message.poll.as_ref().filter(|_| signal_backend::message_actions::can_vote(&message, self.open_conversation())) else {
                    return;
                };
                let count = poll.options.len();
                let cursor = cursor.min(count.saturating_sub(1));
                if let Some(cursor) = step(cursor, count) {
                    self.overlay = Some(Overlay::Vote { message_id, cursor });
                    return;
                }
                let toggle = match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter | KeyCode::Char(' ') => Some(cursor),
                    _ => digit(count),
                };
                if let Some(ix) = toggle {
                    // As a click on the option does in the GUI: the vote
                    // goes at once, and the box shows it sending.
                    let tally = poll.tally();
                    let checked = tally.chosen().contains(&(ix as u32));
                    let options = signal_store::vote_after_click(&tally, poll.allow_multiple, ix as u32, !checked);
                    self.send(Command::VotePoll { message_id, options });
                }
                self.overlay = Some(Overlay::Vote { message_id, cursor: toggle.unwrap_or(cursor) });
            }
            Overlay::Delete { cursor, .. } => {
                let everyone = self.everyone_delete(&message);
                let choices = actions::delete_choices(self.note_to_self(), everyone.allowed);
                let cursor = cursor.min(choices.len() - 1);
                if let Some(cursor) = step(cursor, choices.len()) {
                    self.overlay = Some(Overlay::Delete { message_id, cursor });
                    return;
                }
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter | KeyCode::Char(' ') => match choices[cursor].0 {
                        Choice::ForMe => self.send(Command::DeleteForMe { message_ids: vec![message_id] }),
                        Choice::ForEveryone if everyone.confirm_admin && !self.admin_delete_seen => {
                            self.overlay = Some(Overlay::AdminDelete { message_id, cursor: 0 });
                        }
                        Choice::ForEveryone => self.send(Command::DeleteForEveryone { message_id }),
                        Choice::Cancel => {}
                    },
                    _ => self.overlay = Some(Overlay::Delete { message_id, cursor }),
                }
            }
            Overlay::AdminDelete { cursor, .. } => {
                if let Some(cursor) = step(cursor, 2) {
                    self.overlay = Some(Overlay::AdminDelete { message_id, cursor });
                    return;
                }
                match key.code {
                    KeyCode::Enter | KeyCode::Char(' ') if cursor == 0 => {
                        self.admin_delete_seen = true;
                        let db = self.backend.db().clone();
                        drop(self.backend.spawn(async move {
                            if let Err(error) = db.set_setting(signal_backend::message_actions::SETTING_ADMIN_DELETE_EDUCATION_SEEN, "true").await {
                                tracing::warn!(%error, "couldn't save a setting");
                            }
                        }));
                        self.send(Command::DeleteForEveryone { message_id });
                    }
                    // Cancel goes back to the first dialog, as the GUI's.
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') => self.overlay = Some(Overlay::Delete { message_id, cursor: 0 }),
                    _ => self.overlay = Some(Overlay::AdminDelete { message_id, cursor }),
                }
            }
            Overlay::Pin { cursor, .. } => {
                let durations = signal_backend::message_actions::PIN_DURATIONS;
                if let Some(cursor) = step(cursor, durations.len()) {
                    self.overlay = Some(Overlay::Pin { message_id, cursor });
                    return;
                }
                let picked = match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter | KeyCode::Char(' ') => Some(cursor),
                    _ => digit(durations.len()),
                };
                let Some(ix) = picked else {
                    self.overlay = Some(Overlay::Pin { message_id, cursor });
                    return;
                };
                let duration = durations[ix].1;
                let pinned = self.chat.as_ref().map_or(0, |chat| chat.pins.len());
                if pinned < self.backend.remote_config().pinned_message_limit() {
                    self.send(Command::PinMessage { message_id, duration });
                } else {
                    self.overlay = Some(Overlay::ReplacePin { message_id, duration, cursor: 0 });
                }
            }
            Overlay::ReplacePin { duration, cursor, .. } => {
                if let Some(cursor) = step(cursor, 2) {
                    self.overlay = Some(Overlay::ReplacePin { message_id, duration, cursor });
                    return;
                }
                match key.code {
                    KeyCode::Enter | KeyCode::Char(' ') if cursor == 0 => self.send(Command::PinMessage { message_id, duration }),
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') => {}
                    _ => self.overlay = Some(Overlay::ReplacePin { message_id, duration, cursor }),
                }
            }
            Overlay::Forward { mut search, mut picked, .. } => {
                let targets = self.forward_targets();
                let shown: Vec<ConversationId> = search.chats(&targets).into_iter().map(|c| c.id.clone()).collect();
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Up => search.cursor = search.cursor.saturating_sub(1),
                    KeyCode::Down => search.cursor += 1,
                    // Tab picks or unpicks a chat, up to Desktop's five.
                    KeyCode::Tab | KeyCode::BackTab => {
                        if let Some(id) = shown.get(search.cursor) {
                            if let Some(at) = picked.iter().position(|p| p == id) {
                                picked.remove(at);
                            } else if picked.len() < signal_backend::forwards::MAX_CHATS {
                                picked.push(id.clone());
                            } else {
                                self.say(format!("You can forward to {} chats at most", signal_backend::forwards::MAX_CHATS));
                            }
                        }
                    }
                    // Enter sends: to the chats picked, or the one highlighted.
                    KeyCode::Enter => {
                        let conversations = if picked.is_empty() { shown.get(search.cursor).cloned().into_iter().collect() } else { picked };
                        if conversations.is_empty() {
                            self.overlay = Some(Overlay::Forward { message_id, search, picked: Vec::new() });
                            return;
                        }
                        self.send(Command::Forward { message_ids: vec![message_id], conversations, edit: None });
                        return;
                    }
                    KeyCode::Backspace if alt || ctrl => search.input.delete_word_back(),
                    KeyCode::Backspace => search.input.backspace(),
                    KeyCode::Delete => search.input.delete(),
                    KeyCode::Char('w') if ctrl => search.input.delete_word_back(),
                    KeyCode::Char('u') if ctrl => search.input.delete_to_start(),
                    KeyCode::Left => search.input.left(),
                    KeyCode::Right => search.input.right(),
                    KeyCode::Char(c) if !ctrl && !alt => {
                        let mut buf = [0; 4];
                        search.input.insert(c.encode_utf8(&mut buf));
                        search.cursor = 0;
                    }
                    _ => {}
                }
                if matches!(key.code, KeyCode::Backspace | KeyCode::Delete | KeyCode::Char(_)) {
                    search.cursor = 0;
                }
                let rows = search.chats(&targets).len();
                search.cursor = search.cursor.min(rows.saturating_sub(1));
                self.overlay = Some(Overlay::Forward { message_id, search, picked });
            }
        }
    }

    /// The chats a forward can go to, as "Forward To" lists them.
    pub fn forward_targets(&self) -> Vec<Conversation> {
        self.conversations.iter().filter(|c| signal_backend::forwards::can_forward_to(c)).cloned().collect()
    }

    /// Enter in the composer: a command, or the message.
    fn submit(&mut self) {
        // An edit is text only: no commands (the GUI's edit sends what's typed).
        if let Some(Composing::Edit(original)) = self.composing().cloned() {
            return self.submit_edit(original);
        }
        let text = self.input.text().to_owned();
        if text.trim().is_empty() {
            return;
        }
        // `//` starts a message with `/`.
        if let Some(command) = text.strip_prefix('/').filter(|rest| !rest.starts_with('/')) {
            // Kept when it isn't understood, to fix rather than retype.
            if self.run_command(command.trim()) {
                self.take_input();
                self.stop_typing();
            }
            return;
        }
        let Some(conversation) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return };
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        if !self.safety_numbers_confirmed(&text) {
            return;
        }
        let text = if text.starts_with("//") { text[1..].to_owned() } else { text };
        // The placeholder stands for a mention: typed, it's dropped, and
        // the picked "@Name"s become ones.
        let text = text.trim_end().replace(signal_backend::mapping::MENTION_PLACEHOLDER, "");
        let (body, mentions, _) = signal_backend::mentions::encode_mentions(&text, &self.mentions, &[]);
        let quote = self.replying_to();
        let preview = self.take_link_preview(&body);
        self.send(Command::SendText { conversation, body, quote, preview, mentions, styles: Vec::new() });
        if quote.is_some() {
            self.composing = None;
        }
        self.take_input();
        self.stop_typing();
        self.to_latest();
    }

    /// Runs a command; false when it wasn't understood.
    fn run_command(&mut self, command: &str) -> bool {
        let (name, rest) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
        if let Some(understood) = self.chat_action(name, rest.trim()) {
            return understood;
        }
        if let Some(understood) = self.extra_command(name, rest.trim()) {
            return understood;
        }
        match name {
            "attach" | "a" | "file" | "image" => match parse_path(rest) {
                // Kept, too, when it waits (a safety number to confirm).
                Some(path) => return self.attach(&path, &format!("/{command}")),
                None => {
                    self.say("/attach <file>");
                    return false;
                }
            },
            "poll" => self.open_poll_form(),
            "vote" => return self.vote(rest),
            "endpoll" => self.end_poll(),
            "record" => self.start_recording(),
            "sticker" => self.open_sticker_picker(),
            "stories" => self.open_stories(),
            "later" => self.show_tab(RailTab::Later),
            "call" => self.start_call(false),
            "video" => self.start_call(true),
            "hangup" => {
                if self.call.is_some() {
                    self.send(Command::HangUp);
                }
            }
            "accept" => match self.open_conversation() {
                Some(chat) if !chat.accepted && chat.group_state.membership == Membership::Member && !chat.blocked => {
                    let conversation = chat.id.clone();
                    self.send(Command::AnswerMessageRequest { conversation, answer: MessageRequestResponse::Accept });
                }
                _ => self.say("No message request to accept here"),
            },
            "download" | "d" => self.download(),
            "save" => return self.save(rest),
            // The GUI's chat menu's Archive and Unarchive.
            "archive" | "unarchive" => match self.open_conversation() {
                Some(chat) => {
                    let (conversation, archive) = (chat.id.clone(), name == "archive");
                    if chat.archived == archive {
                        self.say(if archive { "Already archived" } else { "Not archived" });
                    } else {
                        self.send(Command::SetChat { conversation, change: signal_backend::ChatChange::Archived(archive) });
                    }
                }
                None => self.say("Open a chat first"),
            },
            "settings" => self.open_settings(),
            "profile" => self.open_profile(),
            "help" => self.help = true,
            "quit" | "q" => self.request_quit(),
            other => {
                self.say(format!("No command /{other}: try /help"));
                return false;
            }
        }
        true
    }

    /// The pictures on screen that aren't downloaded: the GUI downloads
    /// one on a click, and nothing on sight, since what arrives already
    /// came as the auto-download settings say.
    fn download(&mut self) {
        // As the GUI holds a message request's attachments until it's accepted.
        if self.open_conversation().is_some_and(|c| !c.accepted) {
            return self.say("Accept the message request first (/accept)");
        }
        let Some(chat) = self.chat.as_mut() else { return };
        // Each one asked for again while it isn't here: a failed download
        // says nothing, so this is how it's retried, as a second click is
        // in the GUI. `fetched` only marks it "Downloading…".
        for &(message_id, index) in &self.want_fetch {
            chat.fetched.insert((message_id, index));
            self.backend.send(Command::FetchAttachment { message_id, index });
        }
        // And the whole text of a long message whose download failed (the
        // GUI's "Download Full Message").
        let mut texts = 0;
        for message in &chat.messages {
            if message.long_text.as_ref().is_some_and(|long| long.state == signal_store::LongTextState::Failed) {
                self.backend.send(Command::FetchLongText { message_id: message.id });
                texts += 1;
            }
        }
        if self.want_fetch.is_empty() && texts == 0 {
            self.say("Nothing to download on screen");
        }
    }

    /// `/save [path]`: a received file copied out, on a thread of its own
    /// (see `save`); false when there's nothing to save.
    fn save(&mut self, path: &str) -> bool {
        let Some(chat) = &self.chat else {
            self.say("Open a chat first");
            return false;
        };
        let Some(message) = crate::save::pick(chat) else {
            self.say("No file to save in this chat");
            return false;
        };
        let path = if path.trim().is_empty() { None } else { parse_path(path) };
        let plan = match crate::save::plan(message, path, &self.downloads) {
            Ok(plan) => plan,
            Err(why) => {
                self.say(why);
                return false;
            }
        };
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name("save".into()).spawn(move || {
            let _ = tx.send(Msg::Saved(crate::save::run(plan)));
        });
        if spawned.is_err() {
            self.say("Couldn't save the file");
            return false;
        }
        true
    }

    /// `/attach`: the file is checked and read on a thread of its own (a
    /// big one would hold up the screen, a call's video and every key for
    /// seconds), then sent to the chat it was attached in.
    fn attach(&mut self, path: &Path, command: &str) -> bool {
        if let Some(why) = self.cant_send() {
            self.say(why);
            return false;
        }
        if !self.safety_numbers_confirmed(command) {
            return false;
        }
        let Some(chat) = &self.chat else { return false };
        let (conversation, path, quote) = (chat.id.clone(), path.to_owned(), self.replying_to());
        let (config, phone, tx, command) = (self.backend.remote_config(), self.our_phone.clone(), self.tx.clone(), command.to_owned());
        let spawned = std::thread::Builder::new().name("attach".into()).spawn(move || {
            let file = read_attachment(&path, &config, phone.as_deref());
            let _ = tx.send(Msg::Attached { conversation, file, command, quote });
        });
        if spawned.is_err() {
            self.say("Couldn't read the file");
            return false;
        }
        true
    }

    fn on_attached(&mut self, conversation: ConversationId, file: Result<Attachment, String>, command: String, quote: Option<i64>) {
        let Attachment { bytes, file_name, picture } = match file {
            Ok(file) => file,
            Err(why) => {
                // What was typed comes back to fix, unless something else
                // has been typed there since.
                if self.chat.as_ref().is_some_and(|chat| chat.id == conversation) && self.input.is_empty() {
                    self.input.set(&command);
                }
                return self.say(why);
            }
        };
        let bytes = std::sync::Arc::new(bytes);
        if picture {
            self.send(Command::SendImages {
                conversation: conversation.clone(),
                images: vec![signal_backend::OutgoingImage { bytes, file_name }],
                caption: String::new(),
                quote,
                mentions: Vec::new(),
                styles: Vec::new(),
            });
        } else {
            self.send(Command::SendFile {
                conversation: conversation.clone(),
                file: signal_backend::OutgoingFile { bytes, file_name: file_name.unwrap_or_else(|| "file".into()), voice: false },
                caption: String::new(),
                quote,
                mentions: Vec::new(),
                styles: Vec::new(),
            });
        }
        // The reply it was attached to went with it.
        if quote.is_some() && self.composing.as_ref().is_some_and(|(chat, c)| *chat == conversation && matches!(c, Composing::Reply(m) if Some(m.id) == quote)) {
            self.composing = None;
        }
        if self.chat.as_ref().is_some_and(|chat| chat.id == conversation) {
            self.to_latest();
        }
    }

    /// `/poll`: the GUI's "New poll", where its composer offers "Poll"
    /// (`signal_backend::can_create_poll`).
    fn open_poll_form(&mut self) {
        let Some(chat) = self.open_conversation() else { return self.say("Open a chat first") };
        let (id, kind) = (chat.id.clone(), chat.kind);
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        if !signal_backend::can_create_poll(kind, &self.backend.remote_config()) {
            return self.say("Polls can only be sent to groups");
        }
        self.poll_form = Some((id, PollForm::default()));
    }

    fn on_poll_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some((_, form)) = self.poll_form.as_mut() else { return };
        match key.code {
            KeyCode::Esc => self.poll_form = None,
            KeyCode::Up | KeyCode::BackTab => form.step(-1),
            KeyCode::Down | KeyCode::Tab => form.step(1),
            KeyCode::Enter if form.row == poll::Row::Send => self.send_poll(),
            KeyCode::Enter | KeyCode::Char(' ') if form.row == poll::Row::AllowMultiple => form.allow_multiple = !form.allow_multiple,
            // Enter moves to the next field, as in the GUI's form.
            KeyCode::Enter => form.step(1),
            _ => {
                let Some(field) = form.field() else { return };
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
                form.changed();
            }
        }
    }

    /// The form's Send: the poll goes to the chat it was opened in, or the
    /// form says why not (the GUI's `views::poll::submit`).
    fn send_poll(&mut self) {
        let Some((conversation, form)) = self.poll_form.as_mut() else { return };
        let (question, options) = form.values();
        if let Some(error) = signal_store::poll_send_error(&question, &options) {
            form.error = Some(error);
            return;
        }
        let (conversation, allow_multiple) = (conversation.clone(), form.allow_multiple);
        self.poll_form = None;
        self.send(Command::SendPoll { conversation: conversation.clone(), question, options, allow_multiple });
        if self.chat.as_ref().is_some_and(|chat| chat.id == conversation) {
            self.to_latest();
        }
    }

    /// The newest poll loaded in the open chat that `wanted` takes.
    fn newest_poll(&self, wanted: impl Fn(&Message) -> bool) -> Option<&Message> {
        let chat = self.chat.as_ref()?;
        chat.messages.iter().rev().find(|m| m.poll.as_ref().is_some_and(|p| !p.ended) && !m.deleted && wanted(m))
    }

    /// `/vote 1 3`: votes in the newest open poll on screen, by the numbers
    /// it shows; `/vote` alone takes our vote back.
    fn vote(&mut self, args: &str) -> bool {
        if let Some(why) = self.cant_send() {
            self.say(why);
            return false;
        }
        let Some((message_id, poll)) = self.newest_poll(|_| true).and_then(|m| Some((m.id, m.poll.clone()?))) else {
            self.say("No open poll in this chat");
            return false;
        };
        match poll::parse_vote(args, &poll) {
            Ok(options) => {
                self.send(Command::VotePoll { message_id, options });
                true
            }
            Err(why) => {
                self.say(why);
                false
            }
        }
    }

    /// `/endpoll`: ends our newest open poll (Desktop's "End poll").
    fn end_poll(&mut self) {
        match self.newest_poll(|m| m.direction == signal_store::Direction::Outgoing) {
            Some(message) => {
                let message_id = message.id;
                self.send(Command::EndPoll { message_id });
            }
            None => self.say("No poll of yours to end in this chat"),
        }
    }

    fn start_call(&mut self, video: bool) {
        if self.call.is_some() {
            self.call_shown = true;
            return;
        }
        if self.chat.is_none() {
            return;
        }
        // The GUI's `recording_voice`: no call while a voice message records.
        if self.voice.recording_live() {
            return self.say("Not while a voice message is recording");
        }
        // As the GUI's header offers calls (`call_kind`): not in a message
        // request, a blocked chat, a group we left or that ended.
        if let Some(chat) = self.open_conversation() {
            if chat.kind == ConversationKind::NoteToSelf {
                return self.say("Note to Self can't be called");
            }
            if !chat.accepted || chat.blocked || chat.left || chat.ended || chat.id.is_signal() {
                let why = self.cant_send().unwrap_or("This chat can't be called");
                return self.say(why);
            }
        }
        let Some(chat) = &self.chat else { return };
        let conversation = chat.id.clone();
        self.call_audio = true;
        self.call_video = video;
        // As the GUI's lobby does: the camera first, then the call.
        if video {
            self.send(Command::SetCallVideo(true));
        }
        self.send(Command::StartCall { conversation, video });
    }

    fn accept_call(&mut self, video: bool) {
        self.voice.keep_recording();
        self.call_audio = true;
        self.call_video = video;
        self.call_shown = true;
        self.send(Command::AcceptCall { video });
    }

    fn toggle_audio(&mut self) {
        self.call_audio = !self.call_audio;
        self.send(Command::SetCallAudio(self.call_audio));
    }

    fn toggle_video(&mut self) {
        self.call_video = !self.call_video;
        self.send(Command::SetCallVideo(self.call_video));
    }
}

/// A path as typed or dropped on the terminal: quotes taken off, `\ `
/// as a space, `~/` as the home directory.
pub fn parse_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    let unquoted = ['"', '\''].iter().find_map(|q| text.strip_prefix(*q).and_then(|t| t.strip_suffix(*q)));
    let text = match unquoted {
        Some(inner) => inner.to_owned(),
        None => {
            let mut out = String::new();
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => out.extend(chars.next()),
                    c => out.push(c),
                }
            }
            out
        }
    };
    if text.is_empty() {
        return None;
    }
    match text.strip_prefix("~/") {
        Some(rest) => Some(directories::BaseDirs::new()?.home_dir().join(rest)),
        None => Some(PathBuf::from(text)),
    }
}


/// Who has a tile in a group call, beside ours: whoever presents, then
/// those with their camera on, then the rest, in the order the call lists
/// them, as many as fit.
pub fn group_tiles(call: &CallUpdate) -> Vec<&signal_backend::CallParticipant> {
    let mut tiles: Vec<&signal_backend::CallParticipant> = call.participants.iter().collect();
    tiles.sort_by_key(|p| (!p.presenting, !p.video));
    tiles.truncate(crate::ui::MAX_TILES - 1);
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_by_their_bytes_not_their_names() {
        assert!(is_picture(b"\x89PNG\r\n\x1a\n...."));
        assert!(is_picture(b"\xFF\xD8\xFF\xE0...."));
        assert!(is_picture(b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(!is_picture(b"notes, named notes.png"));
        assert!(!is_picture(b""));
    }

    #[test]
    fn paths_as_typed_or_dropped() {
        assert_eq!(parse_path("  /tmp/a b.png "), Some(PathBuf::from("/tmp/a b.png")));
        assert_eq!(parse_path(r"/tmp/a\ b.png"), Some(PathBuf::from("/tmp/a b.png")));
        assert_eq!(parse_path("'/tmp/it''s.png'"), Some(PathBuf::from("/tmp/it''s.png")));
        assert_eq!(parse_path("\"/tmp/x y\""), Some(PathBuf::from("/tmp/x y")));
        assert!(parse_path("~/x").unwrap().is_absolute());
        assert_eq!(parse_path("   "), None);
    }
}
