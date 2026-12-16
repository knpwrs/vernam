//! What the app is doing, told to the terminal through the Program Status
//! Protocol (OSC 7501, Rex's: superlogical.com/rex/docs/build/program-status),
//! so a tab in the background can show that a call is ringing, a link waits
//! for the phone, or messages came. The GUI has the Dock's badge and the
//! notification center for this; a terminal program has its tab.
//!
//! Two records: the root one for the app (opening, linking, syncing, a
//! call, a voice message recording, else idle), and `vernam.messages`, `done`
//! while a new message's notification hasn't been seen. The terminal
//! ignores the sequence if it doesn't know it (the protocol requires that
//! of terminals), so it's always sent, and only when a record changes.
//!
//! Messages and names in a report follow Settings › Notifications › Show,
//! as the notifications do: with "No name or message" or notifications
//! off, no one is named.

use base64::Engine as _;
use signal_backend::notifications::NotificationSetting;

use super::{App, Screen};

/// The program's id in every report.
const APP: &str = "vernam";
/// The record for unseen messages: an id only this app uses, since ids
/// belong to the terminal and the startup and quitting clears would take
/// another program's `messages` with it.
pub const MESSAGES: &str = "vernam.messages";
/// The protocol's cap on a decoded `msg`.
const MAX_MSG: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Blocked => "blocked",
            State::Error => "error",
        }
    }
}

/// One record's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    /// With `Blocked`: `auth` for linking.
    pub kind: Option<&'static str>,
    /// 0 to 100, with `Working`.
    pub progress: Option<u8>,
    pub msg: Option<String>,
}

impl Report {
    fn new(state: State, msg: impl Into<String>) -> Self {
        Self { state, kind: None, progress: None, msg: Some(msg.into()) }
    }

    fn idle() -> Self {
        Self { state: State::Idle, kind: None, progress: None, msg: None }
    }

    /// The sequence for the record `id` (`None`: the root one).
    pub fn escape(&self, id: Option<&str>) -> String {
        let mut body = format!("state={}:app={APP}", self.state.name());
        if let Some(id) = id {
            body.push_str(&format!(":id={id}"));
        }
        if let Some(kind) = self.kind {
            body.push_str(&format!(":kind={kind}"));
        }
        if let Some(progress) = self.progress {
            body.push_str(&format!(":progress={}", progress.min(100)));
        }
        if let Some(msg) = self.msg.as_deref().map(clean).filter(|msg| !msg.is_empty()) {
            body.push_str(&format!(":msg={}", base64::engine::general_purpose::STANDARD.encode(msg)));
        }
        format!("\x1b]7501;{body}\x1b\\")
    }
}

/// Removes the record `id`.
pub fn clear(id: &str) -> String {
    format!("\x1b]7501;state=clear:id={id}\x1b\\")
}

/// On quitting: the messages record goes, and the root one is idle (the
/// terminal drops it with the process; a clear without an id would take
/// every record on the terminal, not only ours).
pub fn quitting() -> String {
    format!("{}{}", clear(MESSAGES), Report::idle().escape(None))
}

