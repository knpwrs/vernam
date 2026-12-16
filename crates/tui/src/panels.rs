//! The boxes of `crate::panel` and the commands around them: which box
//! takes a key, what it shows, the backend's answers they wait on, and the
//! commands of `group`, `calls` and `safety` (children of `app` beside
//! this one). A key that does something the GUI asks about first asks in
//! the box, and the same key again does it.

use std::collections::HashMap;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use signal_backend::Event;
use signal_backend::group_actions::Confirmation;
use signal_store::ConversationId;

use super::{App, Msg, NOTICE_SHOWN};
use crate::panel::{self, Kind, Panel, Target, View};

/// What the commands here wait on, beside the box.
#[derive(Default)]
pub(crate) struct Extras {
    /// Who's in each group's call (their ACIs, a device each), and when
    /// that was asked, for the open group's note.
    pub(super) peeks: HashMap<ConversationId, (Vec<String>, Instant)>,
    /// When the open group's call was last asked about.
    pub(super) peeked: Option<(ConversationId, Instant)>,
    /// A `/join` link waiting to be read, to call once it is.
    pub(super) joining_link: Option<String>,
    /// A group link's preview, to join with `/join` again.
    pub(super) group_preview: Option<(signal_backend::GroupLinkPreview, Instant)>,
    /// A command's confirmation asked: the chat, the command, and when.
    asked: Option<(ConversationId, &'static str, Instant)>,
}

impl App {
    /// Runs one of the commands here: `None` when `name` isn't one, else
    /// whether it was done (false keeps it in the composer).
    pub(super) fn extra_command(&mut self, name: &str, rest: &str) -> Option<bool> {
        self.group_command(name, rest).or_else(|| self.call_command(name, rest)).or_else(|| self.safety_command(name, rest))
    }

    /// Opens a box, closing any other.
    pub(super) fn open_panel(&mut self, kind: Kind) {
        self.panel = Some(Panel::new(kind));
    }

    /// A key while a box is open.
    pub(super) fn on_panel_key(&mut self, key: KeyEvent) {
        let Some(view) = self.panel_view(80) else {
            self.panel = None;
            return;
        };
        let count = view.rows.iter().filter(|row| row.target.is_some()).count();
        let Some(panel) = self.panel.as_mut() else { return };
        panel.cursor = panel.cursor.min(count.saturating_sub(1));
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.close_panel();
                return;
            }
            // The call history is a tab: its rail is to the left.
            KeyCode::Left | KeyCode::Char('h') if matches!(panel.kind, Kind::Calls { .. }) => self.focus_rail(),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => panel.cursor = panel.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => panel.cursor = (panel.cursor + 1).min(count.saturating_sub(1)),
            KeyCode::PageUp | KeyCode::Home => panel.cursor = 0,
            KeyCode::PageDown | KeyCode::End => panel.cursor = count.saturating_sub(1),
            _ => {
                let target = view.rows.iter().filter_map(|row| row.target.clone()).nth(panel.cursor);
                let pressed = match key.code {
                    KeyCode::Enter => '\n',
                    KeyCode::Char(' ') => '\n',
                    KeyCode::Char(c) => c,
                    _ => return,
                };
                match &panel.kind {
                    Kind::Group { conversation, .. } => {
                        let conversation = conversation.clone();
                        self.on_group_key(conversation, pressed, target);
                    }
                    Kind::Calls { .. } => self.on_calls_key(pressed, target),
                    Kind::Safety { conversation, .. } => {
                        let conversation = conversation.clone();
                        self.on_safety_key(conversation, pressed);
                    }
                    Kind::Devices { .. } => self.on_devices_key(pressed, target),
                }
            }
        }
    }

    fn close_panel(&mut self) {
        if let Some(Panel { kind: Kind::Safety { .. }, .. }) = self.panel.take() {
            // As the GUI's safety number dialog does when it closes.
            self.send(signal_backend::Command::CancelKeyTransparency);
        }
    }

    /// What the open box shows, `width` columns inside; `None` when it has
    /// nothing to show (its group is gone).
    pub(crate) fn panel_view(&self, width: u16) -> Option<View> {
        let panel = self.panel.as_ref()?;
        let width = usize::from(width).saturating_sub(2);
        match &panel.kind {
            Kind::Group { conversation, names } => self.group_view(conversation, names, width),
            Kind::Calls { history, .. } => Some(self.calls_view(history.as_ref(), width)),
            Kind::Safety { name, number, .. } => Some(self.safety_view(name, number.as_ref(), width)),
            Kind::Devices { devices } => Some(self.devices_view(devices.as_ref())),
        }
    }

    /// Whether `key` on `target` was pressed a second time while the box
    /// asks `asked`; otherwise it asks, in the box and the status line.
    pub(super) fn panel_confirmed(&mut self, key: char, target: &Target, asked: &Confirmation) -> bool {
        let Some(panel) = self.panel.as_mut() else { return false };
        if panel.asked.as_ref().is_some_and(|(k, t, _, at)| *k == key && t == target && at.elapsed() < NOTICE_SHOWN) {
            panel.asked = None;
            return true;
        }
        let again = format!("Press {key} again to {}.", asked.ok.to_lowercase());
        let text = [asked.title.as_str(), asked.body.as_str(), again.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ");
        panel.asked = Some((key, target.clone(), text, Instant::now()));
        false
    }

    /// Whether `command` was confirmed for the open chat: asked already,
    /// while the question still shows. Otherwise it asks in the status
    /// line, saying `asked` and how to go on (`then`), as the chat
    /// commands do.
    pub(super) fn command_confirmed(&mut self, command: &'static str, asked: &Confirmation, then: &str) -> bool {
        let Some(id) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return false };
        if self.command_asked(command) {
            self.extras.asked = None;
            return true;
        }
        let text = [asked.title.as_str(), asked.body.as_str(), then].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ");
        self.say(text);
        self.extras.asked = Some((id, command, Instant::now()));
        false
    }

    /// Whether `command` was asked about for the open chat, and still shows.
    pub(super) fn command_asked(&self, command: &str) -> bool {
        let id = self.chat.as_ref().map(|chat| &chat.id);
        self.extras.asked.as_ref().is_some_and(|(chat, name, at)| Some(chat) == id && *name == command && at.elapsed() < NOTICE_SHOWN)
    }

    /// Runs `query` on the backend's runtime, then `then` with its result
    /// on the UI thread.
    pub(super) fn query_then<T, F>(&self, query: F, then: impl FnOnce(&mut App, T) + Send + 'static)
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        self.query(query, move |result| Msg::Run(Box::new(move |app: &mut App| then(app, result))));
    }

    /// The backend's answers the commands here wait on.
    pub(super) fn on_extra_event(&mut self, event: Event) {
        match event {
            Event::GroupPeek { .. }
            | Event::CallLinksChanged
            | Event::CallLinkCreated(_)
            | Event::CallLinkOpened(_)
            | Event::CallLinkRefused { .. }
            | Event::CallDevices(_) => self.on_call_event(event),
            Event::SafetyNumber { .. } => self.on_safety_event(event),
            Event::GroupLinkPreview(_) | Event::GroupOpened { .. } | Event::GroupLinkFailed { .. } => self.on_group_event(event),
            _ => {}
        }
    }

    /// Kept up to date while the app runs: the open group's call.
    pub(super) fn extras_tick(&mut self) {
        self.peek_open_group();
    }
}

