//! Boxes over the chat for what the GUI shows in a dialog or a tab of its
//! own: a group's settings and members (`/group`), the call history
//! (`/history`), a safety number (`/safety`) and the call devices
//! (`/devices`). Each is a list of rows, some of which can be chosen with
//! ↑↓; what a key does to the chosen row is the app's (`app::group`,
//! `app::calls`, `app::safety`). Drawing is here.

use std::collections::HashMap;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use signal_backend::group_actions::PermissionKind;
use signal_backend::{CallDevices, DeviceKind, SafetyNumber};
use signal_store::{AdhocCall, CallLink, ConversationId, Message};
use unicode_width::UnicodeWidthStr as _;

/// An open box, the row chosen, and a confirmation it's asking.
pub struct Panel {
    pub kind: Kind,
    /// Which of the rows that can be chosen is.
    pub cursor: usize,
    /// A key pressed once on a row, waiting to be pressed again: the key,
    /// the row, what it asks, and when.
    pub asked: Option<(char, Target, String, Instant)>,
}

impl Panel {
    pub fn new(kind: Kind) -> Self {
        Self { kind, cursor: 0, asked: None }
    }
}

/// What a box shows.
pub enum Kind {
    /// A group's settings: `names` for the people its rows name who aren't
    /// in the open chat's names (requests, invitations).
    Group { conversation: ConversationId, names: HashMap<String, String> },
    /// The call history: chats' calls and call links' (`None` until
    /// read), and a row to choose once it's read.
    Calls { history: Option<(Vec<Message>, Vec<AdhocCall>, Vec<CallLink>)>, select: Option<Target> },
    /// Someone's safety number, once it's computed.
    Safety { conversation: ConversationId, name: String, number: Option<Result<SafetyNumber, String>> },
    /// The call devices, once listed.
    Devices { devices: Option<CallDevices> },
}

/// A row that can be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Member(String),
    Request(String),
    /// Invitations (service ids): one of ours, or all those someone sent.
    Invite(Vec<String>),
    GroupLink,
    Permission(PermissionKind),
    /// A chat's call: the chat, and whether it was a video call.
    ChatCall(ConversationId, bool),
    /// A call link, by room id.
    CallLink(String),
    Device(DeviceKind, String),
}

pub struct Row {
    pub line: Line<'static>,
    pub target: Option<Target>,
    /// For the call history's list, narrower than a box: a second line,
    /// with `line` shorter.
    pub detail: Option<(Line<'static>, Line<'static>)>,
}

impl Row {
    pub fn text(text: impl Into<String>, style: Style) -> Self {
        Self { line: Line::from(Span::styled(text.into(), style)), target: None, detail: None }
    }

    pub fn blank() -> Self {
        Self { line: Line::from(""), target: None, detail: None }
    }

    pub fn heading(text: impl Into<String>) -> Self {
        Self::text(text, Style::default().add_modifier(Modifier::BOLD))
    }

    pub fn choice(line: Line<'static>, target: Target) -> Self {
        Self { line, target: Some(target), detail: None }
    }
}

/// What to draw: the title, the rows, the keys for the chosen row, and
/// under the rows, more about the chosen one and a picture (a QR code) if
/// there's room.
pub struct View {
    pub title: String,
    pub rows: Vec<Row>,
    pub hint: String,
    pub footer: Vec<Row>,
    pub qr: Option<Vec<Line<'static>>>,
}

/// Lines of `text` at most `width` wide, broken between words (or within
/// a word longer than a line).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_owned();
        while word.width() > width {
            let cut = word.char_indices().map(|(i, _)| i).take_while(|&i| word[..i].width() <= width).last().unwrap_or(1).max(1);
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            lines.push(word[..cut].to_owned());
            word = word[cut..].to_owned();
        }
        if !line.is_empty() && line.width() + 1 + word.width() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Rows of `text`, wrapped to `width`, in `style`.
pub fn paragraph(text: &str, width: usize, style: Style) -> Vec<Row> {
    wrap(text, width).into_iter().map(|line| Row::text(line, style)).collect()
}

/// The box's inner width for a screen `area` wide.
pub fn inner_width(area: Rect) -> u16 {
    area.width.saturating_sub(4).min(96).saturating_sub(2)
}

