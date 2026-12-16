//! Drawing the Stories tab (`app::stories`): the list in the chat list's
//! place, as the GUI's tab has it, and beside it the viewer with a story
//! drawn as the terminal can (a text story's text on its background
//! colors, a photo through the terminal's pictures, a video as a label),
//! our stories' views and replies, or the creator's form.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui_image::Image;
use signal_backend::story_feed;
use signal_store::{Story, StoryBackground, StoryContent, StoryFont, TextStory};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::app::stories::{CreatorKind, FormRow, Row, Sheet, Target, font_name};
use crate::app::App;
use crate::images::{Key, State};
use crate::input::Input;
use crate::panel::{muted, wrap};
use crate::ui::short_time;

/// Signal's blue, for what's unviewed (the GUI's ring).
const UNVIEWED: Color = Color::Rgb(0x2c, 0x58, 0xc3);

fn rgb(argb: u32) -> Color {
    Color::Rgb((argb >> 16) as u8, (argb >> 8) as u8, argb as u8)
}

fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// A box in `area`, at most `width` wide, centered.
fn frame_box(frame: &mut Frame, area: Rect, title: &str, hint: &str, width: u16) -> Rect {
    let width = width.min(area.width);
    let rect = Rect { x: area.x + area.width.saturating_sub(width) / 2, y: area.y, width, height: area.height };
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Line::from(Span::styled(format!(" {title} "), bold())))
        .title_bottom(Line::from(Span::styled(format!(" {hint} "), Style::default().fg(Color::DarkGray))).right_aligned());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

/// Draws what's beside the list: the viewer, the creator, or the keys.
/// `pictures`: nothing is over it, so a photo can be drawn (a terminal's
/// picture would show through help or a ringing call).
pub fn draw_pane(frame: &mut Frame, app: &mut App, area: Rect, pictures: bool) {
    let Some(stories) = &app.stories else { return };
    if stories.creator.is_some() {
        draw_creator(frame, app, area);
    } else if stories.viewer.is_some() {
        draw_viewer(frame, app, area, pictures);
    } else {
        crate::ui::draw_keys(
            frame,
            area,
            "Choose a story to view it",
            &["Enter  view", "x  hide or unhide", "m  go to the chat", "t  post a text story", "p  post a photo or video", "h ←  the tabs", "Esc  back to the chats"],
        );
    }
}

/// The list, in the chat list's place: chosen rows marked while it has the
/// keys (`focused`: the viewer and the creator take them).
pub fn draw_list(frame: &mut Frame, app: &App, area: Rect, focused: bool) {
    let Some(stories) = &app.stories else { return };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(crate::ui::border(focused))
        .title(" Stories ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(all) = stories.all.as_ref().filter(|_| stories.settings_loaded) else {
        frame.render_widget(Paragraph::new(Span::styled(" Loading…", muted())), inner);
        return;
    };
    let groups = app.story_groups();
    let rows = app.story_rows();
    let cursor = stories.cursor.min(rows.len().saturating_sub(1));
    let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    for (ix, row) in rows.iter().enumerate() {
        let line = match row {
            Row::Mine => {
                let mine = story_feed::my_stories(all);
                let latest = mine.last();
                let views: usize = mine.iter().map(|s| s.views.len()).sum();
                let detail = match latest {
                    None => "Add a story".to_owned(),
                    // Desktop's `MyStories__views-off`.
                    Some(story) if !stories.settings.view_receipts_on() => format!("{} · Views off", short_time(story.sent_at)),
                    Some(story) if views > 0 => format!("{} · {}", short_time(story.sent_at), story_feed::views_text(views)),
                    Some(story) => short_time(story.sent_at),
                };
                let title = if mine.is_empty() { "My Story" } else { "My Stories" };
                Line::from(vec![Span::raw("  "), Span::styled(title, bold()), Span::styled(format!("  {detail}"), muted())])
            }
            Row::Chat(chat) => {
                let Some(group) = groups.iter().find(|g| &g.chat == chat) else { continue };
                let unread = group.unread();
                let replied = group.stories.iter().any(|s| !s.replies.is_empty());
                let time = group.stories.last().map(|s| short_time(s.sent_at)).unwrap_or_default();
                let title_style = if group.hidden { muted() } else { bold() };
                Line::from(vec![
                    Span::styled(if unread { "● " } else { "○ " }, Style::default().fg(if unread { UNVIEWED } else { Color::DarkGray })),
                    Span::styled(group.title.clone(), title_style),
                    Span::styled(format!("  {time}{}", if replied { " · replied" } else { "" }), muted()),
                ])
            }
            Row::HiddenToggle => {
                let arrow = if stories.show_hidden { "▾" } else { "▸" };
                Line::from(Span::styled(format!("{arrow} Hidden stories"), muted().add_modifier(Modifier::BOLD)))
            }
        };
        lines.push((line, Some(ix)));
        // The GUI's empty list, under ours.
        if *row == Row::Mine && !groups.iter().any(|g| !g.hidden) {
            lines.push((Line::default(), None));
            lines.push((Line::from(Span::styled("  No stories", bold())), None));
            lines.push((Line::from(Span::styled("  New updates will appear here.", muted())), None));
            lines.push((Line::default(), None));
        }
    }
    let room = inner.height as usize;
    let chosen = lines.iter().position(|(_, row)| *row == Some(cursor)).unwrap_or(0);
    let first = (chosen + 1).saturating_sub(room);
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(first)
        .take(room)
        .map(|(line, row)| {
            let on = row == Some(cursor);
            let mut spans = vec![Span::styled(if on && focused { "▸ " } else { "  " }, Style::default().fg(Color::Cyan))];
            spans.extend(line.spans);
            let line = Line::from(spans);
            let highlight = if focused { crate::ui::HIGHLIGHT } else { crate::ui::HIGHLIGHT_UNFOCUSED };
            if on { line.style(Style::default().bg(highlight)) } else { line }
        })
        .collect();
    frame.render_widget(Paragraph::new(shown), inner);
}

