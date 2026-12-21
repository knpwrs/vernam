//! Drawing the app: the chat list, the chat, the composer, the linking
//! screen, the call screen, and what goes over them.

use chrono::{Local, TimeZone as _};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui_image::Image;
use signal_backend::{CallStatus, ConnectionState, HistoryProgress};
use signal_store::{Conversation, ConversationKind, DirectoryEntry, SearchHit};

use crate::app::{App, Focus, OpenChat, RailTab, Screen};
use crate::search::{self, Found};
use unicode_segmentation::UnicodeSegmentation as _;
use crate::graphics::Graphics;
use crate::images::{Images, Key, State};
use crate::timeline::{self, Row};
use crate::video::TileId;

/// The most video tiles a group call shows.
pub const MAX_TILES: usize = 9;
/// The composer's most rows of text.
const COMPOSER_ROWS: u16 = 6;

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.rail_hits.clear();
    app.images.begin_draw();
    app.video.begin_draw();
    // Help and an incoming call are drawn over the rest: pictures and video
    // wait (see `Video::covered`; a picture's image would be marked sent
    // without having been).
    let poll_form = app.poll_form.clone().filter(|_| app.screen == Screen::Main && !app.call_shown);
    let overlay = app.overlay.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    let stickers = app.sticker_picker.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    let panel = app.panel.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    let settings = app.settings.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    let profile = app.profile_view.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    // Calls and Stories are tabs, drawn in the chats' place (`draw_main`);
    // still, video waits under them.
    let stories = app.stories.is_some() && app.screen == Screen::Main && !app.call_shown && !app.waiting();
    let covered = app.help || app.ringing() || poll_form.is_some() || overlay || stickers || panel || settings || profile || stories;
    app.video.covered = covered;
    let [body, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(frame.area());
    match app.screen.clone() {
        Screen::Starting => {
            let text = Paragraph::new("Opening…").style(Style::default().fg(Color::DarkGray));
            frame.render_widget(text, centered(body, 12, 1));
        }
        Screen::Link { url, error } => draw_link(frame, body, url.as_deref(), error.as_deref()),
        Screen::Main if app.call.is_some() && app.call_shown => draw_call(frame, app, body),
        Screen::Main if let Some(progress) = app.syncing_history().cloned() => draw_history(frame, body, &progress),
        Screen::Main if let Some(catch_up) = app.catching_up.clone() => draw_catch_up(frame, body, &catch_up),
        Screen::Main => draw_main(frame, app, body),
    }
    draw_status(frame, app, status);
    if let Some((_, form)) = &poll_form {
        draw_poll_form(frame, form, !app.help && !app.ringing());
    }
    if overlay {
        draw_overlay(frame, app, !app.help && !app.ringing());
    }
    if stickers {
        crate::media_ui::draw_sticker_picker(frame, app);
    }
    if panel {
        crate::app::panels::draw(frame, app);
    }
    if settings {
        crate::account_ui::draw_settings(frame, app);
    }
    if profile {
        crate::account_ui::draw_profile(frame, app, !app.help && !app.ringing());
    }
    if app.ringing() {
        draw_ringing(frame, app);
    }
    if app.help {
        draw_help(frame);
    }
    let graphics = app.graphics.clone();
    app.video.end_draw(&graphics);
}

/// The GUI's "New poll" dialog: the question, the options, "Allow
/// multiple votes" and Send, the row being edited marked.
fn draw_poll_form(frame: &mut Frame, form: &crate::poll::PollForm, show_cursor: bool) {
    use crate::poll::Row;
    let width = frame.area().width.min(64);
    let field_width = width.saturating_sub(8);
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor = None;
    let mut field = |lines: &mut Vec<Line<'static>>, row: Row, input: &crate::input::Input, placeholder: String| {
        let current = form.row == row;
        let marker = Span::styled(if current { " ▸ " } else { "   " }, Style::default().fg(Color::Cyan));
        let (text, column) = field_view(input, field_width);
        let shown = if input.is_empty() { Span::styled(placeholder, dim()) } else { Span::raw(text) };
        if current {
            cursor = Some((lines.len() as u16, 3 + column));
        }
        lines.push(Line::from(vec![marker, shown]));
    };
    lines.push(Line::from(Span::styled(" Question", Style::default().add_modifier(Modifier::BOLD))));
    field(&mut lines, Row::Question, &form.question, "Ask a question".into());
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(" Options", Style::default().add_modifier(Modifier::BOLD))));
    for (ix, option) in form.options.iter().enumerate() {
        field(&mut lines, Row::Option(ix), option, format!("Option {}", ix + 1));
    }
    lines.push(Line::from(""));
    let marker = |row: Row| Span::styled(if form.row == row { " ▸ " } else { "   " }, Style::default().fg(Color::Cyan));
    let check = if form.allow_multiple { "[x]" } else { "[ ]" };
    lines.push(Line::from(vec![marker(Row::AllowMultiple), Span::raw(format!("{check} Allow multiple votes"))]));
    let send = if form.row == Row::Send { Style::default().add_modifier(Modifier::REVERSED) } else { Style::default() };
    lines.push(Line::from(vec![marker(Row::Send), Span::styled(" Send ", send)]));
    if let Some(error) = form.error {
        lines.push(Line::from(Span::styled(format!(" {error}"), Style::default().fg(Color::Red))));
    }
    let area = centered(frame.area(), width, lines.len() as u16 + 2);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" New poll ")
        .title_bottom(Line::from(Span::styled(" Tab ↑↓ move · Enter next · Space toggles · Esc cancel ", dim())).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
    if show_cursor && let Some((row, column)) = cursor {
        frame.set_cursor_position((inner.x + column, inner.y + row));
    }
}

