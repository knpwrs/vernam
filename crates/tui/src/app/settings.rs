//! `/settings`: the GUI's Settings (`views::settings`, after Desktop's
//! Preferences) as a list over the chat, for what a terminal has use for:
//! notifications, privacy, the time format, chats, media auto-download
//! and calls. Enter or Space changes the chosen row. Each change goes
//! where the GUI's goes: an account setting through the backend's
//! command (which saves it and syncs it to the account's other devices),
//! one of this device's straight to the database under the GUI's key.
//! With `--shared` the terminal app runs the GUI's account, so the two
//! share these; they can't run it at once (`signal_profile::lock`).
//!
//! Left out: the theme and zoom (the terminal's own), stories
//! and their settings, the chat folders, blocked people, the devices for
//! calls, and the settings for what the terminal app doesn't do (reaction
//! notifications, unread reminders, spell check, text formatting, contact
//! photos).

use std::collections::BTreeMap;
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use signal_backend::auto_download::{AutoDownload, SETTING_AUTO_DOWNLOAD};
use signal_backend::chat_actions::TIMER_CHOICES;
use signal_backend::notice_text::format_timer_long;
use signal_backend::notifications::{NotificationSetting, SETTING_NOTIFICATION_SOUNDS};
use signal_backend::time_format::{SETTING_TIME_FORMAT, TimeFormat};
use signal_backend::{AccountSetting, Command};

use super::{App, Msg, NOTICE_SHOWN};

/// Settings key: `"false"` to keep the terminal's bell quiet (on until
/// set). The terminal app's own; the GUI has no bell.
pub const SETTING_TERMINAL_BELL: &str = "terminal_bell";

/// The settings as stored, with the GUI's defaults where nothing is.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    /// What notifications show, or `Off` (the GUI's `NotificationSetting`).
    pub content: NotificationSetting,
    /// The account's on/off settings.
    pub flags: BTreeMap<AccountSetting, bool>,
    /// "Push notification sounds": here, the bell with each notification.
    pub sound: bool,
    /// The bell for a new message the terminal can't show a notification
    /// for, or with notifications off.
    pub bell: bool,
    /// The default disappearing timer for new chats, in seconds (0: off).
    pub universal_timer: u32,
    /// Everybody can see our number (else nobody can).
    pub number_shared: bool,
    /// People can find us by our number.
    pub number_discoverable: bool,
    pub auto_download: AutoDownload,
    /// "Enable incoming calls" (the backend turns calls away when off).
    pub incoming_calls: bool,
    /// "Always relay calls".
    pub always_relay: bool,
    /// 12-hour or 24-hour times, or the system's: the GUI's, so a time
    /// reads the same in both.
    pub time_format: TimeFormat,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            content: NotificationSetting::default(),
            flags: BTreeMap::new(),
            sound: false,
            bell: true,
            universal_timer: 0,
            number_shared: false,
            number_discoverable: false,
            auto_download: AutoDownload::default(),
            incoming_calls: true,
            always_relay: false,
            time_format: TimeFormat::System,
        }
    }
}

impl Prefs {
    /// Whether an account setting is on (its default until loaded).
    pub fn flag(&self, setting: AccountSetting) -> bool {
        self.flags.get(&setting).copied().unwrap_or_else(|| setting.default_on())
    }

    /// Reads them as the GUI's `Prefs::from_values` does.
    async fn read(db: &signal_store::AppDb) -> Self {
        let get = async |key: &str| db.setting(key).await.ok().flatten();
        let mut flags = BTreeMap::new();
        for setting in AccountSetting::ALL {
            flags.insert(setting, setting.is_on(get(setting.key()).await.as_deref()));
        }
        Self {
            content: NotificationSetting::from_setting(get(NotificationSetting::KEY).await.as_deref()),
            flags,
            sound: signal_backend::setting_on(get(SETTING_NOTIFICATION_SOUNDS).await.as_deref()),
            bell: get(SETTING_TERMINAL_BELL).await.as_deref() != Some("false"),
            universal_timer: get(signal_backend::SETTING_UNIVERSAL_EXPIRE_TIMER).await.and_then(|t| t.parse().ok()).unwrap_or(0),
            number_shared: signal_backend::setting_on(get(signal_backend::SETTING_PHONE_NUMBER_SHARING).await.as_deref()),
            number_discoverable: signal_backend::setting_on(get(signal_backend::SETTING_PHONE_NUMBER_DISCOVERABLE).await.as_deref()),
            auto_download: AutoDownload::from_setting(get(SETTING_AUTO_DOWNLOAD).await.as_deref()),
            incoming_calls: get(signal_backend::SETTING_INCOMING_CALLS).await.as_deref() != Some("false"),
            always_relay: signal_backend::setting_on(get(signal_backend::SETTING_ALWAYS_RELAY_CALLS).await.as_deref()),
            time_format: TimeFormat::from_setting(get(SETTING_TIME_FORMAT).await.as_deref()),
        }
    }
}

