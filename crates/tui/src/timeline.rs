//! A chat's messages laid out in rows of a width: headers, wrapped text,
//! pictures (a block of rows each), reactions, and Desktop's notices.

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{Local, TimeZone as _};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use signal_store::{AttachmentMeta, DeliveryStatus, Direction, MentionSpan, Message, StyleSpan, TextStyle, ViewOnce};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::graphics::Graphics;

/// The columns message text is indented by.
const INDENT: u16 = 2;
/// The biggest a picture is drawn, in cells.
const PICTURE_COLS: u16 = 48;
const PICTURE_ROWS: u16 = 16;
/// A message from the same person within this long of the last one goes
/// under its header.
const GROUP_WITHIN_MS: i64 = 5 * 60 * 1000;

pub enum Row {
    Text(Line<'static>),
    /// Row `row` of picture `picture` (an index into [`Laid::pictures`]).
    Picture { picture: usize, row: u16 },
}

/// A picture in the timeline.
pub struct Picture {
    pub message_id: i64,
    pub index: usize,
    /// The file, or its thumbnail from the backup until it's downloaded.
    pub path: Option<PathBuf>,
    /// The file itself is here (not only a thumbnail).
    pub downloaded: bool,
    pub content_type: String,
    /// Its size in cells, and where it starts.
    pub cols: u16,
    pub rows: u16,
    pub indent: u16,
}

#[derive(Default)]
pub struct Laid {
    pub rows: Vec<Row>,
    pub pictures: Vec<Picture>,
    /// Each message's first row.
    pub starts: HashMap<i64, usize>,
}

/// What laying out needs besides the messages.
pub struct Context<'a> {
    pub width: u16,
    /// The timeline's height: a picture is drawn only whole, so never
    /// taller than this.
    pub height: u16,
    pub graphics: &'a Graphics,
    /// People's names by service id.
    pub name: &'a dyn Fn(&str) -> String,
    pub group: bool,
    /// A message jumped to from search, drawn highlighted.
    pub highlight: Option<i64>,
}

/// Lays out `messages` (oldest first).
pub fn layout(messages: &[Message], cx: &Context) -> Laid {
    let mut laid = Laid::default();
    let width = cx.width.max(INDENT + 8);
    let mut previous: Option<&Message> = None;
    for message in messages {
        let day = local(message.sent_at).date_naive();
        if previous.is_none_or(|p| local(p.sent_at).date_naive() != day) {
            let label = local(message.sent_at).format(" %a, %b %-d, %Y ").to_string();
            laid.rows.push(Row::Text(centered(&label, width, Style::default().fg(Color::DarkGray), '─')));
        }
        let first = laid.rows.len();
        laid.starts.insert(message.id, first);
        if let Some(notice) = &message.notice {
            let text = signal_backend::notice_text::notice_text(notice, |sid| (cx.name)(sid));
            for line in wrap(&[(text, Style::default())], width.saturating_sub(4)) {
                let text: String = line.iter().map(|(g, _)| g.as_str()).collect();
                laid.rows.push(Row::Text(centered(&text, width, Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC), ' ')));
            }
            highlight(&mut laid, first, message.id, cx);
            previous = Some(message);
            continue;
        }
        let continued = previous.is_some_and(|p| {
            p.notice.is_none()
                && p.direction == message.direction
                && p.author == message.author
                && message.sent_at - p.sent_at < GROUP_WITHIN_MS
                && local(p.sent_at).date_naive() == day
        });
        if !continued {
            laid.rows.push(Row::Text(header(message, cx)));
        } else if matches!(message.status, DeliveryStatus::Failed | DeliveryStatus::PartialSent) {
            // Without a header, still flagged, as the GUI flags both.
            let label = if message.status == DeliveryStatus::Failed { "  ! Not sent" } else { "  ! Partly sent" };
            laid.rows.push(Row::Text(Line::from(Span::styled(label, Style::default().fg(Color::Red)))));
        }
        body(&mut laid, message, width, cx);
        highlight(&mut laid, first, message.id, cx);
        previous = Some(message);
    }
    laid
}

/// The rows from `first` on, highlighted if they're the message jumped to.
fn highlight(laid: &mut Laid, first: usize, id: i64, cx: &Context) {
    if cx.highlight != Some(id) {
        return;
    }
    for row in &mut laid.rows[first..] {
        if let Row::Text(line) = row {
            line.style = line.style.bg(FOUND);
        }
    }
}