/// Who posted the story, as the GUI's viewer heads it: "{name} to
/// {group}" for a group's.
fn poster(story: &Story, title: &str) -> String {
    match (&story.author, &story.group) {
        (None, _) => "You".to_owned(),
        (Some(_), Some(_)) => format!("{} to {title}", story.author_name.clone().unwrap_or_default()),
        (Some(_), None) => title.to_owned(),
    }
}

fn name_of(app: &App, service_id: &str) -> String {
    app.titles.get(service_id).cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| "Unknown".into())
}

fn draw_viewer(frame: &mut Frame, app: &mut App, area: Rect, pictures: bool) {
    let Some(viewer) = app.stories.as_ref().and_then(|s| s.viewer.as_ref()) else { return };
    let Some(story) = viewer.current().cloned() else { return };
    let receipts = app.stories.as_ref().is_some_and(|s| s.settings.view_receipts_on());
    let ours = story.author.is_none();
    let can_reply = app.can_reply_to_story(&story);
    let mut keys = vec!["←→ stories", "Space pause"];
    if can_reply {
        keys.extend(["r reply", "1-6 react"]);
    }
    if ours || story.group.is_some() {
        keys.push(if ours { "v views" } else { "v replies" });
    }
    if ours {
        keys.push("d delete");
    }
    keys.push("Esc back");
    let hint = keys.join(" · ");
    let title = viewer.title().to_owned();
    let inner = frame_box(frame, area, "Stories", &hint, 72);
    if inner.height < 6 || inner.width < 10 {
        return;
    }
    let Some(viewer) = app.stories.as_ref().and_then(|s| s.viewer.as_ref()) else { return };
    let count = viewer.sections.get(viewer.section).map_or(1, |s| s.stories.len());
    // Desktop's bars, one per story: those before full, this one filling.
    let progress = viewer.progress();
    let segment = (inner.width as usize + 1) / count.max(1);
    let mut bars = Vec::new();
    for ix in 0..count {
        let width = segment.saturating_sub(1).max(1);
        let fill = if ix < viewer.story { width } else if ix == viewer.story { (width as f64 * progress).round() as usize } else { 0 };
        bars.push(Span::styled("━".repeat(fill), Style::default().fg(Color::White)));
        bars.push(Span::styled("━".repeat(width - fill), Style::default().fg(Color::DarkGray)));
        bars.push(Span::raw(" "));
    }
    let buf = frame.buffer_mut();
    buf.set_line(inner.x, inner.y, &Line::from(bars), inner.width);
    let mut header = vec![Span::styled(poster(&story, &title), bold()), Span::styled(format!("  {}", short_time(story.sent_at)), muted())];
    if viewer.paused && viewer.sheet.is_none() && viewer.reply.is_none() && viewer.asked_delete.is_none() {
        header.push(Span::styled("  Paused", Style::default().fg(Color::Yellow)));
    }
    buf.set_line(inner.x, inner.y + 1, &Line::from(header), inner.width);

    // Under the story: its caption, then what can be done with it.
    let width = inner.width.saturating_sub(1) as usize;
    let mut footer: Vec<Line> = Vec::new();
    if let StoryContent::Media { caption, .. } = &story.content
        && !caption.is_empty()
    {
        footer.extend(wrap(&story_feed::short_caption(caption), width).into_iter().take(3).map(Line::from));
    }
    let mut cursor = None;
    if viewer.asked_delete.is_some() {
        let text = format!("{} Press d again to delete.", story_feed::DELETE_STORY_TEXT);
        footer.extend(wrap(&text, width).into_iter().map(|l| Line::from(Span::styled(l, Style::default().fg(Color::Yellow)))));
    } else if let Some(reply) = &viewer.reply {
        let placeholder = story_feed::reply_placeholder(&story, &title);
        let (text, column) = field_view(reply, width.saturating_sub(2));
        let shown = if reply.is_empty() { Span::styled(placeholder, muted()) } else { Span::raw(text) };
        cursor = Some((footer.len() as u16, 2 + column));
        footer.push(Line::from(vec![Span::styled("> ", Style::default().fg(Color::Cyan)), shown]));
        footer.push(Line::from(Span::styled("Enter sends · Esc cancels", muted())));
    } else if ours {
        footer.push(Line::from(Span::styled(story_feed::views_button_text(story.views.len(), story.replies.len(), receipts), bold())));
    } else if story.group.is_some() {
        if story.allows_replies {
            footer.push(Line::from(Span::styled(story_feed::group_replies_text(story.replies.len()), bold())));
        }
        if can_reply {
            footer.push(reactions_line());
        }
    } else if can_reply {
        let placeholder = story_feed::reply_placeholder(&story, &title);
        footer.push(Line::from(vec![Span::styled(format!("r {placeholder}"), bold())]));
        footer.push(reactions_line());
    }
    let footer_height = (footer.len() as u16).min(inner.height.saturating_sub(4));
    let footer_rect = Rect { x: inner.x, y: inner.y + inner.height - footer_height, width: inner.width, height: footer_height };
    let canvas_area = Rect { x: inner.x, y: inner.y + 2, width: inner.width, height: inner.height.saturating_sub(3 + footer_height) };
    let sheet = viewer.sheet;
    frame.render_widget(Paragraph::new(footer), footer_rect);
    if let Some((row, column)) = cursor {
        frame.set_cursor_position((footer_rect.x + column, footer_rect.y + row));
    }
    match sheet {
        Some(tab) => draw_sheet(frame, app, &story, tab, receipts, canvas_area),
        None => draw_story(frame, app, &story, canvas_area, pictures),
    }
}

