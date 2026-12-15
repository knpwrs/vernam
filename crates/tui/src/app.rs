//! The terminal app's state: what it shows, and what it does with keys,
//! the backend's events and what it reads from the database.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use signal_backend::{Backend, CallStatus, CallUpdate, Command, ConnectionState, Event, HistoryProgress};
use signal_store::{Conversation, ConversationId, ConversationKind, DirectoryEntry, Membership, Message, MessageRequestResponse, SearchHit};

use crate::graphics::Graphics;
use crate::images::{self, Images};
use crate::complete::{self, Typeahead};
use crate::input::Input;
use crate::poll::{self, PollForm};
use crate::search::{self, Found, Search};
use crate::timeline::Laid;
use crate::video::Video;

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
    /// `command` is what was typed, back in the composer if it won't go.
    Attached { conversation: ConversationId, file: Result<Attachment, String>, command: String },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Chats,
    Composer,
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
    /// A message came during the catch-up: the bell rings once it ends,
    /// as the GUI holds its notification till then.
    held_bell: bool,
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
    our_aci: Option<String>,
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
    /// The "New poll" form, open over the chat, and the chat it's for.
    pub poll_form: Option<(ConversationId, PollForm)>,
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
    last_load: Option<Instant>,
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
            held_bell: false,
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
            quit: false,
            bell: false,
            timeline_rows: 20,
            want_older: false,
            want_newer: false,
            want_fetch: Vec::new(),
            conversations_dirty: false,
            loading_conversations: false,
            last_load: None,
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
        if self.catching_up.take().is_some() && std::mem::take(&mut self.held_bell) {
            self.bell = true;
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
            return Some("You blocked this chat: unblock it on your phone or in the app");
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
            return Some("A message request: /accept to reply, or answer on your phone or in the app");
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
            Msg::Attached { conversation, file, command } => self.on_attached(conversation, file, command),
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
        }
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
        if self.screen != Screen::Main || !self.present() || self.call_shown || self.waiting() {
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
        let members = self.conversation(&id).map(|c| c.members.clone()).unwrap_or_default();
        let same = self.chat.as_ref().is_some_and(|chat| chat.id == id);
        if same && at.is_none() {
            return;
        }
        if !same {
            self.stop_typing();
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
        if !members.is_empty() {
            let db = self.backend.db().clone();
            let conversation = id.clone();
            self.query(async move { db.display_names(&members).await.unwrap_or_default() }, move |names| Msg::Names { conversation, names });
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
        let id = chat.id.clone();
        let mut chat = OpenChat::new(id.clone());
        chat.names = names;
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
                    if older_than_loaded || newer_than_loaded {
                        return;
                    }
                    let at = chat.messages.partition_point(|m| key(m) < key(&message));
                    chat.messages.insert(at, message);
                }
            }
            None => {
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
            }
            Event::Unlinked => {
                self.chat = None;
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
                self.held_bell = false;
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
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    // Before it's closed, which `stop_typing` needs to say where.
                    self.stop_typing();
                    self.chat = None;
                    self.take_input();
                }
                self.drafts.remove(&id);
                if self.poll_form.as_ref().is_some_and(|(chat, _)| *chat == id) {
                    self.poll_form = None;
                }
                self.conversations_dirty = true;
            }
            Event::ConversationCleared(id) => {
                if self.chat.as_ref().is_some_and(|chat| chat.id == id) {
                    // Its draft stays: opened again below.
                    self.stop_typing();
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
            Event::MessageChanged { conversation, message_id } => self.reload_message(conversation, message_id),
            Event::MessageRemoved { conversation, message_id } => {
                let generation = self.chat.as_ref().map_or(0, |chat| chat.generation);
                self.on_message(conversation, generation, message_id, Ok(None));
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
            Event::Incoming { conversation, .. } => {
                // Only for what isn't in front of you already.
                let seen = self.present() && !self.call_shown && self.chat.as_ref().is_some_and(|chat| chat.id == conversation);
                let muted = self.conversation(&conversation).is_some_and(|c| c.muted);
                if !seen && !muted {
                    if self.catching_up.is_some() {
                        self.held_bell = true;
                    } else {
                        self.bell = true;
                    }
                }
            }
            Event::Call(update) => self.on_call(update),
            Event::CallMuted { target: None, .. } => {
                self.call_audio = false;
                self.say("You were muted");
            }
            Event::CameraFailed(why) => {
                self.call_video = false;
                self.say(format!("Camera: {why}"));
            }
            Event::Error(error) => self.say(error),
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
            TermEvent::Paste(text) => {
                if self.screen == Screen::Main && self.focus == Focus::Chats && !self.call_shown && let Some(search) = self.search.as_mut() {
                    // Into the search, on one line.
                    search.input.insert(&text.replace(['\r', '\n'], " "));
                    search.cursor = 0;
                    self.run_search();
                } else if self.screen == Screen::Main && self.chat.is_some() && !self.call_shown {
                    self.focus = Focus::Composer;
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
            TermEvent::Mouse(_) if self.waiting() || self.poll_form.is_some() => {}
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

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Anywhere.
        match key.code {
            KeyCode::Char('q') if ctrl => return self.request_quit(),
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
            // With Ctrl anywhere; bare letters only outside the composer, so
            // typing "and" as the call comes in doesn't answer it. Other keys
            // go on to the composer.
            let bare = !ctrl && !alt && self.focus != Focus::Composer;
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
        match key.code {
            KeyCode::F(2) if self.call.is_some() => {
                self.call_shown = true;
                return;
            }
            KeyCode::Char('n') if ctrl => return self.step_chat(1),
            KeyCode::Char('p') if ctrl => return self.step_chat(-1),
            KeyCode::Down if alt => return self.step_chat(1),
            KeyCode::Up if alt => return self.step_chat(-1),
            KeyCode::PageUp => return self.scroll_by(self.page()),
            KeyCode::PageDown => return self.scroll_by(-self.page()),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => return self.scroll_by(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => return self.scroll_by(-1),
            KeyCode::Tab if self.focus == Focus::Composer && self.typeahead.is_some() => return self.accept_typeahead(),
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Chats if self.chat.is_some() => Focus::Composer,
                    _ => Focus::Chats,
                };
                return;
            }
            _ => {}
        }
        match self.focus {
            Focus::Chats => self.on_list_key(key),
            Focus::Composer => self.on_composer_key(key),
        }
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
                return;
            }
        };
        self.open_found_chat(id, at);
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
            KeyCode::Esc => {
                self.focus = Focus::Chats;
                return;
            }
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

    /// Enter in the composer: a command, or the message.
    fn submit(&mut self) {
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
        self.send(Command::SendText { conversation, body, quote: None, preview: None, mentions, styles: Vec::new() });
        self.take_input();
        self.stop_typing();
        self.to_latest();
    }

    /// Runs a command; false when it wasn't understood.
    fn run_command(&mut self, command: &str) -> bool {
        let (name, rest) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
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
        let (conversation, path) = (chat.id.clone(), path.to_owned());
        let (config, phone, tx, command) = (self.backend.remote_config(), self.our_phone.clone(), self.tx.clone(), command.to_owned());
        let spawned = std::thread::Builder::new().name("attach".into()).spawn(move || {
            let file = read_attachment(&path, &config, phone.as_deref());
            let _ = tx.send(Msg::Attached { conversation, file, command });
        });
        if spawned.is_err() {
            self.say("Couldn't read the file");
            return false;
        }
        true
    }

    fn on_attached(&mut self, conversation: ConversationId, file: Result<Attachment, String>, command: String) {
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
                quote: None,
                mentions: Vec::new(),
                styles: Vec::new(),
            });
        } else {
            self.send(Command::SendFile {
                conversation: conversation.clone(),
                file: signal_backend::OutgoingFile { bytes, file_name: file_name.unwrap_or_else(|| "file".into()), voice: false },
                caption: String::new(),
                quote: None,
                mentions: Vec::new(),
                styles: Vec::new(),
            });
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