/// A row of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Notifications,
    Content,
    MutedCalls,
    MutedMentions,
    MutedReplies,
    Sound,
    Bell,
    ReadReceipts,
    TypingIndicators,
    SeeNumber,
    FindNumber,
    Timer,
    SealedSender,
    TimeFormat,
    LinkPreviews,
    KeepMutedArchived,
    Photos,
    Videos,
    Audio,
    Documents,
    IncomingCalls,
    AlwaysRelay,
}

/// The rows in order, each under its section's title (the GUI's pages).
pub const ROWS: &[(&str, Item)] = &[
    ("Notifications", Item::Notifications),
    ("Notifications", Item::Content),
    ("Notifications", Item::MutedCalls),
    ("Notifications", Item::MutedMentions),
    ("Notifications", Item::MutedReplies),
    ("Notifications", Item::Sound),
    ("Notifications", Item::Bell),
    ("Privacy", Item::ReadReceipts),
    ("Privacy", Item::TypingIndicators),
    ("Privacy", Item::SeeNumber),
    ("Privacy", Item::FindNumber),
    ("Privacy", Item::Timer),
    ("Privacy", Item::SealedSender),
    ("Appearance", Item::TimeFormat),
    ("Chats", Item::LinkPreviews),
    ("Chats", Item::KeepMutedArchived),
    ("Media auto-download", Item::Photos),
    ("Media auto-download", Item::Videos),
    ("Media auto-download", Item::Audio),
    ("Media auto-download", Item::Documents),
    ("Calls", Item::IncomingCalls),
    ("Calls", Item::AlwaysRelay),
];

/// The GUI's "Show" choices in order. Desktop's first is "Name, content,
/// and actions"; the terminal's notifications have no actions.
const CONTENT_CHOICES: [(NotificationSetting, &str); 3] = [
    (NotificationSetting::NameAndMessage, "Name and content"),
    (NotificationSetting::NameOnly, "Name only"),
    (NotificationSetting::NoNameOrMessage, "No name or content"),
];