fn reactions_line() -> Line<'static> {
    let spans: Vec<Span> = story_feed::REACTIONS.iter().enumerate().map(|(ix, emoji)| Span::raw(format!("{} {emoji}  ", ix + 1))).collect();
    Line::from(spans)
}

/// A field's text as it fits `width`, and the cursor's column in it.
fn field_view(input: &Input, width: usize) -> (String, u16) {
    let mut before = input.before_cursor().to_owned();
    while before.width() >= width.max(1) {
        let Some((cut, _)) = before.grapheme_indices(true).nth(1) else { break };
        before = before[cut..].to_owned();
    }
    let column = before.width() as u16;
    let mut text = before;
    for grapheme in input.text()[input.before_cursor().len()..].graphemes(true) {
        if text.width() + grapheme.width() > width {
            break;
        }
        text.push_str(grapheme);
    }
    (text, column)
}

/// The story itself, 9:16 as Desktop's canvas, in cells twice as tall as
/// wide.
fn draw_story(frame: &mut Frame, app: &mut App, story: &Story, area: Rect, pictures: bool) {
    let height = area.height;
    let width = ((height as f32 * 9. / 16. * 2.).round() as u16).min(area.width).max(1);
    let canvas = Rect { x: area.x + area.width.saturating_sub(width) / 2, y: area.y, width, height };
    match &story.content {
        StoryContent::Text(text) => draw_text_story(frame, text, canvas),
        StoryContent::Media { attachment, .. } => {
            fill(frame, canvas, |_, _| Color::Black);
            let label = |frame: &mut Frame, text: &str| {
                let y = canvas.y + canvas.height / 2;
                let line = Line::from(Span::styled(text.to_owned(), Style::default().fg(Color::White).bg(Color::Black))).centered();
                frame.render_widget(Paragraph::new(line), Rect { y, height: 1, ..canvas });
            };
            let Some(path) = &attachment.local_path else { return label(frame, "Downloading…") };
            if attachment.content_type.starts_with("video/") {
                // The terminal plays no video: what it is, for as long as it
                // would play.
                let length = app
                    .stories
                    .as_ref()
                    .and_then(|s| s.viewer.as_ref())
                    .and_then(|v| v.video_length)
                    .filter(|(id, _)| *id == story.id)
                    .and_then(|(_, length)| length);
                let text = match length {
                    Some(seconds) => format!("▶ Video · {}", signal_backend::video::duration_label(seconds)),
                    None => "▶ Video".to_owned(),
                };
                return label(frame, &text);
            }
            if !pictures {
                return label(frame, "Photo");
            }
            // Through the app's picture cache, which keeps only so many
            // and frees what's left the screen.
            let key = Key { path: std::path::PathBuf::from(path), size: (canvas.width, canvas.height) };
            match app.images.get(&key, Some(attachment.content_type.as_str())) {
                State::Ready(protocol) => {
                    let size = protocol.size();
                    let rect = Rect {
                        x: canvas.x + canvas.width.saturating_sub(size.width) / 2,
                        y: canvas.y + canvas.height.saturating_sub(size.height) / 2,
                        width: size.width.min(canvas.width),
                        height: size.height.min(canvas.height),
                    };
                    frame.render_widget(Image::new(protocol), rect);
                }
                State::Loading => label(frame, "…"),
                State::Failed => label(frame, "Photo"),
            }
        }
    }
}