/// A found message's background: the chat list's highlight.
pub const FOUND: Color = Color::Indexed(238);

fn local(millis: i64) -> chrono::DateTime<Local> {
    Local.timestamp_millis_opt(millis).single().unwrap_or_else(Local::now)
}

/// An author's color: theirs for the chat's one other person, else by
/// their id, from the terminal's palette.
fn author_color(author: &str) -> Color {
    const COLORS: [Color; 6] = [Color::Cyan, Color::Magenta, Color::Yellow, Color::Green, Color::Blue, Color::LightRed];
    let hash = author.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    COLORS[hash as usize % COLORS.len()]
}

fn header(message: &Message, cx: &Context) -> Line<'static> {
    let time = local(message.sent_at).format("%H:%M").to_string();
    let mut spans = vec![Span::styled(format!("{time} "), Style::default().fg(Color::DarkGray))];
    match (message.direction, &message.author) {
        (Direction::Outgoing, _) => spans.push(Span::styled("You", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))),
        (Direction::Incoming, Some(author)) => {
            let name = message.author_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| (cx.name)(author));
            let color = if cx.group { author_color(author) } else { Color::Cyan };
            spans.push(Span::styled(name, Style::default().fg(color).add_modifier(Modifier::BOLD)));
        }
        (Direction::Incoming, None) => spans.push(Span::raw("?")),
    }
    if message.direction == Direction::Outgoing {
        let (mark, color) = match message.status {
            DeliveryStatus::Sending => ("…", Color::DarkGray),
            DeliveryStatus::Sent => ("✓", Color::DarkGray),
            DeliveryStatus::Delivered => ("✓✓", Color::DarkGray),
            DeliveryStatus::Read | DeliveryStatus::Viewed => ("✓✓", Color::Blue),
            DeliveryStatus::Failed => ("! Not sent", Color::Red),
            DeliveryStatus::PartialSent => ("! Partly sent", Color::Red),
            #[allow(unreachable_patterns)]
            _ => ("", Color::DarkGray),
        };
        spans.push(Span::styled(format!(" {mark}"), Style::default().fg(color)));
    }
    if message.edited {
        spans.push(Span::styled(" (edited)", Style::default().fg(Color::DarkGray)));
    }
    if message.expires_in > 0 {
        spans.push(Span::styled(" ⏱", Style::default().fg(Color::DarkGray)));
    }
    Line::from(spans)
}

fn body(laid: &mut Laid, message: &Message, width: u16, cx: &Context) {
    let text_width = width - INDENT;
    let dim = Style::default().fg(Color::DarkGray);
    if message.deleted && !message.kept_deleted {
        push_wrapped(laid, &[("This message was deleted.".into(), dim.add_modifier(Modifier::ITALIC))], text_width);
        return;
    }
    // A view-once message shows only what it is, as the GUI's label does
    // (`view_once_label`): its picture is neither fetched nor drawn. The
    // GUI opens it on a click; the terminal has no viewer to open it in, so
    // it's left for the phone or the app (a deliberate difference).
    if let Some(view_once) = message.view_once {
        let first = message.attachments.first();
        let label = if message.direction == Direction::Outgoing {
            "View Once Media"
        } else {
            match (view_once, first) {
                (ViewOnce::Viewed, _) => "Viewed",
                (ViewOnce::Ready, Some(a)) if a.content_type.starts_with("video/") || a.gif => "View Once Video",
                (ViewOnce::Ready, Some(_)) => "View Once Photo",
                (ViewOnce::Gone, _) => "View once media is not available",
                _ => "Can't download view once media",
            }
        };
        push_wrapped(laid, &[(format!("◌ {label}"), dim.add_modifier(Modifier::ITALIC))], text_width);
        return;
    }
    if let Some(quote) = &message.quote {
        let who = if quote.author.is_none() { "You".to_owned() } else { quote.author_name.clone() };
        let text = quote.text.lines().next().unwrap_or_default();
        let line = truncate(&format!("▎ {who}: {text}"), text_width);
        laid.rows.push(Row::Text(Line::from(vec![Span::raw(" ".repeat(INDENT.into())), Span::styled(line, dim)])));
    }
    for (index, attachment) in message.attachments.iter().enumerate() {
        attachment_rows(laid, message.id, index, attachment, text_width, cx);
    }
    if let Some(poll) = &message.poll {
        poll_rows(laid, poll, text_width);
    } else if !message.body.is_empty() {
        push_wrapped(laid, &styled_body(&message.body, &message.styles, &message.mentions), text_width);
    }
    // Only the start of a long text, till the rest comes: said as the GUI's
    // `long_text_tail` says it (a failed one is tried again by /download).
    if let Some(long) = &message.long_text {
        let label = match long.state {
            signal_store::LongTextState::Downloading => "… Downloading",
            signal_store::LongTextState::Failed => "… Download Full Message (/download)",
            signal_store::LongTextState::TooBig => "… Message too long to display more",
        };
        let line = truncate(label, text_width);
        laid.rows.push(Row::Text(Line::from(vec![Span::raw(" ".repeat(INDENT.into())), Span::styled(line, dim)])));
    }
    if let Some(preview) = &message.link_preview {
        let title = preview.title.as_deref().filter(|t| !t.is_empty()).unwrap_or(&preview.url);
        let line = truncate(&format!("🔗 {title}"), text_width);
        laid.rows.push(Row::Text(Line::from(vec![Span::raw(" ".repeat(INDENT.into())), Span::styled(line, dim)])));
    }
    if !message.reactions.is_empty() {
        // Each emoji once, with how many chose it, in first-chosen order.
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for reaction in &message.reactions {
            match counts.iter_mut().find(|(emoji, _)| *emoji == reaction.emoji) {
                Some((_, n)) => *n += 1,
                None => counts.push((&reaction.emoji, 1)),
            }
        }
        let text: Vec<String> = counts.iter().map(|(emoji, n)| if *n > 1 { format!("{emoji} {n}") } else { (*emoji).to_owned() }).collect();
        laid.rows.push(Row::Text(Line::from(vec![Span::raw(" ".repeat(INDENT.into())), Span::raw(text.join("  "))])));
    }
}