pub fn muted() -> Style {
    Style::default().fg(Color::Indexed(246))
}

/// Draws `view` over `area`, with the `cursor`-th row that can be chosen
/// highlighted and scrolled into sight, and `asking` (a confirmation)
/// under the rows.
pub fn draw(frame: &mut Frame, area: Rect, view: View, cursor: usize, asking: Option<&str>) {
    let width = inner_width(area) + 2;
    let asking: Vec<String> = asking.map(|text| wrap(text, width.saturating_sub(2).into())).unwrap_or_default();
    let qr_size = view.qr.as_ref().map(|qr| (qr.first().map_or(0, |line| line.spans.len()) as u16, qr.len() as u16));
    let footer = view.footer.len() as u16 + u16::from(!view.footer.is_empty());
    let extra = if asking.is_empty() { 0 } else { asking.len() as u16 + 1 } + footer;
    let wanted = view.rows.len() as u16 + extra + 2;
    let qr_fits = qr_size.is_some_and(|(w, h)| w + 2 <= width && wanted + h + 1 <= area.height);
    let height = (wanted + if qr_fits { qr_size.map_or(0, |(_, h)| h + 1) } else { 0 }).min(area.height);
    let rect = Rect { x: area.x + (area.width.saturating_sub(width)) / 2, y: area.y + (area.height.saturating_sub(height)) / 2, width, height };
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Line::from(Span::styled(format!(" {} ", view.title), Style::default().add_modifier(Modifier::BOLD))))
        .title_bottom(Line::from(Span::styled(format!(" {} ", view.hint), Style::default().fg(Color::DarkGray))).right_aligned());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let qr_rows = if qr_fits { qr_size.map_or(0, |(_, h)| h + 1) } else { 0 };
    let room = inner.height.saturating_sub(extra + qr_rows) as usize;
    // The chosen row, and the first row shown so that it's in sight.
    let chosen = view.rows.iter().enumerate().filter(|(_, row)| row.target.is_some()).nth(cursor).map(|(ix, _)| ix);
    let first = chosen.map_or(0, |ix| (ix + 1).saturating_sub(room));
    let lines: Vec<Line> = view
        .rows
        .into_iter()
        .enumerate()
        .skip(first)
        .take(room)
        .map(|(ix, row)| {
            let on = Some(ix) == chosen;
            let marker = Span::styled(if on { "▸ " } else { "  " }, Style::default().fg(Color::Cyan));
            let mut spans = vec![marker];
            spans.extend(row.line.spans);
            let line = Line::from(spans);
            if on { line.style(Style::default().bg(Color::Indexed(238))) } else { line }
        })
        .collect();
    let list = Rect { height: room as u16, ..inner };
    frame.render_widget(Paragraph::new(lines), list);
    let mut y = inner.y + room as u16;
    if footer > 0 {
        let lines: Vec<Line> = view.footer.into_iter().map(|row| Line::from([vec![Span::raw("  ")], row.line.spans].concat())).collect();
        let height = footer.min(inner.height.saturating_sub(y - inner.y));
        frame.render_widget(Paragraph::new(lines), Rect { x: inner.x, y: y + 1, width: inner.width, height: height.saturating_sub(1) });
        y += footer;
    }
    if let (true, Some(qr), Some((w, h))) = (qr_fits, view.qr, qr_size) {
        let x = inner.x + inner.width.saturating_sub(w) / 2;
        frame.render_widget(Paragraph::new(qr), Rect { x, y: y + 1, width: w.min(inner.width), height: h });
        y += h + 1;
    }
    if !asking.is_empty() {
        let text: Vec<Line> = asking.into_iter().map(|line| Line::from(Span::styled(line, Style::default().fg(Color::Yellow)))).collect();
        let rect = Rect { x: inner.x + 1, y: y + 1, width: inner.width.saturating_sub(1), height: (inner.y + inner.height).saturating_sub(y + 1) };
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), rect);
    }
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn text_wraps_between_words_and_breaks_long_ones() {
        assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(wrap("https://signal.group/#abcdefghij", 10), ["https://si", "gnal.group", "/#abcdefgh", "ij"]);
        assert_eq!(wrap("", 10), [""]);
    }
}