/// Sets every cell of `rect` to the background `color(column, row)`.
fn fill(frame: &mut Frame, rect: Rect, color: impl Fn(u16, u16) -> Color) {
    let buf = frame.buffer_mut();
    for y in 0..rect.height {
        for x in 0..rect.width {
            let cell = &mut buf[(rect.x + x, rect.y + y)];
            cell.set_symbol(" ");
            cell.set_style(Style::default().bg(color(x, y)));
        }
    }
}

/// How far along a gradient at `angle` (CSS's: 0 toward the top, 90 toward
/// the right) the cell at `(u, v)` (0 to 1 across and down) is.
fn along(angle: u32, u: f32, v: f32) -> f32 {
    let radians = (angle as f32).to_radians();
    let (dx, dy) = (radians.sin(), -radians.cos());
    let reach = dx.abs() + dy.abs();
    if reach == 0. {
        return 0.;
    }
    0.5 + ((u - 0.5) * dx + (v - 0.5) * dy) / reach
}

/// A text story: its background's colors behind its text, centered, in
/// its colors (bold for the bold style; the terminal has no other fonts).
fn draw_text_story(frame: &mut Frame, story: &TextStory, canvas: Rect) {
    let background = story.background.clone();
    let (w, h) = (canvas.width.max(2) as f32 - 1., canvas.height.max(2) as f32 - 1.);
    let color_at = move |x: u16, y: u16| {
        let t = match &background {
            StoryBackground::Color(_) => 0.,
            StoryBackground::Gradient { angle, .. } => along(*angle, x as f32 / w, y as f32 / h),
        };
        rgb(story_feed::background_at(&background, t))
    };
    fill(frame, canvas, &color_at);
    let foreground = rgb(story.foreground.unwrap_or(story_feed::TEXT_WHITE));
    let mut style = Style::default().fg(foreground);
    if story.font == StoryFont::Bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if let Some(pill) = story.text_background {
        style = style.bg(rgb(pill));
    }
    let width = canvas.width.saturating_sub(4) as usize;
    let mut lines = wrap(&story.text, width);
    if let Some(preview) = &story.preview {
        lines.push(String::new());
        lines.extend(wrap(&format!("🔗 {}", preview.title.clone().unwrap_or_else(|| preview.url.clone())), width));
    }
    lines.truncate(canvas.height as usize);
    let top = canvas.y + (canvas.height.saturating_sub(lines.len() as u16)) / 2;
    let buf = frame.buffer_mut();
    for (ix, line) in lines.iter().enumerate() {
        let y = top + ix as u16;
        let x = canvas.x + canvas.width.saturating_sub(line.width() as u16) / 2;
        let cell_style = |col: u16| {
            let bg = if story.text_background.is_some() { style.bg } else { Some(color_at(col - canvas.x, y - canvas.y)) };
            Style { bg, ..style }
        };
        // Cell by cell, keeping the background's color behind each.
        let mut col = x;
        for grapheme in line.graphemes(true) {
            if col >= canvas.x + canvas.width {
                break;
            }
            buf.set_string(col, y, grapheme, cell_style(col));
            col += grapheme.width().max(1) as u16;
        }
    }
}