/// A picture as a block of rows; anything else as a line saying what it is.
fn attachment_rows(laid: &mut Laid, message_id: i64, index: usize, attachment: &AttachmentMeta, width: u16, cx: &Context) {
    let dim = Style::default().fg(Color::DarkGray);
    let picture = attachment.content_type.starts_with("image/") && !attachment.gif;
    if picture {
        let (max_cols, max_rows) = if attachment.sticker { (PICTURE_COLS / 3, PICTURE_ROWS / 2) } else { (PICTURE_COLS, PICTURE_ROWS) };
        let max_rows = max_rows.min(cx.height.max(1));
        let (w, h) = match (attachment.width, attachment.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
            // A guess until it's decoded: 4:3.
            _ => (4 * u32::from(cx.graphics.font().width) * 10, 3 * u32::from(cx.graphics.font().width) * 10),
        };
        let size = cx.graphics.fit(w, h, max_cols.min(width), max_rows);
        let path = attachment.local_path.as_ref().map(PathBuf::from).or_else(|| attachment.thumbnail_path.as_ref().map(PathBuf::from));
        laid.pictures.push(Picture {
            message_id,
            index,
            path,
            downloaded: attachment.local_path.is_some(),
            content_type: attachment.content_type.clone(),
            cols: size.width,
            rows: size.height,
            indent: INDENT,
        });
        let picture = laid.pictures.len() - 1;
        for row in 0..size.height {
            laid.rows.push(Row::Picture { picture, row });
        }
        return;
    }
    let name = attachment.file_name.clone().unwrap_or_default();
    let what = if attachment.voice {
        "🎤 Voice message".to_owned()
    } else if attachment.gif {
        "GIF".to_owned()
    } else if attachment.content_type.starts_with("video/") {
        format!("🎞 Video {name}")
    } else if attachment.content_type.starts_with("audio/") {
        format!("🎵 {name}")
    } else {
        format!("📎 {name} ({})", size_label(attachment.size))
    };
    let line = truncate(&what, width);
    laid.rows.push(Row::Text(Line::from(vec![Span::raw(" ".repeat(INDENT.into())), Span::styled(line, dim)])));
}

fn size_label(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1 << 20)),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