/// Draws the Calls tab: the history in the chat list's place, as the GUI's
/// tab has it, and beside it the chosen call's details (a link's address,
/// its QR code) and keys, and a question waiting for its key again.
pub(crate) fn draw_calls(frame: &mut Frame, app: &App, list: Rect, pane: Rect, focused: bool) {
    use ratatui::style::{Color, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
    let Some(view) = app.panel_view(pane.width.saturating_sub(2)) else { return };
    let Some(open) = app.panel.as_ref() else { return };
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(crate::ui::border(focused)).title(" Calls ");
    let inner = block.inner(list);
    frame.render_widget(block, list);
    let room = inner.height as usize;
    let chosen = view.rows.iter().enumerate().filter(|(_, row)| row.target.is_some()).nth(open.cursor).map(|(ix, _)| ix);
    // The first row shown so that the chosen one's lines are in sight.
    let height = |row: &panel::Row| if row.detail.is_some() { 2 } else { 1 };
    let mut first = 0;
    if let Some(chosen) = chosen {
        while first < chosen && view.rows[first..=chosen].iter().map(height).sum::<usize>() > room {
            first += 1;
        }
    }
    let highlight = if focused { crate::ui::HIGHLIGHT } else { crate::ui::HIGHLIGHT_UNFOCUSED };
    let lines: Vec<Line> = view
        .rows
        .into_iter()
        .enumerate()
        .skip(first)
        .take(room)
        .flat_map(|(ix, row)| {
            let lines = match row.detail {
                Some((first, second)) => vec![first, second],
                None => vec![row.line],
            };
            lines.into_iter().map(move |line| {
                let line = Line::from([vec![Span::raw(" ")], line.spans].concat());
                if Some(ix) == chosen { line.style(Style::default().bg(highlight)) } else { line }
            })
        })
        .take(room)
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);

    // Beside it: the details, the question, then the keys.
    let pane = Rect { x: pane.x + 2, width: pane.width.saturating_sub(4), y: pane.y + 1, height: pane.height.saturating_sub(1) };
    // The QR code last, where there's room for it, so it never pushes the
    // question or the keys out of sight.
    let mut lines: Vec<Line> = view.footer.into_iter().map(|row| row.line).collect();
    if let Some((.., text, at)) = open.asked.as_ref()
        && at.elapsed() < NOTICE_SHOWN
    {
        lines.push(Line::default());
        lines.extend(panel::wrap(text, pane.width.into()).into_iter().map(|line| Line::from(Span::styled(line, Style::default().fg(Color::Yellow)))));
    }
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.extend(view.hint.split(" · ").map(|key| Line::from(Span::styled(key.to_owned(), panel::muted()))));
    lines.push(Line::from(Span::styled("h ←  the tabs", panel::muted())));
    if let Some(qr) = view.qr
        && qr.first().map_or(0, |line| line.spans.len()) as u16 <= pane.width
        && lines.iter().map(|line| line.width().max(1).div_ceil(pane.width.max(1).into())).sum::<usize>() + qr.len() + 1 <= pane.height.into()
    {
        lines.push(Line::default());
        lines.extend(qr);
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), pane);
}

/// Draws the open box over the screen (the call history is a tab instead).
pub(crate) fn draw(frame: &mut Frame, app: &App) {
    if app.calls_open() {
        return;
    }
    let area = crate::ui::beside_rail(frame);
    let Some(view) = app.panel_view(panel::inner_width(area)) else { return };
    let Some(open) = app.panel.as_ref() else { return };
    let asking = open.asked.as_ref().filter(|(.., at)| at.elapsed() < NOTICE_SHOWN).map(|(_, _, text, _)| text.as_str());
    panel::draw(frame, ratatui::layout::Rect { height: area.height.saturating_sub(1), ..area }, view, open.cursor, asking);
}