/// Our story's views and replies, or a group story's replies, in place of
/// the story (Desktop's `StoryViewsNRepliesModal`).
fn draw_sheet(frame: &mut Frame, app: &App, story: &Story, tab: Sheet, receipts: bool, area: Rect) {
    let width = area.width.saturating_sub(2) as usize;
    let ours = story.author.is_none();
    let views: Option<Vec<Line>> = if !ours {
        None
    } else if !receipts {
        Some(wrap(story_feed::VIEWS_OFF_TEXT, width).into_iter().map(|l| Line::from(Span::styled(l, muted()))).collect())
    } else if story.views.is_empty() {
        Some(vec![Line::from(Span::styled("No views yet", muted()))])
    } else {
        let mut views = story.views.clone();
        views.sort_by_key(|v| std::cmp::Reverse(v.at));
        Some(
            views
                .iter()
                .map(|view| {
                    let mut spans = vec![Span::raw(name_of(app, &view.viewer))];
                    if let Some(at) = view.at {
                        spans.push(Span::styled(format!("  {}", short_time(at)), muted()));
                    }
                    Line::from(spans)
                })
                .collect(),
        )
    };
    let replies: Option<Vec<Line>> = if !story.replies.is_empty() {
        let mut lines = Vec::new();
        for reply in &story.replies {
            let who = match &reply.author {
                None => "You".to_owned(),
                Some(sid) => reply.author_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| name_of(app, sid)),
            };
            lines.push(Line::from(vec![Span::styled(who, bold()), Span::styled(format!("  {}", short_time(reply.sent_at)), muted())]));
            let style = if reply.deleted { muted().add_modifier(Modifier::ITALIC) } else { Style::default() };
            lines.extend(wrap(&story_feed::reply_body(reply), width).into_iter().map(|l| Line::from(Span::styled(l, style))));
        }
        Some(lines)
    } else if story.group.is_some() {
        // Desktop says so for a group's story only.
        Some(vec![Line::from(Span::styled("No replies yet", muted()))])
    } else {
        None
    };
    let tabs = views.is_some() && replies.is_some();
    let tab = if replies.is_none() { Sheet::Views } else if views.is_none() { Sheet::Replies } else { tab };
    let mut lines = Vec::new();
    if tabs {
        let label = |this: Sheet, text: &'static str| {
            let style = if this == tab { bold().add_modifier(Modifier::REVERSED) } else { muted() };
            Span::styled(format!(" {text} "), style)
        };
        lines.push(Line::from(vec![label(Sheet::Views, "Views"), Span::raw(" "), label(Sheet::Replies, "Replies"), Span::styled("  Tab switches", muted())]));
        lines.push(Line::default());
    }
    lines.extend(match tab {
        Sheet::Views => views.unwrap_or_default(),
        Sheet::Replies => replies.unwrap_or_default(),
    });
    if story.group.is_some() && tab == Sheet::Replies && !app.can_reply_to_story(story) && story.allows_replies {
        lines.push(Line::default());
        lines.extend(wrap(story_feed::NOT_A_MEMBER_TEXT, width).into_iter().map(|l| Line::from(Span::styled(l, muted()))));
    }
    // The newest replies at the bottom stay in sight.
    let skip = lines.len().saturating_sub(area.height as usize);
    let lines: Vec<Line> = lines.into_iter().skip(skip).collect();
    let rect = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
    frame.render_widget(Paragraph::new(lines), rect);
}