/// A message's menu or one of its dialogs, over the chat, in the GUI's
/// words.
fn draw_overlay(frame: &mut Frame, app: &App, show_cursor: bool) {
    use crate::actions::{self, Overlay};
    let Some(overlay) = &app.overlay else { return };
    let Some(message) = app.chat.as_ref().and_then(|chat| chat.messages.iter().find(|m| m.id == overlay.message_id())) else { return };
    let marker = |on: bool| Span::styled(if on { " ▸ " } else { "   " }, Style::default().fg(Color::Cyan));
    let row = |on: bool| if on { Style::default().bg(HIGHLIGHT) } else { Style::default() };
    // A dialog's buttons, one a line, the one Enter presses marked.
    let buttons = |labels: &[&str], cursor: usize| -> Vec<Line<'static>> {
        labels.iter().enumerate().map(|(ix, label)| Line::from(vec![marker(ix == cursor), Span::styled(format!(" {label} "), row(ix == cursor))])).collect()
    };
    let note = |text: &str| Line::from(Span::styled(format!(" {text}"), muted()));
    let (title, mut lines, hint, width): (String, Vec<Line<'static>>, &str, u16) = match overlay {
        Overlay::Menu { cursor, .. } => {
            let actions = app.actions(message);
            let cursor = (*cursor).min(actions.len().saturating_sub(1));
            let lines = actions
                .iter()
                .enumerate()
                .map(|(ix, action)| {
                    Line::from(vec![
                        marker(ix == cursor),
                        Span::styled(format!("{} ", action.key()), Style::default().fg(Color::Cyan)),
                        Span::styled(format!(" {} ", action.label()), row(ix == cursor)),
                    ])
                })
                .collect();
            (" Message ".into(), lines, " ↑↓ Enter or a key · Esc ", 40)
        }
        Overlay::React { cursor, .. } => {
            let mine = message.reactions.iter().find(|r| r.author.is_none()).map(|r| r.emoji.as_str());
            let mut spans = vec![Span::raw(" ")];
            for (ix, emoji) in app.reactions.iter().enumerate() {
                let mut style = Style::default();
                // Ours stands out, as the GUI's chip does; picking it again
                // takes it back.
                if mine == Some(emoji.as_str()) {
                    style = style.bg(Color::Indexed(24));
                }
                if ix == *cursor {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                spans.push(Span::styled(format!(" {emoji} "), style));
                spans.push(Span::raw(" "));
            }
            let numbers: String = (1..=app.reactions.len()).map(|n| format!("  {n}  ")).collect();
            (" React ".into(), vec![Line::from(spans), Line::from(Span::styled(format!(" {numbers}"), dim()))], " ←→ Enter or 1-6 · Esc ", 40)
        }
        Overlay::Vote { cursor, .. } => {
            let Some(poll) = &message.poll else { return };
            let tally = poll.tally();
            let chosen = tally.chosen();
            let mut lines = vec![
                Line::from(Span::styled(format!(" 📊 {}", poll.question), Style::default().add_modifier(Modifier::BOLD))),
                note(crate::poll::status_text(poll)),
                Line::from(""),
            ];
            for (ix, option) in poll.options.iter().enumerate() {
                let mark = match (poll.allow_multiple, chosen.contains(&(ix as u32))) {
                    (true, true) => "☑",
                    (true, false) => "☐",
                    (false, true) => "◉",
                    (false, false) => "○",
                };
                lines.push(Line::from(vec![
                    marker(ix == *cursor),
                    Span::styled(format!("{}. {mark} ", ix + 1), dim()),
                    Span::styled(option.clone(), row(ix == *cursor)),
                ]));
            }
            if tally.pending.is_some() {
                lines.push(note("Sending your vote…"));
            }
            (" Vote ".into(), lines, " ↑↓ · Space, Enter or a number chooses · Esc done ", 60)
        }
        Overlay::Delete { cursor, .. } => {
            let note_to_self = app.note_to_self();
            let everyone = app.everyone_delete(message);
            let choices = actions::delete_choices(note_to_self, everyone.allowed);
            let labels: Vec<&str> = choices.iter().map(|(_, label)| *label).collect();
            let mut lines = vec![note(actions::delete_question(note_to_self)), Line::from("")];
            lines.extend(buttons(&labels, (*cursor).min(labels.len() - 1)));
            (" Delete selected message? ".into(), lines, " ↑↓ Enter · Esc cancel ", 56)
        }
        Overlay::AdminDelete { cursor, .. } => {
            let mut lines = vec![note("Group members on the latest versions of Signal will see that you deleted this message."), Line::from("")];
            lines.extend(buttons(&["Delete for everyone", "Cancel"], *cursor));
            (" Delete for everyone? ".into(), lines, " ↑↓ Enter · Esc back ", 56)
        }
        Overlay::Pin { cursor, .. } => {
            let mut lines = Vec::new();
            if message.expires_in > 0 {
                lines.push(note("Disappearing messages will be unpinned when their timer expires and the message is removed from the chat."));
                lines.push(Line::from(""));
            }
            for (ix, (label, _)) in signal_backend::message_actions::PIN_DURATIONS.iter().enumerate() {
                let radio = if ix == *cursor { "◉" } else { "○" };
                lines.push(Line::from(vec![marker(ix == *cursor), Span::styled(format!("{radio} {label}"), row(ix == *cursor))]));
            }
            (" Pin message for... ".into(), lines, " ↑↓ Enter or 1-4 · Esc cancel ", 56)
        }
        Overlay::ReplacePin { cursor, .. } => {
            let mut lines = vec![note("Pinning this message will replace the oldest one."), Line::from("")];
            lines.extend(buttons(&["Continue", "Cancel"], *cursor));
            (" Replace oldest pin? ".into(), lines, " ↑↓ Enter · Esc cancel ", 56)
        }
        Overlay::Forward { search, picked, .. } => {
            let targets = app.forward_targets();
            let shown = search.chats(&targets);
            let query = search.input.text();
            let mut lines = vec![if query.is_empty() {
                Line::from(vec![Span::styled(" / ", Style::default().fg(Color::Cyan)), Span::styled("Search", muted())])
            } else {
                Line::from(vec![Span::styled(" / ", Style::default().fg(Color::Cyan)), Span::raw(query.to_owned())])
            }];
            lines.push(Line::from(""));
            // Rows around the highlighted chat, when there are more than fit.
            let room = usize::from(frame.area().height.saturating_sub(10)).max(3);
            let first = search.cursor.saturating_sub(room - 1);
            if shown.is_empty() {
                lines.push(note("No chats match"));
            }
            for (ix, chat) in shown.iter().enumerate().skip(first).take(room) {
                let on = picked.contains(&chat.id);
                let check = if on { "[x]" } else { "[ ]" };
                lines.push(Line::from(vec![
                    marker(ix == search.cursor),
                    Span::styled(format!("{check} "), Style::default().fg(if on { Color::Cyan } else { Color::DarkGray })),
                    Span::styled(timeline::truncate(&chat.title, 44), row(ix == search.cursor)),
                ]));
            }
            let title = format!(" Forward To ({} of {}) ", picked.len(), signal_backend::forwards::MAX_CHATS);
            (title, lines, " Tab picks · Enter sends · Esc cancel ", 60)
        }
    };
    let width = width.min(frame.area().width);
    // Rows once wrapped, near enough.
    let inner = usize::from(width.saturating_sub(2).max(1));
    let height = lines.iter().map(|line| line.width().div_ceil(inner).max(1)).sum::<usize>() as u16 + 2;
    let area = centered(frame.area(), width, height);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(title)
        .title_bottom(Line::from(Span::styled(hint, dim())).right_aligned());
    let inner_area = block.inner(area);
    if show_cursor && let Overlay::Forward { search, .. } = overlay {
        let x = unicode_width::UnicodeWidthStr::width(search.input.before_cursor()) as u16;
        frame.set_cursor_position((inner_area.x + 3 + x.min(inner_area.width.saturating_sub(4)), inner_area.y));
    }
    lines.truncate(usize::from(inner_area.height));
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
}

/// A one-line field's text as it fits in `width` columns, scrolled so the
/// cursor shows, and the cursor's column in it.
pub(crate) fn field_view(input: &crate::input::Input, width: u16) -> (String, u16) {
    use unicode_segmentation::UnicodeSegmentation as _;
    use unicode_width::UnicodeWidthStr as _;
    let width = usize::from(width.max(2));
    let before = input.before_cursor().width();
    // Columns scrolled off the left.
    let skip = before.saturating_sub(width - 1);
    let (mut shown, mut at) = (String::new(), 0);
    for grapheme in input.text().graphemes(true) {
        let w = grapheme.width();
        if at >= skip && at + w - skip <= width {
            shown.push_str(grapheme);
        }
        at += w;
    }
    (shown, (before - skip) as u16)
}

pub(crate) fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height }
}

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// The chat list's previews and times: lighter than `dim`, to be read.
/// Greys from the 256-colour cube, which look alike in any theme (the
/// 16 named colours are the theme's own).
fn muted() -> Style {
    Style::default().fg(Color::Indexed(246))
}

/// The highlighted chat's background: a soft grey that leaves each part its
/// own colour (reverse video washed out the preview and the badge).
pub(crate) const HIGHLIGHT: Color = Color::Indexed(238);
pub(crate) const HIGHLIGHT_UNFOCUSED: Color = Color::Indexed(236);

fn draw_link(frame: &mut Frame, area: Rect, url: Option<&str>, error: Option<&str>) {
    let mut lines = vec![
        Line::from(Span::styled("Link Vernam to your phone", Style::default().add_modifier(Modifier::BOLD))),
        Line::from(""),
        Line::from("On your phone, open Signal, then Settings › Linked devices › Link new device, and scan this code."),
        Line::from(""),
    ];
    if let Some(error) = error {
        lines.push(Line::from(Span::styled(error.to_owned(), Style::default().fg(Color::Red))));
        lines.push(Line::from(""));
    }
    let qr = url.and_then(crate::link::qr_lines);
    let qr_size = qr.as_ref().map(|qr| (qr.first().map_or(0, |line| line.spans.len()) as u16, qr.len() as u16));
    let text_height = lines.len() as u16 + 2;
    let width = area.width.min(100);
    match (qr, qr_size) {
        (Some(qr), Some((qr_w, qr_h))) if qr_w <= area.width && qr_h + text_height <= area.height => {
            let block = centered(area, width.max(qr_w), qr_h + text_height);
            let [text, code] = Layout::vertical([Constraint::Length(text_height), Constraint::Length(qr_h)]).areas(block);
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).centered(), text);
            frame.render_widget(Paragraph::new(qr), centered(code, qr_w, qr_h));
        }
        (Some(_), _) => {
            lines.push(Line::from(Span::styled("Make the terminal bigger to show the code.", Style::default().fg(Color::Yellow))));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).centered(), centered(area, width, text_height + 2));
        }
        (None, _) => {
            if error.is_none() {
                lines.push(Line::from(Span::styled("Getting a code…", dim())));
            } else {
                lines.push(Line::from(Span::styled("Press r to try again.", dim())));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).centered(), centered(area, width, text_height + 2));
        }
    }
}