/// The body with its formatting. A spoiler shows `■` for each character,
/// as Desktop's previews do: there's nothing to click to reveal it.
fn styled_body(body: &str, style_spans: &[StyleSpan], mentions: &[MentionSpan]) -> Vec<(String, Style)> {
    let mut styles = vec![Style::default(); body.len()];
    let mut spoiler = vec![false; body.len()];
    for span in style_spans {
        let range = span.start.min(body.len())..(span.start + span.len).min(body.len());
        for at in range {
            match span.style {
                TextStyle::Bold => styles[at] = styles[at].add_modifier(Modifier::BOLD),
                TextStyle::Italic => styles[at] = styles[at].add_modifier(Modifier::ITALIC),
                TextStyle::Strikethrough => styles[at] = styles[at].add_modifier(Modifier::CROSSED_OUT),
                TextStyle::Monospace => styles[at] = styles[at].fg(Color::Yellow),
                TextStyle::Spoiler => spoiler[at] = true,
            }
        }
    }
    for span in mentions {
        for at in span.start.min(body.len())..(span.start + span.len).min(body.len()) {
            styles[at] = styles[at].fg(Color::LightBlue).add_modifier(Modifier::BOLD);
        }
    }
    let mut out = Vec::new();
    for (at, grapheme) in body.grapheme_indices(true) {
        // Hidden if any of it is: a spoiler can start inside a grapheme
        // (at an accent, or in an emoji sequence).
        let hidden = spoiler[at..at + grapheme.len()].iter().any(|&s| s);
        let text = if hidden && grapheme != "\n" { "■" } else { grapheme };
        out.push((text.to_owned(), styles[at]));
    }
    out
}

/// A poll, as the GUI's `render_poll` shows it: the question, Desktop's
/// status line, and each option with its votes, numbered for `/vote`,
/// a filled mark where we chose.
fn poll_rows(laid: &mut Laid, poll: &signal_store::Poll, width: u16) {
    let dim = Style::default().fg(Color::DarkGray);
    push_wrapped(laid, &[(format!("📊 {}", poll.question), Style::default().add_modifier(Modifier::BOLD))], width);
    push_wrapped(laid, &[(crate::poll::status_text(poll).to_owned(), dim)], width);
    let tally = poll.tally();
    let chosen = tally.chosen();
    let most = tally.most();
    for (ix, option) in poll.options.iter().enumerate() {
        let mark = match (poll.allow_multiple, chosen.contains(&(ix as u32))) {
            (true, true) => "☑",
            (true, false) => "☐",
            (false, true) => "◉",
            (false, false) => "○",
        };
        let count = tally.count(ix);
        // Ended: the winning options stand out.
        let style = if poll.ended && most > 0 && count == most { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() };
        let mut text = vec![(format!("{}. {mark} ", ix + 1), dim), (option.clone(), style)];
        if tally.total_votes > 0 {
            text.push((format!("  {count}"), dim));
        }
        push_wrapped(laid, &text, width);
    }
    let footer = match tally.total_votes {
        _ if tally.pending.is_some() => "Sending your vote…".to_owned(),
        0 => "No votes".to_owned(),
        1 => "1 vote".to_owned(),
        n => format!("{n} votes"),
    };
    push_wrapped(laid, &[(footer, dim)], width);
}

fn push_wrapped(laid: &mut Laid, text: &[(String, Style)], width: u16) {
    for line in wrap(text, width) {
        let mut spans = vec![Span::raw(" ".repeat(INDENT.into()))];
        spans.extend(line.into_iter().map(|(g, style)| Span::styled(g, style)));
        laid.rows.push(Row::Text(Line::from(spans)));
    }
}

/// Wraps styled text (strings of whole graphemes) to `width` columns, at
/// spaces where it can, mid-word where a word is longer than a line.
pub fn wrap(text: &[(String, Style)], width: u16) -> Vec<Vec<(String, Style)>> {
    let width = usize::from(width.max(1));
    // Graphemes, one each.
    let graphemes: Vec<(&str, Style)> =
        text.iter().flat_map(|(s, style)| s.graphemes(true).map(move |g| (g, *style))).collect();
    let mut lines = Vec::new();
    for paragraph in graphemes.split(|(g, _)| *g == "\n") {
        let mut line: Vec<(&str, Style)> = Vec::new();
        let mut line_width = 0;
        // Words with the spaces after them.
        let mut words: Vec<&[(&str, Style)]> = Vec::new();
        let mut start = 0;
        for (ix, (g, _)) in paragraph.iter().enumerate() {
            if *g == " " && paragraph.get(ix + 1).is_none_or(|(next, _)| *next != " ") {
                words.push(&paragraph[start..=ix]);
                start = ix + 1;
            }
        }
        if start < paragraph.len() {
            words.push(&paragraph[start..]);
        }
        for word in words {
            let trimmed_width: usize = word.iter().rev().skip_while(|(g, _)| *g == " ").map(|(g, _)| g.width()).sum();
            if line_width + trimmed_width > width && !line.is_empty() {
                lines.push(finish(&line));
                line.clear();
                line_width = 0;
            }
            for (g, style) in word {
                let w = g.width();
                if line_width + w > width && !line.is_empty() {
                    if *g == " " {
                        continue;
                    }
                    lines.push(finish(&line));
                    line.clear();
                    line_width = 0;
                }
                line.push((g, *style));
                line_width += w;
            }
        }
        lines.push(finish(&line));
    }
    lines
}