fn draw_creator(frame: &mut Frame, app: &App, area: Rect) {
    let Some(stories) = &app.stories else { return };
    let Some(creator) = &stories.creator else { return };
    let title = match creator.kind {
        CreatorKind::Text => "Text story",
        CreatorKind::Media => "Photo or video story",
    };
    let inner = frame_box(frame, area, title, "Tab ↑↓ move · ←→ choose · Space picks · Enter on Send posts · Esc cancel", 80);
    let width = inner.width.saturating_sub(16) as usize;
    let groups = app.story_group_targets();
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor = None;
    for row in app.creator_rows() {
        let on = creator.row == row;
        let marker = Span::styled(if on { " ▸ " } else { "   " }, Style::default().fg(Color::Cyan));
        let label = |text: &str| Span::styled(format!("{text:<12}"), bold());
        let line = match &row {
            FormRow::Text | FormRow::Caption => {
                let (input, name, placeholder) = match (&row, creator.kind) {
                    (FormRow::Caption, _) => (&creator.caption, "Caption", "Add a message"),
                    (_, CreatorKind::Text) => (&creator.text, "Text", "Add text"),
                    (_, CreatorKind::Media) => (&creator.text, "File", "The path of a photo, or an MP4 video of up to 30 seconds"),
                };
                let (text, column) = field_view(input, width);
                if on {
                    cursor = Some((lines.len() as u16, 3 + 12 + column));
                }
                let shown = if input.is_empty() { Span::styled(placeholder.to_owned(), muted()) } else { Span::raw(text) };
                Line::from(vec![marker, label(name), shown])
            }
            FormRow::Background => {
                let backgrounds = story_feed::text_backgrounds();
                let background = &backgrounds[creator.background];
                let mut spans = vec![marker, label("Background"), Span::raw("◂ ")];
                for step in 0..8 {
                    let color = story_feed::background_at(background, step as f32 / 7.);
                    spans.push(Span::styled(" ", Style::default().bg(rgb(color))));
                }
                spans.push(Span::raw(format!(" ▸  {} of {}", creator.background + 1, backgrounds.len())));
                Line::from(spans)
            }
            FormRow::Font => {
                let font = story_feed::TEXT_FONTS[creator.font].0;
                Line::from(vec![marker, label("Style"), Span::raw(format!("◂ {} ▸", font_name(font)))])
            }
            FormRow::Target(target) => {
                if *target == Target::MyStory {
                    lines.push(Line::default());
                    lines.push(Line::from(Span::styled("   Send to", bold())));
                }
                let check = if creator.targets.contains(target) { "[x] " } else { "[ ] " };
                let (name, detail) = match target {
                    Target::MyStory => ("My Story".to_owned(), story_feed::my_story_detail(&stories.settings.my_story(), stories.settings.my_story_privacy_set)),
                    Target::List(id) => {
                        let list = stories.settings.lists.iter().find(|l| &l.id == id);
                        (list.map(|l| l.name.clone()).unwrap_or_default(), list.map(story_feed::custom_story_detail).unwrap_or_default())
                    }
                    Target::Group(id) => {
                        let group = groups.iter().find(|g| &g.id == id);
                        (group.map(|g| g.title.clone()).unwrap_or_default(), story_feed::group_story_detail(group.map_or(0, |g| g.members.len())))
                    }
                };
                Line::from(vec![marker, Span::raw(check), Span::raw(name), Span::styled(format!("  {detail}"), muted())])
            }
            FormRow::Send => {
                lines.push(Line::default());
                let style = if on { Style::default().add_modifier(Modifier::REVERSED) } else { Style::default() };
                Line::from(vec![marker, Span::styled(if creator.reading { " Reading… " } else { " Send " }, style)])
            }
        };
        lines.push(line);
    }
    let text_width = inner.width.saturating_sub(2) as usize;
    if creator.asked_privacy.is_some() {
        lines.push(Line::default());
        let text = "Choose who can view your story: My Story goes to all your Signal connections. Press Space again to share with them, or choose others in the Vernam app or on your phone.";
        lines.extend(wrap(text, text_width).into_iter().map(|l| Line::from(Span::styled(format!(" {l}"), Style::default().fg(Color::Yellow)))));
    }
    if let Some(error) = &creator.error {
        lines.push(Line::default());
        lines.extend(wrap(error, text_width).into_iter().map(|l| Line::from(Span::styled(format!(" {l}"), Style::default().fg(Color::Red)))));
    }
    // A text story's look, under the form while there's room.
    let used = lines.len() as u16;
    frame.render_widget(Paragraph::new(lines), inner);
    if creator.kind == CreatorKind::Text && inner.height > used + 6 {
        let height = (inner.height - used - 1).min(16);
        let preview = creator.text_story();
        let width = ((height as f32 * 9. / 16. * 2.).round() as u16).min(inner.width);
        let canvas = Rect { x: inner.x + inner.width.saturating_sub(width) / 2, y: inner.y + inner.height - height, width, height };
        draw_text_story(frame, &preview, canvas);
    }
    if let Some((row, column)) = cursor {
        frame.set_cursor_position((inner.x + column, inner.y + row));
    }
}