impl Item {
    /// The GUI's label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Notifications => "Enable notifications",
            Self::Content => "Show",
            Self::MutedCalls => "While muted: calls",
            Self::MutedMentions => "While muted: mentions",
            Self::MutedReplies => "While muted: replies",
            Self::Sound => "Push notification sounds",
            Self::Bell => "Terminal bell",
            Self::ReadReceipts => "Read receipts",
            Self::TypingIndicators => "Typing indicators",
            Self::SeeNumber => "Who can see my number",
            Self::FindNumber => "Who can find me by number",
            Self::Timer => "Default timer for new chats",
            Self::SealedSender => "Sealed sender: show status icon",
            Self::TimeFormat => "Time format",
            Self::LinkPreviews => "Generate link previews",
            Self::KeepMutedArchived => "Keep muted chats archived",
            Self::Photos => "Photos",
            Self::Videos => "Videos",
            Self::Audio => "Audio",
            Self::Documents => "Documents",
            Self::IncomingCalls => "Enable incoming calls",
            Self::AlwaysRelay => "Always relay calls",
        }
    }

    /// What it does, shown under the list for the chosen row: the GUI's
    /// words, where it has any.
    pub fn description(self, prefs: &Prefs) -> &'static str {
        match self {
            Self::Notifications => "Show a notification for new messages, where the terminal can (iTerm2, kitty, WezTerm, Ghostty, foot).",
            Self::Content => "What notifications show.",
            Self::MutedCalls => "Ring or notify when a call is started in muted chats.",
            Self::MutedMentions => "Notify when you are mentioned in muted chats.",
            Self::MutedReplies => "Notify when someone replies to your message in muted chats.",
            Self::Sound => "Ring the terminal's bell with each notification.",
            Self::Bell => "Ring the terminal's bell for new messages where it can't show notifications, or they're off.",
            Self::ReadReceipts | Self::TypingIndicators => {
                "See and share when message are being read and typed. If disabled, you won’t see read receipts or typing indicators from others."
            }
            Self::SeeNumber if prefs.number_shared => "Your phone number will be visible to people and groups you message.",
            Self::SeeNumber if prefs.number_discoverable => {
                "Your phone number will not be visible to anyone unless they have it saved in their phone’s contacts."
            }
            Self::SeeNumber => "Your phone number will not be visible to anyone.",
            Self::FindNumber if prefs.number_discoverable => {
                "Anyone who has your phone number will see you're on Signal and can start chats with you."
            }
            Self::FindNumber => "Nobody will be able to see you're on Signal unless you message them or have an existing chat with them.",
            Self::Timer => "Set a default disappearing message timer for all new chats started by you.",
            Self::SealedSender => "Show an icon in message details when they were delivered using sealed sender.",
            Self::TimeFormat => "12-hour (1:00 PM) or 24-hour (13:00) times. System follows macOS's 24-hour time setting, else the region's clock.",
            Self::LinkPreviews => "Retrieve link previews directly from websites for messages you send.",
            Self::KeepMutedArchived => "Muted chats that are archived will remain archived when a new message arrives.",
            Self::Photos | Self::Videos | Self::Audio | Self::Documents => "Voice messages and stickers are always auto-downloaded.",
            Self::IncomingCalls => "Turn calls away when off.",
            Self::AlwaysRelay => {
                "Relay all calls through the Signal server to avoid revealing your IP address to your contact. Enabling will reduce call quality."
            }
        }
    }

    /// What it's set to, as shown.
    pub fn value(self, prefs: &Prefs) -> String {
        let on = |on: bool| if on { "On" } else { "Off" }.to_owned();
        let everyone = |on: bool| if on { "Everyone" } else { "Nobody" }.to_owned();
        match self {
            Self::Notifications => on(prefs.content != NotificationSetting::Off),
            // While off, the GUI's select shows its first choice.
            Self::Content => CONTENT_CHOICES.iter().find(|(s, _)| *s == prefs.content).map_or(CONTENT_CHOICES[0].1, |(_, l)| l).to_owned(),
            Self::Sound => on(prefs.sound),
            Self::Bell => on(prefs.bell),
            Self::SeeNumber => everyone(prefs.number_shared),
            Self::FindNumber => everyone(prefs.number_discoverable),
            Self::Timer => format_timer_long(prefs.universal_timer),
            Self::Photos => on(prefs.auto_download.photos),
            Self::Videos => on(prefs.auto_download.videos),
            Self::Audio => on(prefs.auto_download.audio),
            Self::Documents => on(prefs.auto_download.documents),
            Self::IncomingCalls => on(prefs.incoming_calls),
            Self::AlwaysRelay => on(prefs.always_relay),
            Self::TimeFormat => prefs.time_format.label().to_owned(),
            _ => on(self.flag().is_some_and(|setting| prefs.flag(setting))),
        }
    }

    /// The account setting it is, if one.
    fn flag(self) -> Option<AccountSetting> {
        Some(match self {
            Self::MutedCalls => AccountSetting::NotifyCallsIfMuted,
            Self::MutedMentions => AccountSetting::NotifyMentionsIfMuted,
            Self::MutedReplies => AccountSetting::NotifyRepliesIfMuted,
            Self::ReadReceipts => AccountSetting::ReadReceipts,
            Self::TypingIndicators => AccountSetting::TypingIndicators,
            Self::SealedSender => AccountSetting::SealedSenderIndicators,
            Self::LinkPreviews => AccountSetting::LinkPreviews,
            Self::KeepMutedArchived => AccountSetting::KeepMutedChatsArchived,
            _ => return None,
        })
    }

    /// The GUI greys these out while notifications are off.
    pub fn disabled(self, prefs: &Prefs) -> bool {
        prefs.content == NotificationSetting::Off
            && matches!(self, Self::Content | Self::MutedCalls | Self::MutedMentions | Self::MutedReplies | Self::Sound)
    }
}

/// The list as shown.
#[derive(Debug, Default)]
pub struct SettingsView {
    pub cursor: usize,
    /// A question asked about the row at the cursor, and when: Enter again
    /// answers yes.
    pub asked: Option<(Item, &'static str, Instant)>,
    /// Something to say under the list (the GUI's toasts).
    pub note: Option<&'static str>,
}

impl SettingsView {
    pub fn item(&self) -> Item {
        ROWS[self.cursor.min(ROWS.len() - 1)].1
    }
}

fn flag_value(on: bool) -> &'static str {
    if on { "true" } else { "false" }
}