/// The GUI's "Syncing messages" screen (`views::syncing::render_history`),
/// in place of the chats while the history transfer runs.
fn draw_history(frame: &mut Frame, area: Rect, progress: &HistoryProgress) {
    // `None`: no total yet, so no bar.
    let (fraction, hint) = history_hint(progress);
    // Skipping mid-import would leave a partial history.
    let can_skip = matches!(progress, HistoryProgress::Waiting | HistoryProgress::Downloading { .. });
    let width = area.width.min(60);
    let mut lines = vec![
        Line::from(Span::styled("Syncing messages", Style::default().add_modifier(Modifier::BOLD))),
        Line::from(""),
    ];
    if let Some(fraction) = fraction {
        lines.push(bar(fraction, width));
    }
    lines.push(Line::from(Span::styled(hint, dim())));
    lines.push(Line::from(""));
    lines.push(Line::from("This may take a few minutes. Keep Signal open on your phone and this app open until it finishes."));
    if can_skip {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled("Press s to continue without your messages.", dim())));
    }
    // Rows once wrapped, near enough to center it.
    let rows: usize = lines.iter().map(|line| line.width().div_ceil(usize::from(width.max(1))).max(1)).sum();
    // Two spare rows, as word wrapping can take more than that.
    let height = (rows as u16 + 2).min(area.height);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).centered(), centered(area, width, height));
}

/// A progress bar, `fraction` of it filled.
fn bar(fraction: f64, width: u16) -> Line<'static> {
    let cells = usize::from(width.saturating_sub(2).min(40));
    let filled = ((fraction * cells as f64).round() as usize).min(cells);
    Line::from(vec![
        Span::styled("━".repeat(filled), Style::default().fg(Color::Blue)),
        Span::styled("━".repeat(cells - filled), Style::default().fg(Color::DarkGray)),
    ])
}

/// The GUI's "Loading messages from 3 days ago…" screen
/// (`views::syncing::render_catch_up`), in place of the chats while the
/// messages that came while it was closed are read.
fn draw_catch_up(frame: &mut Frame, area: Rect, catch_up: &crate::app::CatchUp) {
    let width = area.width.min(60);
    let lines = match (catch_up.fraction(), catch_up.latest) {
        (Some(fraction), Some(latest)) => vec![bar(fraction, width), Line::from(Span::styled(loading_message(latest, chrono::Local::now()), dim()))],
        // Until the first message (the GUI shows a spinner).
        _ => vec![Line::from(Span::styled("Loading messages…", dim()))],
    };
    let height = lines.len() as u16;
    frame.render_widget(Paragraph::new(lines).centered(), centered(area, width, height));
}

/// The GUI's wording (`views::syncing::loading_message`), by whole days
/// between `latest` and midnight `now`.
pub fn loading_message(latest: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::TimeZone as _;
    let midnight = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|m| chrono::Local.from_local_datetime(&m).earliest())
        .map_or(now.timestamp_millis(), |m| m.timestamp_millis());
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let before_midnight = (midnight - latest).max(0);
    match (before_midnight + DAY - 1) / DAY {
        ..=0 => "Loading messages from today…".into(),
        1 => "Loading messages from yesterday…".into(),
        days => format!("Loading messages from {days} days ago…"),
    }
}

/// The bar's fraction, if known, and the line under it, in the GUI's words.
pub(crate) fn history_hint(progress: &HistoryProgress) -> (Option<f64>, String) {
    match progress {
        HistoryProgress::Downloading { done, total: Some(total) } if *total > 0 => {
            let fraction = (*done as f64 / *total as f64).clamp(0., 1.);
            (Some(fraction), format!("Downloading {} of {} ({:.0}%)…", size(*done), size(*total), fraction * 100.))
        }
        HistoryProgress::Downloading { done, .. } => (None, format!("Downloading {}…", size(*done))),
        HistoryProgress::Importing { done, total } => {
            let fraction = if *total == 0 { 1. } else { (*done as f64 / *total as f64).clamp(0., 1.) };
            (Some(fraction), "Finalizing message transfer…".into())
        }
        _ => (None, "Waiting for your phone to send your messages…".into()),
    }
}

/// Bytes as the GUI's `format_size` writes them.
fn size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.),
        b if b < 1024 * 1024 * 1024 => format!("{:.1} MB", b as f64 / (1024. * 1024.)),
        b => format!("{:.2} GB", b as f64 / (1024. * 1024. * 1024.)),
    }
}

/// The rail's width: "Settings", or "Chats" and a three-digit badge,
/// padded, and the line beside it.
const RAIL_WIDTH: u16 = 11;
/// The narrowest screen with the rail.
const RAIL_FROM: u16 = 72;

/// The screen right of the rail: where the Settings box goes, so it never
/// covers it, as the GUI's tabs leave its rail in view.
pub(crate) fn beside_rail(frame: &Frame) -> Rect {
    let area = frame.area();
    if area.width >= RAIL_FROM { Rect { x: area.x + RAIL_WIDTH, width: area.width - RAIL_WIDTH, ..area } } else { area }
}

fn draw_main(frame: &mut Frame, app: &mut App, area: Rect) {
    // The rail, where there's room for it beside the chats and a chat.
    let area = if area.width >= RAIL_FROM {
        let [rail, rest] = Layout::horizontal([Constraint::Length(RAIL_WIDTH), Constraint::Min(10)]).areas(area);
        draw_rail(frame, app, rail);
        rest
    } else {
        area
    };
    let list_width = (area.width / 3).clamp(20, 36);
    let [list, chat] = Layout::horizontal([Constraint::Length(list_width), Constraint::Min(10)]).areas(area);
    // As the GUI's tabs: Calls, Stories and Later take the chat list's
    // place, with what's chosen in them beside it.
    let pictures = !app.help && !app.ringing();
    match app.rail_tab() {
        RailTab::Stories => {
            let listing = app.stories.as_ref().is_some_and(|s| s.viewer.is_none() && s.creator.is_none());
            crate::stories_ui::draw_list(frame, app, list, listing && app.focus != Focus::Rail);
            crate::stories_ui::draw_pane(frame, app, chat, pictures);
        }
        RailTab::Calls => crate::app::panels::draw_calls(frame, app, list, chat, app.focus != Focus::Rail),
        RailTab::Later => {
            draw_later(frame, app, list);
            if app.chat.is_some() {
                draw_chat(frame, app, chat);
            } else {
                let keys = ["Enter  open it in its chat", "d  mark complete, or in progress", "x  remove from Later", "c  in progress or completed", "X  remove all completed", "h ←  the tabs", "Esc  back to the chats"];
                draw_keys(frame, chat, "Choose a saved message to see it in its chat", &keys);
            }
        }
        RailTab::Chats | RailTab::Settings => {
            draw_list(frame, app, list);
            draw_chat(frame, app, chat);
        }
    }
}

/// What's beside a tab's list before something's chosen: what to do, and
/// the keys.
pub(crate) fn draw_keys(frame: &mut Frame, area: Rect, what: &str, keys: &[&str]) {
    let mut lines = vec![Line::from(Span::styled(what.to_owned(), dim())), Line::default()];
    lines.extend(keys.iter().map(|key| Line::from(Span::styled((*key).to_owned(), muted()))));
    let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
    let rect = centered(area, width.min(area.width), lines.len() as u16);
    frame.render_widget(Paragraph::new(lines), rect);
}