/// A wrapped line without its trailing spaces, its runs of one style
/// joined.
fn finish(line: &[(&str, Style)]) -> Vec<(String, Style)> {
    let end = line.iter().rposition(|(g, _)| *g != " ").map_or(0, |ix| ix + 1);
    let mut out: Vec<(String, Style)> = Vec::new();
    for (g, style) in &line[..end] {
        match out.last_mut() {
            Some((text, last)) if last == style => text.push_str(g),
            _ => out.push(((*g).to_owned(), *style)),
        }
    }
    out
}

/// `text` cut to `width` columns, with `…` when cut.
pub fn truncate(text: &str, width: u16) -> String {
    let width = usize::from(width);
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        if used + g.width() + 1 > width {
            break;
        }
        out.push_str(g);
        used += g.width();
    }
    out.push('…');
    out
}

/// `text` centered in `width`, padded with `fill`.
fn centered(text: &str, width: u16, style: Style, fill: char) -> Line<'static> {
    let text = truncate(text, width);
    let pad = usize::from(width).saturating_sub(text.width());
    let (left, right) = (pad / 2, pad - pad / 2);
    let fill = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    Line::from(Span::styled(format!("{}{text}{}", fill(left), fill(right)), style))
}

/// People's names for a chat: the direct chats' titles, then the names
/// looked up for its members, then the name a message came with.
pub fn names_from(titles: &HashMap<String, String>, looked_up: &HashMap<String, String>, sid: &str) -> String {
    titles
        .get(sid)
        .or_else(|| looked_up.get(sid))
        .cloned()
        .unwrap_or_else(|| sid.get(..8).unwrap_or(sid).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: Vec<Vec<(String, Style)>>) -> Vec<String> {
        lines.into_iter().map(|line| line.into_iter().map(|(s, _)| s).collect()).collect()
    }

    #[test]
    fn wraps_at_spaces_and_breaks_long_words() {
        let text = |s: &str| vec![(s.to_owned(), Style::default())];
        assert_eq!(plain(wrap(&text("the quick brown fox"), 10)), ["the quick", "brown fox"]);
        assert_eq!(plain(wrap(&text("abcdefghijkl"), 5)), ["abcde", "fghij", "kl"]);
        assert_eq!(plain(wrap(&text("one\n\ntwo"), 10)), ["one", "", "two"]);
        assert_eq!(plain(wrap(&text("日本語の文"), 4)), ["日本", "語の", "文"]);
        assert_eq!(plain(wrap(&text(""), 4)), [""]);
    }

    #[test]
    fn styles_survive_wrapping() {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let lines = wrap(&[("hello ".into(), Style::default()), ("bold world".into(), bold)], 12);
        assert_eq!(lines[0], vec![("hello ".into(), Style::default()), ("bold".into(), bold)]);
        assert_eq!(lines[1], vec![("world".into(), bold)]);
    }

    #[test]
    fn spoilers_never_show() {
        let spans = [StyleSpan { start: 9, len: 8, style: TextStyle::Spoiler }];
        let text: String = styled_body("the end: they win", &spans, &[]).into_iter().map(|(s, _)| s).collect();
        assert_eq!(text, "the end: ■■■■■■■■");
        // One starting at the accent of "é" (e, then U+0301) hides it all.
        let spans = [StyleSpan { start: 4, len: 2, style: TextStyle::Spoiler }];
        let text: String = styled_body("cafe\u{301}!", &spans, &[]).into_iter().map(|(s, _)| s).collect();
        assert_eq!(text, "caf■!");
    }

    #[test]
    fn truncates_with_an_ellipsis() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
    }
}
