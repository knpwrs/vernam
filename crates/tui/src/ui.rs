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

use crate::app::{App, Focus, OpenChat, Screen};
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
    app.images.begin_draw();
    app.video.begin_draw();
    // Help and an incoming call are drawn over the rest: pictures and video
    // wait (see `Video::covered`; a picture's image would be marked sent
    // without having been).
    let poll_form = app.poll_form.clone().filter(|_| app.screen == Screen::Main && !app.call_shown);
    let covered = app.help || app.ringing() || poll_form.is_some();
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

/// A one-line field's text as it fits in `width` columns, scrolled so the
/// cursor shows, and the cursor's column in it.
fn field_view(input: &crate::input::Input, width: u16) -> (String, u16) {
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

fn centered(area: Rect, width: u16, height: u16) -> Rect {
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
const HIGHLIGHT: Color = Color::Indexed(238);
const HIGHLIGHT_UNFOCUSED: Color = Color::Indexed(236);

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
fn history_hint(progress: &HistoryProgress) -> (Option<f64>, String) {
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

fn draw_main(frame: &mut Frame, app: &mut App, area: Rect) {
    let list_width = (area.width / 3).clamp(20, 36);
    let [list, chat] = Layout::horizontal([Constraint::Length(list_width), Constraint::Min(10)]).areas(area);
    draw_list(frame, app, list);
    draw_chat(frame, app, chat);
}

fn border(focused: bool) -> Style {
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
    let mut items: Vec<ListItem> = app
        .listed()
        .iter()
        .map(|c| list_item(c, inner_width, open.as_ref() == Some(&c.id), app.typing.contains_key(&c.id)))
        .collect();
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
    let mut state = ListState::default().with_selected(Some(app.cursor));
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
    let mut flags = String::new();
    if c.pinned {
        flags.push('📌');
    }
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
fn short_time(millis: i64) -> String {
    let Some(at) = Local.timestamp_millis_opt(millis).single() else { return String::new() };
    let now = Local::now();
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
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
    let [timeline_area, suggestions, composer] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(suggestions_height), Constraint::Length(composer_height)]).areas(area);
    if let Some(typeahead) = &typeahead {
        draw_suggestions(frame, typeahead, suggestions);
    }
    let mut title = vec![Span::styled(format!(" {} ", conversation.title), Style::default().add_modifier(Modifier::BOLD))];
    if !typing.is_empty() {
        title.push(Span::styled(format!("{} typing… ", typing.join(", ")), Style::default().fg(Color::Green)));
    }
    let block = Block::default().borders(Borders::TOP | Borders::LEFT | Borders::RIGHT).border_type(BorderType::Rounded).border_style(dim()).title(Line::from(title));
    let inner = block.inner(timeline_area);
    frame.render_widget(block, timeline_area);
    app.timeline_rows = inner.height;
    let group = conversation.id.as_group().is_some();
    let App { chat, images, graphics, titles, want_older, want_newer, want_fetch, video, .. } = app;
    if let Some(chat) = chat.as_mut() {
        let covered = video.covered;
        draw_timeline(frame, chat, images, graphics, titles, group, inner, covered, want_older, want_newer, want_fetch);
    }

    let focused = app.focus == Focus::Composer;
    let refused = app.cant_send();
    let hint = match refused {
        Some(why) => format!(" {why} "),
        None if focused && app.typeahead.is_some() => " ↑↓ choose · Enter or Tab pick · Esc close ".into(),
        None if focused => " Enter send · Alt-Enter new line · /help ".into(),
        None => " Tab to write ".into(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border(focused))
        .title_bottom(Line::from(Span::styled(hint, dim())).right_aligned());
    let inner = block.inner(composer);
    frame.render_widget(block, composer);
    let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(1), ..inner };
    // The rows around the cursor, when there are more than fit.
    let first = cursor.0.saturating_sub(inner.height.saturating_sub(1));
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
    group: bool,
    area: Rect,
    covered: bool,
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
        let cx = timeline::Context { width, height: area.height, graphics, name: &name, group, highlight };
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

fn call_name(app: &App) -> String {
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
    let key = |letter: &str| if app.focus == Focus::Composer { format!(" ^{} ", letter.to_uppercase()) } else { format!(" {letter} ") };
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
    ("Enter", "Send"),
    ("Alt-Enter  Ctrl-J", "New line"),
    ("/attach <file>", "Send a file; pictures show in the chat (or drop it on the terminal after /attach)"),
    ("/download", "Download the pictures on screen"),
    ("/accept", "Accept a message request"),
    ("/archive", "Archive the chat (/unarchive brings it back)"),
    ("/call  /video", "Call the chat"),
    ("F2", "Back to the call"),
    ("m  v  h  Esc", "In a call: mute, camera, hang up, chats"),
    ("/  :  @", "Suggest commands, emoji (:smile) and group members (@name): ↑↓ and Enter or Tab"),
    ("/poll", "Send a poll; /vote 1 3 votes in the newest one, /endpoll ends yours"),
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