/// The GUI's navigation tabs (`views::nav`), named rather than drawn:
/// Chats with the unread badge, Calls, Stories and Later with its count to
/// do at the top, Settings at the bottom; the one shown highlighted, and
/// marked while the rail has the keys. A click shows one
/// (`App::show_tab`); ← from a tab's list moves the keys here.
fn draw_rail(frame: &mut Frame, app: &mut App, area: Rect) {
    let shown = app.rail_tab();
    let focused = app.focus == Focus::Rail;
    // The line between the rail and the list.
    for y in area.top()..area.bottom() {
        frame.buffer_mut().set_string(area.right() - 1, y, "│", dim());
    }
    let area = Rect { width: area.width - 1, ..area };
    // The inbox's, as the GUI's Chats tab counts (the Dock's adds the
    // archive).
    let unread: u32 = app.conversations.iter().map(signal_backend::chat_actions::badge_count).sum();
    let later = app.later_in_progress() as u32;
    let mut item = |tab: RailTab, count: u32, y: u16| {
        if y >= area.bottom() {
            return;
        }
        let at = Rect { x: area.x, y, width: area.width, height: 1 };
        let badge = match count {
            0 => String::new(),
            1..=99 => count.to_string(),
            _ => "99+".into(),
        };
        let on = tab == shown;
        let mut label = Style::default();
        if on {
            label = label.add_modifier(Modifier::BOLD).fg(if focused { Color::Cyan } else { Color::Reset });
        }
        let pad = (area.width as usize).saturating_sub(1 + tab.label().len() + badge.len());
        let line = Line::from(vec![
            Span::styled(format!(" {}", tab.label()), label),
            Span::raw(" ".repeat(pad)),
            Span::styled(badge, Style::default().fg(Color::White).bg(Color::Red).add_modifier(Modifier::BOLD)),
        ]);
        let row = if on { Style::default().bg(if focused { HIGHLIGHT } else { HIGHLIGHT_UNFOCUSED }) } else { Style::default() };
        frame.render_widget(Paragraph::new(line).style(row), at);
        app.rail_hits.push((at, tab));
    };
    // Level with the first chat, under the list's border.
    let top = area.y + 1;
    item(RailTab::Chats, unread, top);
    item(RailTab::Calls, 0, top + 2);
    // Unlike the GUI's, always shown and without a badge: the terminal app
    // reads stories and their settings only when their tab opens (which
    // says when they're turned off), rather than keeping them loaded.
    item(RailTab::Stories, 0, top + 4);
    item(RailTab::Later, later, top + 6);
    // Level with the list's last row, unless that would cover the others.
    let bottom = area.bottom().saturating_sub(2);
    if bottom > top + 7 {
        item(RailTab::Settings, 0, bottom);
    }
}

/// The Later tab's list, in the chat list's place (the GUI's
/// `views::later`): each saved message's chat and time, and who said what.
fn draw_later(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Chats;
    let completed = app.later.as_ref().is_some_and(|l| l.completed);
    let in_progress = app.later_in_progress();
    let done = app.saved.list.len() - in_progress;
    let title = if completed { format!(" Later · Completed ({done}) ") } else { format!(" Later · In progress ({in_progress}) ") };
    let other = if completed { " c In progress " } else { " c Completed " };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border(focused))
        .title(title)
        .title_bottom(Line::from(Span::styled(other, dim())).right_aligned());
    let width = area.width.saturating_sub(2);
    let rows = app.later_rows();
    if rows.is_empty() {
        let (title, subtitle) = if completed {
            ("No completed items", "Messages you mark done appear here.")
        } else {
            ("Nothing saved for later", "Choose a message (↑ in the composer) and press b to keep it here.")
        };
        let lines = vec![Line::default(), Line::from(Span::styled(format!(" {title}"), Style::default().add_modifier(Modifier::BOLD))), Line::from(Span::styled(format!(" {subtitle}"), muted()))];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), area);
        return;
    }
    let items: Vec<ListItem> = rows
        .iter()
        .map(|saved| {
            let chat = app.conversations.iter().chain(&app.archived).find(|c| c.id == saved.message.conversation_id);
            let title = chat.map(|c| c.title.clone()).unwrap_or_else(|| "Unknown chat".into());
            let author = crate::app::later::author(saved, app);
            let preview = crate::app::later::preview(saved, author.as_deref(), chat.map(|c| c.title.as_str()), app);
            let text = match author {
                Some(author) => format!("{author}: {preview}"),
                None => preview,
            };
            let time = short_time(saved.message.sent_at);
            let title = timeline::truncate(&title, width.saturating_sub(2 + time.len() as u16));
            let pad = usize::from(width).saturating_sub(2 + unicode_width::UnicodeWidthStr::width(title.as_str()) + time.len());
            ListItem::new(vec![
                Line::from(vec![Span::styled(format!(" {title}"), Style::default().add_modifier(Modifier::BOLD)), Span::raw(" ".repeat(pad)), Span::styled(time, muted())]),
                Line::from(Span::styled(format!(" {}", timeline::truncate(&text, width.saturating_sub(1))), muted())),
            ])
        })
        .collect();
    let cursor = app.later.as_ref().map_or(0, |l| l.cursor).min(items.len() - 1);
    let highlight = Style::default().bg(if focused { HIGHLIGHT } else { HIGHLIGHT_UNFOCUSED });
    let list = List::new(items).block(block).highlight_style(highlight);
    let mut state = ListState::default().with_selected(Some(cursor));
    frame.render_stateful_widget(list, area, &mut state);
}

pub(crate) fn border(focused: bool) -> Style {
    if focused { Style::default().fg(Color::Cyan) } else { dim() }
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.search.is_some() {
        return draw_search(frame, app, area);
    }
    let focused = app.focus == Focus::Chats;
    let unread: u32 = app.listed().iter().map(|c| c.unread_count).sum();
    let name = if app.archive_open { "Archived chats" } else { "Chats" };
    let title = if unread > 0 { format!(" {name} ({unread}) ") } else { format!(" {name} ") };
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(border(focused)).title(title);
    let inner_width = area.width.saturating_sub(2);
    let open = app.chat.as_ref().map(|chat| chat.id.clone());
    // As the GUI and Desktop do: "Pinned" and "Chats" headers when
    // something's pinned (the search has its own; the archive pins
    // nothing).
    let listed = app.listed();
    let pinned = if app.archive_open { 0 } else { listed.iter().take_while(|c| c.pinned).count() };
    let pinned_header = pinned > 0;
    let chats_header = pinned_header && pinned < listed.len();
    let header = |label: &str| ListItem::new(Line::from(Span::styled(format!(" {label}"), muted().add_modifier(Modifier::BOLD))));
    let mut items = Vec::with_capacity(listed.len() + 3);
    for (ix, c) in listed.iter().enumerate() {
        if pinned_header && ix == 0 {
            items.push(header("Pinned"));
        }
        if chats_header && ix == pinned {
            items.push(header("Chats"));
        }
        items.push(list_item(c, inner_width, open.as_ref() == Some(&c.id), app.typing.contains_key(&c.id)));
    }
    // The cursor counts chats (and the archive button): the headers
    // before it move its row down.
    let row = app.cursor + usize::from(pinned_header) + usize::from(chats_header && app.cursor >= pinned);
    if app.archive_button() {
        // Set off from the chats by a blank line, as the GUI's button sits
        // apart at the end of the list.
        let label = format!(" Archived chats ({}) ›", app.archived.len());
        items.push(ListItem::new(vec![Line::default(), Line::from(Span::styled(label, muted()))]));
    }
    if items.is_empty() {
        let text = Paragraph::new("No chats yet").style(dim()).block(block);
        frame.render_widget(text, area);
        return;
    }
    let highlight = Style::default().bg(if focused { HIGHLIGHT } else { HIGHLIGHT_UNFOCUSED });
    let list = List::new(items).block(block).highlight_style(highlight);
    let mut state = ListState::default().with_selected(Some(row));
    frame.render_stateful_widget(list, area, &mut state);
}