/// One line the protocol accepts: a terminal discards a report whose text
/// holds a control character, or whose text is over its cap. Invisible
/// formatting (bidi overrides) goes too, as the GUI's file names do.
fn clean(text: &str) -> String {
    let line: String = text
        .chars()
        .filter(|c| !matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.trim();
    if line.len() <= MAX_MSG {
        return line.to_owned();
    }
    let mut end = MAX_MSG - '…'.len_utf8();
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// The records as last sent, to send only what changed.
#[derive(Debug, Default)]
pub struct Sent {
    root: Option<Report>,
    /// `None` until the first update: a messages record a crashed run left
    /// on the terminal (`done` outlives its process) is cleared then.
    messages: Option<Option<Report>>,
}

impl Sent {
    /// The sequences that bring the terminal up to `root` and `messages`.
    pub fn update(&mut self, root: Report, messages: Option<Report>) -> String {
        let mut out = String::new();
        if self.root.as_ref() != Some(&root) {
            out.push_str(&root.escape(None));
            self.root = Some(root);
        }
        if self.messages.as_ref() != Some(&messages) {
            match &messages {
                Some(report) => out.push_str(&report.escape(Some(MESSAGES))),
                None => out.push_str(&clear(MESSAGES)),
            }
            self.messages = Some(messages);
        }
        out
    }
}

impl App {
    /// Whether names and messages may be shown outside the app.
    fn names_shown(&self) -> bool {
        matches!(self.prefs.content, NotificationSetting::NameAndMessage | NotificationSetting::NameOnly)
    }

    /// The root record: what the app is doing.
    pub fn status(&self) -> Report {
        match &self.screen {
            Screen::Starting => return Report::new(State::Working, "Opening"),
            Screen::Link { error: Some(error), .. } => return Report::new(State::Error, format!("Couldn't link: {error}")),
            Screen::Link { url: None, .. } => return Report::new(State::Working, "Getting a code to link"),
            Screen::Link { url: Some(_), .. } => {
                return Report { kind: Some("auth"), ..Report::new(State::Blocked, "Scan the code with Signal on your phone to link") };
            }
            Screen::Main => {}
        }
        if let Some(call) = &self.call {
            let named = |what: &str| {
                let name = crate::ui::call_name(self);
                if self.names_shown() { format!("{what} {name}") } else { what.trim_end_matches(" from").trim_end_matches(" with").to_owned() }
            };
            if self.ringing() {
                let what = if call.video { "Incoming video call from" } else { "Incoming call from" };
                return Report::new(State::Blocked, named(what));
            }
            return Report::new(State::Working, named("In a call with"));
        }
        if let Some(progress) = self.syncing_history() {
            let (fraction, hint) = crate::ui::history_hint(progress);
            let percent = fraction.map(|f| (f * 100.).round() as u8);
            return Report { progress: percent, ..Report::new(State::Working, format!("Syncing messages: {hint}")) };
        }
        if let Some(catch_up) = &self.catching_up {
            let percent = catch_up.fraction().map(|f| (f * 100.).round() as u8);
            return Report { progress: percent, ..Report::new(State::Working, "Loading messages") };
        }
        if self.voice.recording_live() {
            return Report::new(State::Working, "Recording a voice message");
        }
        Report::idle()
    }

    /// The `vernam.messages` record: the newest notification not yet seen.
    pub fn messages_status(&self) -> Option<Report> {
        self.notify.unseen.as_ref().map(|unseen| {
            let (count, newest) = (unseen.count, &unseen.newest);
            let msg = if count > 1 { format!("{count} new messages. Newest: {newest}") } else { newest.clone() };
            Report::new(State::Done, msg)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(escape: &str, key: &str) -> Option<String> {
        let body = escape.strip_prefix("\x1b]7501;")?.strip_suffix("\x1b\\")?;
        let value = body.split(':').find_map(|pair| pair.strip_prefix(&format!("{key}=")))?;
        Some(String::from_utf8(base64::engine::general_purpose::STANDARD.decode(value).ok()?).ok()?)
    }

    #[test]
    fn reports_are_one_line_of_base64() {
        let report = Report { kind: Some("auth"), progress: Some(140), ..Report::new(State::Blocked, "Ana:\nhi\x1b]0;x\x07 \u{202E}there") };
        let escape = report.escape(None);
        assert!(escape.starts_with("\x1b]7501;state=blocked:app=vernam:kind=auth:progress=100:msg="), "{escape:?}");
        assert_eq!(decoded(&escape, "msg").as_deref(), Some("Ana: hi ]0;x  there"));
        assert!(Report::idle().escape(Some(MESSAGES)).ends_with("state=idle:app=vernam:id=vernam.messages\x1b\\"));
        // Over the cap, cut on a character, so the report isn't discarded.
        let long = Report::new(State::Done, "é".repeat(MAX_MSG));
        let msg = decoded(&long.escape(None), "msg").unwrap();
        assert!(msg.len() <= MAX_MSG && msg.ends_with('…'));
    }

    #[test]
    fn only_changes_are_sent() {
        let mut sent = Sent::default();
        // The first clears what a crashed run may have left.
        let first = sent.update(Report::idle(), None);
        assert_eq!(first, "\x1b]7501;state=idle:app=vernam\x1b\\\x1b]7501;state=clear:id=vernam.messages\x1b\\");
        assert_eq!(sent.update(Report::idle(), None), "");
        let new = Report::new(State::Done, "Ana: hi");
        assert!(sent.update(Report::idle(), Some(new.clone())).contains(":id=vernam.messages:msg="));
        assert_eq!(sent.update(Report::idle(), Some(new)), "");
        assert_eq!(sent.update(Report::idle(), None), "\x1b]7501;state=clear:id=vernam.messages\x1b\\");
    }
}
