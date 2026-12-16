//! Calls beyond calling the open chat, as the GUI's Calls tab
//! (`views::calls`), lobby (`views::call`) and call settings show them:
//! `/history`, the call history with calling back and joining links;
//! `/createlink` to make a call link; `/join` with a call link (or a group
//! link); `/devices` for the camera, microphone and speakers; and whether
//! a call is going on in the open group, which the chat's title says, as
//! the GUI's lobby does. Words are `signal_backend::call_text`'s.

use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use signal_backend::call_text;
use signal_backend::{CallDevices, Command, Device, DeviceKind, Event};
use signal_store::{AdhocCallStatus, CallLink, CallLinkRestrictions, ConversationId, Notice};

use super::App;
use crate::panel::{self, Kind, Row, Target, View};

/// How many calls the history shows (the GUI's).
const LIMIT: u32 = 200;

/// How often a group's call is asked about again while the chat's open
/// and a call was going on, to see it end. A call starting shows by its
/// notice, which asks again at once.
const PEEK_EVERY: Duration = Duration::from_secs(60);

impl App {
    pub(super) fn call_command(&mut self, name: &str, rest: &str) -> Option<bool> {
        let done = match name {
            "history" => self.open_calls(None),
            "createlink" => {
                self.say("Creating a call link…");
                self.send(Command::CreateCallLink);
                true
            }
            "join" => return Some(self.join(rest)),
            "devices" => {
                self.open_panel(Kind::Devices { devices: None });
                self.send(Command::LoadCallDevices);
                true
            }
            _ => return None,
        };
        Some(done)
    }

    /// `/history`: the call history in a box, as the GUI's Calls tab, which
    /// marks it read on sight. `select`: a row to choose once it's read.
    pub(super) fn open_calls(&mut self, select: Option<Target>) -> bool {
        // It's the tab shown, not hidden under another.
        self.later = None;
        self.stories = None;
        self.settings = None;
        self.open_panel(Kind::Calls { history: None, select });
        self.send(Command::MarkCallsRead { conversation: None });
        self.load_calls();
        true
    }