/// The list while searching: the query, then chats, contacts and groups
/// without a chat, and messages, each under a heading.
fn draw_search(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(search) = &app.search else { return };
    let focused = app.focus == Focus::Chats;
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(border(focused)).title(" Search ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 2 || inner.width < 4 {
        return;
    }
    let [query_row, results_area] = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
    let query = search.input.text();
    let width = usize::from(inner.width.saturating_sub(3));
    // A query too long to fit shows from where the cursor stays in view.
    let before = search.input.before_cursor();
    let skip = before.graphemes(true).scan(unicode_width::UnicodeWidthStr::width(before), |left, g| {
        let skip = *left > width;
        *left -= unicode_width::UnicodeWidthStr::width(g);
        Some((g, skip))
    });
    let skipped: usize = skip.take_while(|(_, skip)| *skip).map(|(g, _)| g.len()).sum();
    let shown = &query[skipped..];
    let prompt = Span::styled("/ ", Style::default().fg(Color::Cyan));
    let line = if query.is_empty() {
        Line::from(vec![prompt, Span::styled("Search chats and messages", muted())])
    } else {
        Line::from(vec![prompt, Span::raw(timeline::truncate(shown, width as u16))])
    };
    frame.render_widget(Paragraph::new(line), query_row);
    if focused {
        let x = unicode_width::UnicodeWidthStr::width(&before[skipped..]).min(width) as u16;
        frame.set_cursor_position((query_row.x + 2 + x, query_row.y));
    }
    let open = app.chat.as_ref().map(|chat| chat.id.clone());
    let results = search.results(app.listed());
    let short = search.query().chars().count() < search::SEARCH_FROM;
    if results.is_empty() {
        let text = if short { "No chats match" } else { "Nothing found" };
        frame.render_widget(Paragraph::new(text).style(dim()), results_area);
        return;
    }
    let item_width = results_area.width;
    let mut previous: Option<u8> = None;
    let items: Vec<ListItem> = results
        .iter()
        .map(|found| {
            // A heading over each kind's first.
            let (kind, heading) = match found {
                Found::Chat(_) => (0, "Chats"),
                Found::Contact(entry) if entry.kind == ConversationKind::Group => (1, "Groups"),
                Found::Contact(_) => (1, "Contacts"),
                Found::Message(_) => (2, "Messages"),
            };
            let first = previous != Some(kind);
            previous = Some(kind);
            let mut item = match found {
                Found::Chat(c) => list_lines(c, item_width, open.as_ref() == Some(&c.id), app.typing.contains_key(&c.id)),
                Found::Contact(entry) => contact_lines(entry, item_width),
                Found::Message(hit) => hit_lines(app, hit, item_width),
            };
            if first {
                item.insert(0, Line::from(Span::styled(format!(" {heading}"), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))));
            }
            ListItem::new(item)
        })
        .collect();
    let highlight = Style::default().bg(if focused { HIGHLIGHT } else { HIGHLIGHT_UNFOCUSED });
    let list = List::new(items).highlight_style(highlight);
    let mut state = ListState::default().with_selected(Some(search.cursor));
    frame.render_stateful_widget(list, results_area, &mut state);
}

fn contact_lines(entry: &DirectoryEntry, width: u16) -> Vec<Line<'static>> {
    let title = timeline::truncate(&entry.title, width.saturating_sub(1));
    let detail = match (&entry.phone, entry.kind) {
        (_, ConversationKind::Group) => "Group".to_owned(),
        (Some(phone), _) => phone.clone(),
        (None, _) => String::new(),
    };
    vec![Line::from(vec![Span::raw(" "), Span::raw(title)]), Line::from(vec![Span::raw(" "), Span::styled(detail, muted())])]
}

/// A message found: its chat and when, then who wrote it and the words
/// around the match, the match in bold.
fn hit_lines(app: &App, hit: &SearchHit, width: u16) -> Vec<Line<'static>> {
    let chat = app.listed().iter().chain(&app.conversations).chain(&app.archived).find(|c| c.id == hit.conversation_id);
    let time = short_time(hit.sent_at);
    let title = chat.map_or("Unknown chat", |c| c.title.as_str());
    let title = timeline::truncate(title, width.saturating_sub(2 + time.len() as u16));
    let pad = usize::from(width).saturating_sub(2 + unicode_width::UnicodeWidthStr::width(title.as_str()) + time.len());
    let first = Line::from(vec![Span::raw(" "), Span::raw(title), Span::raw(" ".repeat(pad)), Span::styled(time, muted())]);
    // Who, in a group, or "You" for ours.
    let group = chat.is_some_and(|c| c.kind == ConversationKind::Group);
    let who = match (&hit.author, &hit.author_name) {
        (None, _) => Some("You".to_owned()),
        (Some(_), Some(name)) if group && !name.is_empty() => Some(name.clone()),
        (Some(sid), _) if group => Some(app.titles.get(sid).cloned().unwrap_or_else(|| "Someone".into())),
        _ => None,
    };
    let mut spans = vec![Span::raw(" ")];
    let mut left = usize::from(width.saturating_sub(1));
    if let Some(who) = who {
        let who = format!("{who}: ");
        left = left.saturating_sub(unicode_width::UnicodeWidthStr::width(who.as_str()));
        spans.push(Span::styled(who, muted()));
    }
    for (text, matched) in search::snippet_parts(&hit.snippet) {
        if left == 0 {
            break;
        }
        let text = timeline::truncate(&text, left as u16);
        left = left.saturating_sub(unicode_width::UnicodeWidthStr::width(text.as_str()));
        let style = if matched { Style::default().add_modifier(Modifier::BOLD) } else { muted() };
        spans.push(Span::styled(text, style));
    }
    vec![first, Line::from(spans)]
}

fn list_item(c: &Conversation, width: u16, open: bool, typing: bool) -> ListItem<'static> {
    ListItem::new(list_lines(c, width, open, typing))
}

fn list_lines(c: &Conversation, width: u16, open: bool, typing: bool) -> Vec<Line<'static>> {
    let mark = if open { "▌" } else { " " };
    let unread = c.unread_count > 0 || c.marked_unread;
    // Pinned chats sit under their header, so no mark (as in the GUI).
    let mut flags = String::new();
    if c.muted {
        flags.push('🔕');
    }
    if !flags.is_empty() {
        flags.insert(0, ' ');
    }
    let badge = match (c.unread_count, c.marked_unread) {
        (0, true) => " ●".to_owned(),
        (0, false) => String::new(),
        (n, _) => format!(" {n}"),
    };
    let time = if c.last_message_at > 0 { short_time(c.last_message_at) } else { String::new() };
    let title_width = width.saturating_sub(1 + time.len() as u16 + 1 + unicode_width::UnicodeWidthStr::width(flags.as_str()) as u16);
    let title_style = if unread { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() };
    let title = timeline::truncate(&c.title, title_width);
    let pad = usize::from(width).saturating_sub(1 + unicode_width::UnicodeWidthStr::width(title.as_str()) + unicode_width::UnicodeWidthStr::width(flags.as_str()) + time.len());
    let first = Line::from(vec![
        Span::styled(mark.to_owned(), Style::default().fg(Color::Cyan)),
        Span::styled(title, title_style),
        Span::raw(flags),
        Span::raw(" ".repeat(pad)),
        Span::styled(time, muted()),
    ]);
    let preview = if typing { "typing…".to_owned() } else { c.last_message_preview.clone().unwrap_or_default().replace('\n', " ") };
    let preview = timeline::truncate(&preview, width.saturating_sub(1 + badge.len() as u16));
    let pad = usize::from(width).saturating_sub(1 + unicode_width::UnicodeWidthStr::width(preview.as_str()) + unicode_width::UnicodeWidthStr::width(badge.as_str()));
    let second = Line::from(vec![
        Span::raw(" "),
        Span::styled(preview, if typing { Style::default().fg(Color::Green) } else { muted() }),
        Span::raw(" ".repeat(pad)),
        Span::styled(badge, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
    ]);
    vec![first, second]
}

/// A chat list time: today's as the time, this week's as the day, else the
/// date.
pub(crate) fn short_time(millis: i64) -> String {
    let Some(at) = Local.timestamp_millis_opt(millis).single() else { return String::new() };
    let now = Local::now();
    if at.date_naive() == now.date_naive() {
        signal_backend::time_format::time_of_day(&at)
    } else if (now - at).num_days() < 6 {
        at.format("%a").to_string()
    } else {
        at.format("%b %-d").to_string()
    }
}