/// Desktop's confirmation before nobody can find us by number.
const NOT_DISCOVERABLE: &str =
    "Are you sure? If you change “Who can find me by number” to “Nobody” it will make it harder for people to find you on Signal. Enter again to change it.";
/// Desktop's `WhoCanFindMeReadOnlyToast`.
const FIND_READ_ONLY: &str = "To change this setting, set “Who can see my number” to “Nobody”.";

impl App {
    /// The settings read again (at start, and whenever the backend says
    /// they changed, here or on another device).
    /// The read waits behind this device's settings writes asked before
    /// it, so it sees them.
    pub(super) fn load_prefs(&mut self) {
        let db = self.backend.db().clone();
        let tx = self.tx.clone();
        let changes = self.prefs_changes;
        self.setting_job(Box::pin(async move {
            let _ = tx.send(Msg::Prefs(changes, Prefs::read(&db).await));
        }));
    }

    pub(super) fn on_prefs(&mut self, changes: u64, prefs: Prefs) {
        // Read before a change made since: what shows is newer. (An
        // account setting's change reads them again once the backend has
        // it, and this device's are saved as they show.)
        if changes != self.prefs_changes {
            return;
        }
        if !prefs.flag(AccountSetting::TypingIndicators) {
            self.typing.clear();
        }
        self.show_time_format(prefs.time_format);
        self.prefs = prefs;
    }

    /// `/settings`.
    pub(super) fn open_settings(&mut self) {
        self.later = None;
        self.settings = Some(SettingsView::default());
        self.load_prefs();
    }