    fn load_calls(&mut self) {
        let db = self.backend.db().clone();
        self.query_then(
            async move {
                Ok::<_, signal_store::Error>((db.call_history(LIMIT).await?, db.adhoc_call_history(LIMIT).await?, db.call_links().await?))
            },
            |app, loaded| {
                let loaded = match loaded {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        tracing::warn!(%error, "couldn't read the call history");
                        return app.say("Couldn't read the call history");
                    }
                };
                let Some(panel) = app.panel.as_mut() else { return };
                let Kind::Calls { history, select } = &mut panel.kind else { return };
                *history = Some(loaded);
                let Some(select) = select.take() else { return };
                if let Some(index) = app.panel_view(80).and_then(|view| view.rows.iter().filter_map(|row| row.target.clone()).position(|t| t == select))
                    && let Some(panel) = app.panel.as_mut()
                {
                    panel.cursor = index;
                }
            },
        );
    }

    /// The history's rows: chats' calls, and each link's latest call,
    /// newest first, as the GUI's list.
    pub(super) fn calls_view(&self, history: Option<&(Vec<signal_store::Message>, Vec<signal_store::AdhocCall>, Vec<CallLink>)>, width: usize) -> View {
        let muted = panel::muted();
        let Some((calls, adhoc, links)) = history else {
            return View { title: "Calls".into(), rows: vec![Row::text("Loading…", muted)], hint: "Esc chats".into(), footer: Vec::new(), qr: None };
        };
        let name = |sid: &str| self.conversation(&ConversationId::direct(sid)).map(|c| c.title.clone()).unwrap_or_default();
        // When, the title, what happened, missed, the row.
        let mut found: Vec<(i64, String, String, bool, Target)> = calls
            .iter()
            .filter_map(|call| {
                let chat = self.conversation(&call.conversation_id)?;
                let (text, missed, video) = call_text::history_words(call.notice.as_ref()?, name)?;
                Some((call.sent_at, chat.title.clone(), text, missed, Target::ChatCall(chat.id.clone(), video)))
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        for call in adhoc {
            let Some(link) = links.iter().find(|l| l.room_id == call.room_id) else { continue };
            if seen.insert(call.room_id.clone()) {
                found.push((call.at, call_text::link_title(Some(link)), "Call link".into(), false, Target::CallLink(call.room_id.clone())));
            }
        }
        found.sort_by_key(|(at, ..)| std::cmp::Reverse(*at));
        let mut rows: Vec<Row> = found
            .into_iter()
            .map(|(at, title, text, missed, target)| {
                let style = if missed { Style::default().fg(Color::Red) } else { muted };
                let time = crate::ui::short_time(at);
                let line = Line::from(vec![Span::styled(format!("{time:>6}  "), muted), Span::raw(title.clone()), Span::styled(format!("  {text}"), style)]);
                // The GUI's list: the name and the time, then what happened.
                let detail = (Line::from(vec![Span::raw(title), Span::styled(format!("  {time}"), muted)]), Line::from(Span::styled(text, style)));
                Row { detail: Some(detail), ..Row::choice(line, target) }
            })
            .collect();
        if rows.is_empty() {
            rows.push(Row::text("No calls", Style::default()));
            rows.push(Row::text("Recent calls will appear here.", muted));
        }
        let cursor = self.panel.as_ref().map_or(0, |p| p.cursor);
        let chosen = rows.iter().filter_map(|row| row.target.as_ref()).nth(cursor).or_else(|| rows.iter().filter_map(|row| row.target.as_ref()).last());
        let mut footer = Vec::new();
        let mut qr = None;
        let hint = match chosen {
            Some(Target::ChatCall(id, _)) if id.as_group().is_some() => "Enter call · m message · c clear history · Esc chats".to_owned(),
            Some(Target::ChatCall(..)) => "Enter call back · m message · c clear history · Esc chats".to_owned(),
            Some(Target::CallLink(room)) => {
                let link = links.iter().find(|l| l.room_id == *room);
                let admin = link.is_some_and(CallLink::is_admin);
                let url = link.and_then(|l| signal_backend::call_link_url(&l.root_key)).unwrap_or_default();
                // The GUI's link details.
                footer.push(Row::heading(call_text::link_title(link)));
                footer.extend(panel::paragraph(&url, width, muted));
                let through = adhoc.iter().filter(|c| c.room_id == *room && c.status != AdhocCallStatus::Pending).count();
                if through > 0 {
                    footer.push(Row::text(call_text::calls_through_link(through), muted));
                }
                if admin {
                    let approval = link.is_some_and(|l| l.restrictions == CallLinkRestrictions::AdminApproval);
                    footer.push(Row::text(format!("Require admin approval: {}", if approval { "On" } else { "Off" }), muted));
                }
                qr = crate::link::qr_lines(&url);
                let delete = if admin { "x delete link · a approval" } else { "x remove" };
                format!("Enter join · {delete} · c clear history · Esc chats")
            }
            _ => "c clear history · Esc chats".to_owned(),
        };
        View { title: "Calls".into(), rows, hint, footer, qr }
    }

    pub(super) fn on_calls_key(&mut self, key: char, target: Option<Target>) {
        let links = match self.panel.as_ref().map(|p| &p.kind) {
            Some(Kind::Calls { history: Some((_, _, links)), .. }) => links.clone(),
            _ => return,
        };
        match (target, key) {
            // The GUI's details: call (back), or message.
            (Some(Target::ChatCall(id, video)), '\n') => {
                self.panel = None;
                self.open_found_chat(id, None);
                self.start_call(video);
            }
            (Some(Target::ChatCall(id, _)), 'm') => {
                self.panel = None;
                self.open_found_chat(id, None);
            }
            (Some(Target::CallLink(room)), '\n') => {
                self.panel = None;
                self.call_link(&room);
            }
            (Some(target @ Target::CallLink(_)), 'x') => {
                let Target::CallLink(room) = &target else { return };
                if self.in_link_call(room) {
                    return self.say("Leave the call first");
                }
                let admin = links.iter().find(|l| l.room_id == *room).is_some_and(CallLink::is_admin);
                if self.panel_confirmed('x', &target, &call_text::delete_link(admin)) {
                    self.send(Command::DeleteCallLink { room_id: room.clone() });
                }
            }
            (Some(Target::CallLink(room)), 'a') => {
                let Some(link) = links.iter().find(|l| l.room_id == room && l.is_admin()) else { return };
                // As the GUI's switch, not while that call is on.
                if self.in_link_call(&room) {
                    return self.say("Leave the call first");
                }
                let restrictions = if link.restrictions == CallLinkRestrictions::AdminApproval {
                    CallLinkRestrictions::None
                } else {
                    CallLinkRestrictions::AdminApproval
                };
                self.send(Command::UpdateCallLink { room_id: room, name: None, restrictions: Some(restrictions) });
            }
            (target, 'c') => {
                // On whatever row: the history's own confirmation.
                let target = target.unwrap_or(Target::CallLink(String::new()));
                let asked = call_text::clear_history(links.iter().any(CallLink::is_admin));
                if self.panel_confirmed('c', &target, &asked) {
                    self.send(Command::ClearCallHistory);
                }
            }
            _ => {}
        }
    }

    fn in_link_call(&self, room: &str) -> bool {
        self.call.as_ref().is_some_and(|c| c.conversation.as_call_link() == Some(room))
    }

    /// Joins a link's call. Unlike the GUI's lobby, which starts with the
    /// camera on and shows it before joining, our camera starts off: the
    /// terminal has no lobby to show it in first (`v` turns it on).
    fn call_link(&mut self, room: &str) {
        if self.call.is_some() {
            self.call_shown = true;
            return;
        }
        // As `start_call`: no call while a voice message records.
        if self.voice.recording_live() {
            return self.say("Not while a voice message is recording");
        }
        self.call_audio = true;
        self.call_video = false;
        self.send(Command::StartCall { conversation: ConversationId::call_link(room), video: false });
    }

    /// `/join <link>`: a call link's call, or a group by its link.
    fn join(&mut self, url: &str) -> bool {
        let url = url.trim();
        if url.is_empty() {
            self.say("/join <call link or group link>");
            return false;
        }
        if signal_backend::group_admin::is_group_link(url) {
            return self.join_group_link(url);
        }
        if signal_backend::parse_call_link(url).is_none() {
            self.say("That isn't a call link or a group link");
            return false;
        }
        self.say("Opening the call link…");
        self.extras.joining_link = Some(url.to_owned());
        self.send(Command::OpenCallLink { url: url.to_owned() });
        true
    }

    /// The devices' rows: each kind's, the one used marked (the first when
    /// none was chosen, as the GUI shows).
    pub(super) fn devices_view(&self, devices: Option<&CallDevices>) -> View {
        let hint = "Enter use · Esc close".to_owned();
        let Some(current) = devices else {
            return View { title: "Call devices".into(), rows: vec![Row::text("Loading devices…", panel::muted())], hint, footer: Vec::new(), qr: None };
        };
        let mut rows = Vec::new();
        let mut section = |title: &str, kind: DeviceKind, list: &[Device], chosen: &Option<String>| {
            if !rows.is_empty() {
                rows.push(Row::blank());
            }
            rows.push(Row::heading(title));
            if list.is_empty() {
                rows.push(Row::text("No devices available", panel::muted()));
            }
            let chosen = chosen.as_ref().filter(|c| list.iter().any(|d| d.id == **c)).or(list.first().map(|d| &d.id));
            for device in list {
                let on = chosen == Some(&device.id);
                let line = Line::from(vec![Span::styled(if on { "● " } else { "○ " }, Style::default().fg(Color::Cyan)), Span::raw(device.name.clone())]);
                rows.push(Row::choice(line, Target::Device(kind, device.id.clone())));
            }
        };
        section("Video", DeviceKind::Camera, &current.devices.cameras, &current.camera);
        section("Microphone", DeviceKind::Microphone, &current.devices.microphones, &current.microphone);
        section("Speakers", DeviceKind::Speaker, &current.devices.speakers, &current.speaker);
        View { title: "Call devices".into(), rows, hint, footer: Vec::new(), qr: None }
    }

    pub(super) fn on_devices_key(&mut self, key: char, target: Option<Target>) {
        let Some(Target::Device(kind, id)) = target else { return };
        if key != '\n' {
            return;
        }
        // Marked at once; the backend's answer says it again.
        if let Some(panel) = self.panel.as_mut()
            && let Kind::Devices { devices: Some(devices) } = &mut panel.kind
        {
            let chosen = match kind {
                DeviceKind::Camera => &mut devices.camera,
                DeviceKind::Microphone => &mut devices.microphone,
                DeviceKind::Speaker => &mut devices.speaker,
            };
            *chosen = Some(id.clone());
        }
        self.send(Command::SetCallDevice { kind, id });
    }

    /// Asks who's in the open group's call: when it opens, when a call
    /// notice newer than the last ask comes, and while one was going on.
    pub(super) fn peek_open_group(&mut self) {
        let Some(chat) = self.open_conversation() else { return };
        if chat.id.as_group().is_none() || !chat.accepted || chat.blocked || chat.left || chat.ended {
            return;
        }
        let id = chat.id.clone();
        let asked = self.extras.peeked.as_ref().filter(|(at, _)| *at == id).map(|(_, when)| *when);
        let busy = self.extras.peeks.get(&id).is_some_and(|(users, _)| !users.is_empty());
        let since_ms = asked.map(|when| chrono::Utc::now().timestamp_millis() - when.elapsed().as_millis() as i64);
        let new_notice = since_ms.is_some_and(|since| {
            self.chat.as_ref().is_some_and(|open| {
                open.messages.iter().rev().take(5).any(|m| matches!(m.notice, Some(Notice::GroupCall { .. })) && m.sent_at > since)
            })
        });
        let due = match asked {
            None => true,
            Some(when) => new_notice || (busy && when.elapsed() >= PEEK_EVERY),
        };
        if due {
            self.extras.peeked = Some((id.clone(), Instant::now()));
            self.send(Command::PeekGroupCall { conversation: id });
        }
    }

    /// What the open group's title says of its call: who's in it, and how
    /// to join, as the GUI's lobby says; none while we're in it.
    pub(crate) fn group_call_note(&self) -> Option<String> {
        let chat = self.chat.as_ref()?;
        if self.call.as_ref().is_some_and(|call| call.conversation == chat.id) {
            return None;
        }
        let (users, _) = self.extras.peeks.get(&chat.id)?;
        let here = call_text::others_in_call(users, &self.me());
        if here.is_empty() {
            return None;
        }
        let names: Vec<String> = here.iter().map(|aci| self.name_of(aci, &Default::default())).collect();
        Some(format!("{} · /call to join", call_text::in_this_call(&names)))
    }

    pub(super) fn on_call_event(&mut self, event: Event) {
        match event {
            Event::GroupPeek { conversation, users } => {
                self.extras.peeks.insert(conversation, (users, Instant::now()));
                // Only the open chat's is kept.
                let open = self.chat.as_ref().map(|c| c.id.clone());
                self.extras.peeks.retain(|id, _| Some(id) == open.as_ref());
            }
            Event::CallLinksChanged => {
                if matches!(self.panel.as_ref().map(|p| &p.kind), Some(Kind::Calls { .. })) {
                    self.load_calls();
                }
            }
            // Its details, as the GUI opens them.
            // Not over a story being viewed or written, a dialog, or a
            // question waiting: it's in the history for later.
            Event::CallLinkCreated(room) => {
                self.say("Call link created");
                if self.rail_free() {
                    self.open_calls(Some(Target::CallLink(room)));
                }
            }
            Event::CallLinkOpened(room) => {
                if self.extras.joining_link.take().is_some() {
                    self.call_link(&room);
                }
            }
            Event::CallLinkRefused { removed } => {
                self.say(if removed { "Someone has removed you from the call." } else { "Your request to join this call has been denied." })
            }
            Event::CallDevices(devices) => {
                if let Some(panel) = self.panel.as_mut()
                    && let Kind::Devices { devices: shown } = &mut panel.kind
                {
                    *shown = Some(devices);
                }
            }
            _ => {}
        }
    }
}