fn draw_chat(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(conversation) = app.open_conversation().cloned() else {
        let hint = Paragraph::new("Pick a chat: ↑↓ then Enter").style(dim()).centered();
        frame.render_widget(hint, centered(area, area.width, 1));
        return;
    };
    let typing: Vec<String> = app
        .typing
        .get(&conversation.id)
        .map(|who| who.iter().map(|(sid, _)| timeline::names_from(&app.titles, &app.chat.as_ref().map(|c| c.names.clone()).unwrap_or_default(), sid)).collect())
        .unwrap_or_default();
    let (input_rows, cursor) = app.input.layout(area.width.saturating_sub(4));
    let composer_height = (input_rows.len() as u16).min(COMPOSER_ROWS) + 2;
    // Suggestions take rows from the timeline rather than covering it,
    // where a picture drawn by the terminal would show over them.
    let typeahead = app.typeahead.clone().filter(|_| app.focus == Focus::Composer);
    let suggestions_height = typeahead.as_ref().map_or(0, |t| t.items.len() as u16);
    let link_preview = crate::media_ui::link_preview(app, area.width);
    let [timeline_area, suggestions, preview_area, composer] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(suggestions_height),
        Constraint::Length(u16::from(link_preview.is_some())),
        Constraint::Length(composer_height),
    ])
    .areas(area);
    if let Some(typeahead) = &typeahead {
        draw_suggestions(frame, typeahead, suggestions);
    }
    if let Some(line) = link_preview {
        // Between the timeline's sides, over the composer.
        frame.render_widget(Paragraph::new(line).block(Block::default().borders(Borders::LEFT | Borders::RIGHT).border_style(dim())), preview_area);
    }
    let mut title = vec![Span::styled(format!(" {} ", conversation.title), Style::default().add_modifier(Modifier::BOLD))];
    if !typing.is_empty() {
        title.push(Span::styled(format!("{} typing… ", typing.join(", ")), Style::default().fg(Color::Green)));
    }
    // A call going on in the group, as the GUI's lobby says.
    if let Some(note) = app.group_call_note() {
        title.push(Span::styled(format!("📞 {note} "), Style::default().fg(Color::Green)));
    }
    let block = Block::default().borders(Borders::TOP | Borders::LEFT | Borders::RIGHT).border_type(BorderType::Rounded).border_style(dim()).title(Line::from(title));
    let inner = block.inner(timeline_area);
    frame.render_widget(block, timeline_area);
    app.timeline_rows = inner.height;
    let group = conversation.id.as_group().is_some();
    let admin = signal_backend::group_actions::we_are_admin(&conversation, app.our_aci.as_deref().unwrap_or_default());
    let audio = crate::media_ui::audio_progress(app);
    let App { chat, images, graphics, titles, want_older, want_newer, want_fetch, video, voice, .. } = app;
    if let Some(chat) = chat.as_mut() {
        let covered = video.covered;
        let audio = (audio, &voice.waves);
        draw_timeline(frame, chat, images, graphics, titles, (group, admin), inner, covered, audio, want_older, want_newer, want_fetch);
    }
    let recording = crate::media_ui::recording(app, area.width.saturating_sub(4));

    let focused = app.focus == Focus::Composer;
    let refused = app.cant_send();
    let hint = match refused {
        _ if let Some((_, hint)) = &recording => (*hint).into(),
        _ if app.focus == Focus::Timeline => " ↑↓ choose a message · Enter actions · Esc back ".into(),
        Some(why) => format!(" {why} "),
        None if focused && app.typeahead.is_some() => " ↑↓ choose · Enter or Tab pick · Esc close ".into(),
        None if focused && app.composing().is_some() => " Enter send · Esc cancel ".into(),
        None if focused && app.input.is_empty() => " Enter send · ↑ choose a message · /help ".into(),
        None if focused => " Enter send · Alt-Enter new line · /help ".into(),
        None => " Tab to write ".into(),
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border(focused))
        .title_bottom(Line::from(Span::styled(hint, dim())).right_aligned());
    if let Some(composing) = app.composing() {
        block = block.title(composing_title(app, composing, area.width.saturating_sub(4)));
    }
    let inner = block.inner(composer);
    frame.render_widget(block, composer);
    let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(1), ..inner };
    // The rows around the cursor, when there are more than fit.
    let first = cursor.0.saturating_sub(inner.height.saturating_sub(1));
    // A voice message recording here shows in place of the text.
    if let Some((line, _)) = recording {
        frame.render_widget(Paragraph::new(line), inner);
        return;
    }
    if app.input.is_empty() && !focused {
        frame.render_widget(Paragraph::new(Span::styled("Message", dim())), inner);
    }
    for (n, row) in input_rows.iter().skip(first.into()).take(inner.height.into()).enumerate() {
        frame.buffer_mut().set_stringn(inner.x, inner.y + n as u16, row, inner.width.into(), Style::default());
    }
    if focused && !app.help {
        frame.set_cursor_position((inner.x + cursor.1, inner.y + cursor.0 - first));
    }
}

/// Over the composer: the message a reply quotes (as the GUI's composer
/// shows it), or that an edit changes (its "Edit message" banner).
fn composing_title(app: &App, composing: &crate::actions::Composing, width: u16) -> Line<'static> {
    use crate::actions::Composing;
    let message = composing.message();
    let (label, color) = match composing {
        Composing::Reply(_) => {
            let who = match (&message.direction, &message.author) {
                (signal_store::Direction::Outgoing, _) => "You".to_owned(),
                (_, Some(author)) => message.author_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| person(app, author)),
                (_, None) => "?".to_owned(),
            };
            (format!("Reply to {who}"), Color::Cyan)
        }
        Composing::Edit(_) => ("Edit message".to_owned(), Color::Yellow),
    };
    let text = message.body.lines().next().unwrap_or_default();
    let text = if text.is_empty() && !message.attachments.is_empty() { "Attachment" } else { text };
    let left = width.saturating_sub(unicode_width::UnicodeWidthStr::width(label.as_str()) as u16 + 4);
    Line::from(vec![
        Span::styled(format!(" {label}"), Style::default().fg(color).add_modifier(Modifier::BOLD)),
        Span::styled(format!(": {} ", timeline::truncate(text, left)), dim()),
    ])
}