    pub(super) fn on_settings_key(&mut self, key: KeyEvent) {
        let Some(view) = self.settings.as_mut() else { return };
        let asked = view.asked.take().filter(|(item, _, at)| *item == view.item() && at.elapsed() < NOTICE_SHOWN);
        view.note = None;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.settings = None,
            KeyCode::Up | KeyCode::Char('k') => view.cursor = view.cursor.checked_sub(1).unwrap_or(ROWS.len() - 1),
            KeyCode::Down | KeyCode::Char('j') => view.cursor = (view.cursor + 1) % ROWS.len(),
            KeyCode::Home => view.cursor = 0,
            KeyCode::End => view.cursor = ROWS.len() - 1,
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right | KeyCode::Char('l') => {
                let item = view.item();
                self.change(item, asked.is_some(), 1);
            }
            // To the rail, as from every tab's list, where it's drawn.
            KeyCode::Left | KeyCode::Char('h') if !self.rail_hits.is_empty() => self.focus_rail(),
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('-') => {
                let item = view.item();
                self.change(item, asked.is_some(), -1);
            }
            _ => {}
        }
    }

    /// Changes `item` as the GUI's control for it does; a choice steps
    /// `by` through its choices. `confirmed`: its question was answered.
    fn change(&mut self, item: Item, confirmed: bool, by: isize) {
        if item.disabled(&self.prefs) {
            return;
        }
        self.prefs_changes += 1;
        let prefs = &mut self.prefs;
        match item {
            Item::Notifications => {
                prefs.content =
                    if prefs.content == NotificationSetting::Off { NotificationSetting::NameAndMessage } else { NotificationSetting::Off };
                let value = prefs.content.as_setting();
                self.save_setting(NotificationSetting::KEY, value);
            }
            Item::Content => {
                let at = CONTENT_CHOICES.iter().position(|(s, _)| *s == prefs.content).unwrap_or(0) as isize;
                prefs.content = CONTENT_CHOICES[(at + by).rem_euclid(CONTENT_CHOICES.len() as isize) as usize].0;
                let value = prefs.content.as_setting();
                self.save_setting(NotificationSetting::KEY, value);
            }
            Item::Sound => {
                prefs.sound = !prefs.sound;
                let value = flag_value(prefs.sound);
                self.save_setting(SETTING_NOTIFICATION_SOUNDS, value);
            }
            Item::Bell => {
                prefs.bell = !prefs.bell;
                let value = flag_value(prefs.bell);
                self.save_setting(SETTING_TERMINAL_BELL, value);
            }
            // Everybody also makes us findable (the GUI's `set_number_shared`).
            Item::SeeNumber => {
                prefs.number_shared = !prefs.number_shared;
                if prefs.number_shared {
                    prefs.number_discoverable = true;
                }
                let everybody = prefs.number_shared;
                self.send(Command::SetPhoneNumberSharing(everybody));
            }
            Item::FindNumber if prefs.number_shared => {
                if let Some(view) = self.settings.as_mut() {
                    view.note = Some(FIND_READ_ONLY);
                }
            }
            Item::FindNumber if prefs.number_discoverable && !confirmed => {
                if let Some(view) = self.settings.as_mut() {
                    view.asked = Some((item, NOT_DISCOVERABLE, Instant::now()));
                }
            }
            Item::FindNumber => {
                prefs.number_discoverable = !prefs.number_discoverable;
                let on = prefs.number_discoverable;
                self.send(Command::SetPhoneNumberDiscoverable(on));
            }
            // The GUI's choices; a custom time set elsewhere steps from where
            // it would sort.
            Item::Timer => {
                let current = prefs.universal_timer;
                let at = TIMER_CHOICES.iter().position(|s| *s == current);
                let next = match at {
                    Some(at) => TIMER_CHOICES[(at as isize + by).rem_euclid(TIMER_CHOICES.len() as isize) as usize],
                    // Where it would sit among the choices (Off, then
                    // longest to shortest): forward is the next shorter one,
                    // back the next longer.
                    None => {
                        let len = TIMER_CHOICES.len() as isize;
                        let sits = TIMER_CHOICES[1..].iter().position(|s| *s < current).map_or(len, |i| i as isize + 1);
                        let at = if by > 0 { sits + by - 1 } else { sits + by };
                        TIMER_CHOICES[at.rem_euclid(len) as usize]
                    }
                };
                prefs.universal_timer = next;
                self.send(Command::SetUniversalExpireTimer(next));
            }
            Item::Photos | Item::Videos | Item::Audio | Item::Documents => {
                let choices = &mut prefs.auto_download;
                let on = match item {
                    Item::Photos => &mut choices.photos,
                    Item::Videos => &mut choices.videos,
                    Item::Audio => &mut choices.audio,
                    _ => &mut choices.documents,
                };
                *on = !*on;
                let choices = *choices;
                self.send(Command::SetAutoDownload(choices));
            }
            Item::IncomingCalls => {
                prefs.incoming_calls = !prefs.incoming_calls;
                let value = flag_value(prefs.incoming_calls);
                self.save_setting(signal_backend::SETTING_INCOMING_CALLS, value);
            }
            Item::AlwaysRelay => {
                prefs.always_relay = !prefs.always_relay;
                let value = flag_value(prefs.always_relay);
                self.save_setting(signal_backend::SETTING_ALWAYS_RELAY_CALLS, value);
            }
            // The GUI's choices in order; every time drawn after follows.
            Item::TimeFormat => {
                let at = TimeFormat::ALL.iter().position(|f| *f == prefs.time_format).unwrap_or(0) as isize;
                prefs.time_format = TimeFormat::ALL[(at + by).rem_euclid(TimeFormat::ALL.len() as isize) as usize];
                let format = prefs.time_format;
                self.show_time_format(format);
                self.save_setting(SETTING_TIME_FORMAT, format.as_setting());
            }
            _ => {
                let Some(setting) = item.flag() else { return };
                let on = !prefs.flag(setting);
                prefs.flags.insert(setting, on);
                if setting == AccountSetting::TypingIndicators && !on {
                    // Nobody's shown typing any more.
                    self.typing.clear();
                }
                self.send(Command::SetAccountSetting { setting, on });
            }
        }
    }

    /// Every time drawn from now on in `format`, the open chat's laid out
    /// again (Desktop redraws every time as the setting changes).
    fn show_time_format(&mut self, format: TimeFormat) {
        if signal_backend::time_format::shown_format() != format {
            signal_backend::time_format::set_shown(format);
            if let Some(chat) = self.chat.as_mut() {
                chat.changed();
            }
        }
    }

    /// One of this device's settings, saved as the GUI's `save_pref` does,
    /// but one at a time in the order they changed: a task per write, as
    /// the GUI spawns, can land two quick changes to one setting in either
    /// order and leave the older value saved.
    fn save_setting(&self, key: &'static str, value: &'static str) {
        let db = self.backend.db().clone();
        self.setting_job(Box::pin(async move {
            if let Err(error) = db.set_setting(key, value).await {
                tracing::warn!(%error, key, "couldn't save a setting");
            }
        }));
    }

    /// Runs `job` after every one asked before it.
    fn setting_job(&self, job: futures::future::BoxFuture<'static, ()>) {
        let jobs = self.setting_jobs.get_or_init(|| {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<futures::future::BoxFuture<'static, ()>>();
            drop(self.backend.spawn(async move {
                use futures::StreamExt;
                while let Some(job) = rx.next().await {
                    job.await;
                }
            }));
            tx
        });
        let _ = jobs.unbounded_send(job);
    }
}