/// The composer's type-ahead, the highlighted one picked by Enter or Tab.
fn draw_suggestions(frame: &mut Frame, typeahead: &crate::complete::Typeahead, area: Rect) {
    use crate::complete::Item;
    let lines: Vec<Line> = typeahead
        .items
        .iter()
        .enumerate()
        .map(|(ix, item)| {
            let mut spans = match item {
                Item::Command { name, hint } => vec![Span::styled(format!(" /{name}"), Style::default().fg(Color::Cyan)), Span::styled(format!("  {hint}"), dim())],
                Item::Emoji(emoji) => vec![Span::raw(format!(" {} ", emoji.glyph)), Span::styled(format!(":{}:", emoji.shortcode().unwrap_or(emoji.name)), dim())],
                Item::Person { name, .. } => vec![Span::raw(format!(" @{name}"))],
            };
            if ix == typeahead.selected {
                for span in &mut spans {
                    span.style = span.style.bg(timeline::FOUND);
                }
                spans.push(Span::styled(" ".repeat(usize::from(area.width)), Style::default().bg(timeline::FOUND)));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines), area);
}

#[allow(clippy::too_many_arguments)]
fn draw_timeline(
    frame: &mut Frame,
    chat: &mut OpenChat,
    images: &mut Images,
    graphics: &Graphics,
    titles: &std::collections::HashMap<String, String>,
    (group, admin): (bool, bool),
    area: Rect,
    covered: bool,
    (audio, waves): (Option<timeline::AudioProgress>, &std::collections::HashMap<std::path::PathBuf, Option<crate::app::voice::Wave>>),
    want_older: &mut bool,
    want_newer: &mut bool,
    want_fetch: &mut Vec<(i64, usize)>,
) {
    want_fetch.clear();
    if area.height == 0 || area.width < 4 {
        return;
    }
    let width = area.width.saturating_sub(1);
    let size = (width, area.height);
    if chat.laid.as_ref().is_none_or(|(laid_size, version, _)| *laid_size != size || *version != chat.version) {
        let names = chat.names.clone();
        let name = move |sid: &str| timeline::names_from(titles, &names, sid);
        let highlight = chat.highlight.map(|(id, _)| id);
        let pinned = chat.pins.clone();
        let cx = timeline::Context { width, height: area.height, graphics, name: &name, group, admin, highlight, selected: chat.selected, pinned: &pinned, audio, waves };
        chat.laid = Some((size, chat.version, timeline::layout(&chat.messages, &cx)));
    }
    let Some((_, _, laid)) = &chat.laid else { return };
    let total = laid.rows.len();
    let height = usize::from(area.height);
    // A newer page went in below: the view stays where it was.
    if let Some(before) = chat.rows_before_newer.take() {
        chat.scroll += total.saturating_sub(before);
    }
    // A message jumped to: near the top, with a little before it.
    if let Some(row) = chat.found.and_then(|id| laid.starts.get(&id)) {
        let end = (row.saturating_sub(2) + height).min(total);
        chat.scroll = total - end;
        chat.found = None;
    }
    // The selection moved: in view, its top first when it's taller.
    if std::mem::take(&mut chat.reveal)
        && let Some((first, last)) = laid.selected
    {
        let (shown_end, shown_start) = (total - chat.scroll.min(total), (total - chat.scroll.min(total)).saturating_sub(height));
        if first < shown_start || last - first > height {
            chat.scroll = total - (first + height).min(total);
        } else if last > shown_end {
            chat.scroll = total - last;
        }
    }
    chat.scroll = chat.scroll.min(total.saturating_sub(height));
    let end = total - chat.scroll;
    let start = end.saturating_sub(height);
    // Few messages sit at the bottom, by the composer.
    let top = area.y + (height - (end - start)) as u16;
    if start < height && !chat.at_start && !chat.loading_older {
        *want_older = true;
    }
    if chat.scroll < height && !chat.at_end && !chat.loading_newer {
        *want_newer = true;
    }
    if chat.at_start && start == 0 && total < height && chat.messages.is_empty() {
        frame.render_widget(Paragraph::new("No messages yet").style(dim()).centered(), centered(area, area.width, 1));
    }
    let x = area.x + 1;
    for (n, row) in laid.rows[start..end].iter().enumerate() {
        let y = top + n as u16;
        // The selected message, marked in the margin (pictures too).
        if laid.selected.is_some_and(|(first, last)| (first..last).contains(&(start + n))) {
            frame.buffer_mut().set_string(area.x, y, "▌", Style::default().fg(Color::Cyan));
        }
        // Its message's stripe or highlight, across the row.
        if let Some(background) = laid.backgrounds.get(start + n).copied().flatten() {
            frame.buffer_mut().set_style(Rect { x, y, width, height: 1 }, Style::default().bg(background));
        }
        match row {
            Row::Text(line) => {
                frame.buffer_mut().set_line(x, y, line, width);
            }
            Row::Picture { picture, row } => {
                let picture = &laid.pictures[*picture];
                let first_row = start + n - usize::from(*row);
                let whole = !covered && first_row >= start && first_row + usize::from(picture.rows) <= end;
                // On screen, for /download (nothing downloads on sight).
                if !picture.downloaded && !want_fetch.contains(&(picture.message_id, picture.index)) {
                    want_fetch.push((picture.message_id, picture.index));
                }
                if !whole {
                    // Part of it scrolled away, or something over it: a
                    // placeholder on its first row showing.
                    if *row == 0 || n == 0 {
                        frame.buffer_mut().set_string(x + picture.indent, y, "[picture]", dim());
                    }
                    continue;
                }
                if *row != 0 {
                    continue;
                }
                let rect = Rect { x: x + picture.indent, y, width: picture.cols, height: picture.rows };
                let label = |frame: &mut Frame, text: &str| {
                    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(dim());
                    let inner = block.inner(rect);
                    frame.render_widget(block, rect);
                    frame.render_widget(Paragraph::new(Span::styled(text.to_owned(), dim())).centered(), centered(inner, inner.width, 1));
                };
                let Some(path) = &picture.path else {
                    let asked = chat.fetched.contains(&(picture.message_id, picture.index));
                    label(frame, if asked { "Downloading… (/download again)" } else { "Photo: /download" });
                    continue;
                };
                let key = Key { path: path.clone(), size: (picture.cols, picture.rows) };
                let content_type = picture.downloaded.then_some(picture.content_type.as_str());
                match images.get(&key, content_type) {
                    State::Ready(protocol) => frame.render_widget(Image::new(protocol), rect),
                    State::Loading => label(frame, "…"),
                    State::Failed => label(frame, "Picture"),
                }
            }
        }
    }
}

fn status_label(app: &App) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let (text, color) = match &app.connection {
        Some(ConnectionState::Online) => ("● Online", Color::Green),
        Some(ConnectionState::Syncing) => ("● Syncing", Color::Yellow),
        Some(ConnectionState::Connecting) => ("● Connecting", Color::Yellow),
        Some(ConnectionState::Offline) => ("● Offline", Color::Red),
        None => ("●", Color::DarkGray),
    };
    spans.push(Span::styled(text, Style::default().fg(color)));
    if app.call.is_some()
        && !app.call_shown
        && !app.ringing()
    {
        spans.push(Span::styled(format!("  📞 {} · F2 to show", call_name(app)), Style::default().fg(Color::Green)));
    }
    spans.extend(crate::media_ui::mini_player(app));
    if let Some((notice, _)) = &app.notice {
        spans.push(Span::raw(format!("  {notice}")));
    }
    spans
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let [left, right] = Layout::horizontal([Constraint::Min(1), Constraint::Length(10)]).areas(area);
    frame.render_widget(Paragraph::new(Line::from(status_label(app))), left);
    frame.render_widget(Paragraph::new(Span::styled("F1 help", dim())).right_aligned(), right);
}

pub(crate) fn call_name(app: &App) -> String {
    let Some(call) = &app.call else { return String::new() };
    if call.link.is_some() {
        return "Call link".into();
    }
    app.conversations.iter().chain(&app.archived).find(|c| c.id == call.conversation).map(|c| c.title.clone()).unwrap_or_else(|| "Call".into())
}

fn person(app: &App, aci: &str) -> String {
    let names = app.chat.as_ref().map(|chat| chat.names.clone()).unwrap_or_default();
    timeline::names_from(&app.titles, &names, aci)
}

fn draw_call(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(call) = app.call.clone() else { return };
    let [header, video, footer] = Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)]).areas(area);
    let status = match &call.status {
        CallStatus::Ringing => "Ringing".to_owned(),
        CallStatus::Calling => "Connecting…".to_owned(),
        CallStatus::RingingThem => "Ringing…".to_owned(),
        CallStatus::Connecting => "Connecting…".to_owned(),
        CallStatus::Connected { since } => {
            let secs = ((chrono::Utc::now().timestamp_millis() - since) / 1000).max(0);
            format!("{:02}:{:02}", secs / 60, secs % 60)
        }
    };
    let title = Line::from(vec![
        Span::styled(format!(" {} ", call_name(app)), Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(status, dim()),
    ]);
    frame.render_widget(Paragraph::new(title), header);
    let on_off = |on: bool, yes: &'static str, no: &'static str| if on { yes } else { no };
    let keys = Line::from(vec![
        Span::styled(" m ", Style::default().add_modifier(Modifier::REVERSED)),
        Span::raw(format!(" {}  ", on_off(app.call_audio, "Mute", "Unmute"))),
        Span::styled(" v ", Style::default().add_modifier(Modifier::REVERSED)),
        Span::raw(format!(" {}  ", on_off(app.call_video, "Camera off", "Camera on"))),
        Span::styled(" h ", Style::default().bg(Color::Red).fg(Color::White)),
        Span::raw(" Hang up  "),
        Span::styled(" Esc ", Style::default().add_modifier(Modifier::REVERSED)),
        Span::raw(" Chats"),
    ]);
    frame.render_widget(Paragraph::new(keys), footer);

    let video_slots = app.backend().call_video().clone();
    let graphics = app.graphics.clone();
    if call.group {
        // Tiles: ours, then each participant's.
        let mut tiles: Vec<(TileId, String, Option<signal_backend::FrameSlot>)> = Vec::new();
        tiles.push((TileId::Local, "You".into(), app.call_video.then(|| video_slots.local.clone())));
        for p in crate::app::group_tiles(&call) {
            tiles.push((TileId::Member(p.demux_id), person(app, &p.aci), p.video.then(|| video_slots.group.slot(p.demux_id))));
        }
        let cols = (tiles.len() as f64).sqrt().ceil() as u16;
        let rows = (tiles.len() as u16).div_ceil(cols);
        let row_areas = Layout::vertical(vec![Constraint::Ratio(1, rows.into()); rows.into()]).split(video);
        for (n, (which, name, slot)) in tiles.into_iter().enumerate() {
            let (r, c) = (n as u16 / cols, n as u16 % cols);
            let col_areas = Layout::horizontal(vec![Constraint::Ratio(1, cols.into()); cols.into()]).split(row_areas[r as usize]);
            let tile = col_areas[c as usize];
            let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(dim()).title_bottom(format!(" {name} "));
            let inner = block.inner(tile);
            frame.render_widget(block, tile);
            let drawn = slot.is_some_and(|slot| app.video.draw(frame, &graphics, which, &slot, inner));
            if !drawn {
                frame.render_widget(Paragraph::new(Span::styled(name, dim())).centered(), centered(inner, inner.width, 1));
            }
        }
        return;
    }
    let drawn = call.remote_video && app.video.draw(frame, &graphics, TileId::Remote, &video_slots.remote, video);
    if !drawn {
        let text = if call.remote_video || !matches!(call.status, CallStatus::Connected { .. }) {
            call_name(app)
        } else {
            format!("{}'s camera is off", call_name(app))
        };
        frame.render_widget(Paragraph::new(Span::styled(text, dim())).centered(), centered(video, video.width, 1));
    }
    // Ours, small, in the corner (mirrored, as every calling app shows it),
    // where there's room for it beside theirs: over their video's first
    // cell it would keep their frame from being sent (see `Video::covered`).
    let (w, h) = ((video.width / 4).max(12), (video.height / 4).max(4));
    if app.call_video && w + 1 < video.width && h + 1 < video.height {
        let pip = Rect { x: video.right().saturating_sub(w + 1), y: video.bottom().saturating_sub(h + 1), width: w, height: h };
        frame.render_widget(Clear, pip);
        if !app.video.draw(frame, &graphics, TileId::Local, &video_slots.local, pip) {
            frame.render_widget(Paragraph::new(Span::styled("Camera…", dim())).centered(), centered(pip, pip.width, 1));
        }
    }
}

fn draw_ringing(frame: &mut Frame, app: &App) {
    let Some(call) = &app.call else { return };
    let who = match &call.ringer {
        Some(ringer) => format!("{} in {}", person(app, ringer), call_name(app)),
        None => call_name(app),
    };
    let kind = if call.video { "video call" } else { "call" };
    // In the composer, letters type: answering takes Ctrl there.
    let key = |letter: &str| if app.bare_keys_answer() { format!(" {letter} ") } else { format!(" ^{} ", letter.to_uppercase()) };
    let lines = vec![
        Line::from(Span::styled(format!("Incoming {kind}"), Style::default().add_modifier(Modifier::BOLD))),
        Line::from(who),
        Line::from(""),
        Line::from(vec![
            Span::styled(key("a"), Style::default().bg(Color::Green).fg(Color::Black)),
            Span::raw(" Answer   "),
            Span::styled(key("v"), Style::default().bg(Color::Green).fg(Color::Black)),
            Span::raw(" With video   "),
            Span::styled(key("d"), Style::default().bg(Color::Red).fg(Color::White)),
            Span::raw(" Decline"),
        ]),
    ];
    let area = centered(frame.area(), 50, 6);
    frame.render_widget(Clear, area);
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(Color::Green));
    frame.render_widget(Paragraph::new(lines).centered().block(block), area);
}

const HELP: &[(&str, &str)] = &[
    ("Tab", "Switch between the chats and the composer"),
    ("↑ ↓  j k  Enter", "Pick a chat (in the chats)"),
    ("Ctrl-N  Ctrl-P", "Next and previous chat"),
    ("/", "Search chats and messages (in the chats): ↑↓ and Enter, Esc ends"),
    ("PgUp  PgDn  Shift-↑↓", "Scroll the chat (or the mouse wheel)"),
    ("↑", "In an empty composer: choose a message, then ↑↓ j k PgUp PgDn Home End; Esc ends"),
    ("Enter  m", "The chosen message's actions"),
    ("r  e  v  f", "Reply, react, vote in a poll, forward (on the chosen message)"),
    ("l  s", "Play or pause the chosen voice message or audio, and its speed; Esc stops"),
    ("c  p  d  x  t", "Edit, pin or unpin, delete, end your poll, retry a failed send"),
    ("Enter", "Send"),
    ("Alt-Enter  Ctrl-J", "New line"),
    ("/attach <file>", "Send a file; pictures show in the chat (or drop it on the terminal after /attach)"),
    ("/record", "Record a voice message: Enter sends it, Esc throws it away"),
    ("/sticker", "Send a sticker from your packs: arrows, Tab for the next pack, Enter"),
    ("Esc", "In the composer: remove the link preview, then stop the audio"),
    ("/download", "Download the pictures on screen"),
    ("/save [path]", "Save the newest file on screen (else in the chat) to Downloads, or to a folder or file"),
    ("/accept", "Accept a message request"),
    ("/archive", "Archive the chat (/unarchive brings it back)"),
    ("/new <number|username>", "Find someone on Signal and open your chat"),
    ("/mute <time>  /unmute", "Mute the chat for 1h, 8h, 1d, 1w or always"),
    ("/pinchat  /unpinchat", "Pin the chat to the top of the list, or unpin it"),
    ("/unread  /read", "Mark the chat as unread or read"),
    ("/timer [time]", "Show the disappearing message timer, or set it: off, 4w, 1w, 1d, 8h, 1h, 5m, 30s or a custom time"),
    ("/block  /unblock", "Block or unblock the chat (asks first)"),
    ("/report [block]", "Report a message request as spam, and block it (asks first)"),
    ("/deletechat", "Delete the chat from all your devices (asks first)"),
    ("/call  /video", "Call the chat (in a group, start or join its call)"),
    ("/history  /createlink", "Call history: call back, join or delete links; make a call link"),
    ("/join <link>  /devices", "Join a call link or a group link; choose the camera, microphone and speakers"),
    ("/group", "Group settings: members (a admin, r remove, d remove and delete messages), requests (y n), invites, link, permissions"),
    ("/rename  /description", "Rename the group, or change its description (- clears it)"),
    ("/add  /leave  /endgroup", "Add people by name or number, leave the group, or end it (admins; /endgroup delete deletes its messages)"),
    ("/link  /permissions", "The group link (on, off, reset, approval on|off); who may add, edit, send"),
    ("/safety", "The safety number, to compare and mark verified (v)"),
    ("h ←  j k  l →", "From a tab's list, the rail: ↑↓ change tabs, → back to the list (or click a tab)"),
    ("/stories", "Stories: Enter views (←→ Space r 1-6 v d), x hides, t posts a text story, p a photo or video"),
    ("b  /later", "Save the chosen message for later; the Later tab: Enter opens, d done, x removes, c completed"),
    ("F2", "Back to the call"),
    ("m  v  h  Esc", "In a call: mute, camera, hang up, chats"),
    ("/  :  @", "Suggest commands, emoji (:smile) and group members (@name): ↑↓ and Enter or Tab"),
    ("/poll", "Send a poll; /vote 1 3 votes in the newest one (v in any), /endpoll ends yours"),
    ("/settings", "Notifications, privacy, chats, media auto-download and calls: ↑↓, Enter or Space changes, - steps back"),
    ("/profile", "Your name, about, username and its link"),
    ("//text", "Send text that starts with /"),
    ("Ctrl-Q  /quit", "Quit"),
];

fn draw_help(frame: &mut Frame) {
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(keys, what)| Line::from(vec![Span::styled(format!("{keys:>22}  "), Style::default().fg(Color::Cyan)), Span::raw(*what)]))
        .collect();
    let area = centered(frame.area(), 100, lines.len() as u16 + 2);
    frame.render_widget(Clear, area);
    let block = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).title(" Keys ").title_bottom(Line::from(" Esc to close ").right_aligned());
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
}
