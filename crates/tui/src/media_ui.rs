//! Drawing the composer's media: a voice message recording, the draft's
//! link preview, the sticker picker, and the mini player in the status
//! line.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use signal_backend::audio;

use crate::app::App;
use crate::app::compose_preview::PreviewState;
use crate::app::sticker_picker::COLUMNS;
use crate::timeline::{self, AudioProgress};

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// The audio playing, for its row in the timeline.
pub fn audio_progress(app: &App) -> Option<AudioProgress> {
    let playing = app.voice.playing.as_ref()?;
    let (position, duration) = playing.progress();
    Some(AudioProgress {
        message_id: playing.message_id,
        index: playing.index,
        playing: playing.is_playing(),
        position,
        duration,
        rate: playing.rate,
    })
}

/// Desktop's mini player, in the status line while audio is loaded: who
/// sent it, the time, and the rate.
pub fn mini_player(app: &App) -> Option<Span<'static>> {
    let playing = app.voice.playing.as_ref()?;
    let (position, _) = playing.progress();
    let icon = if playing.is_playing() { "▶" } else { "‖" };
    let text = format!("  {icon} {} · {} · {}", playing.title, audio::clock(position), audio::rate_label(playing.rate));
    Some(Span::styled(text, Style::default().fg(Color::Cyan)))
}

/// The open chat's voice message recording, in place of the composer's
/// text (the GUI's recording bar): the time and the level so far, or once
/// stopped, that it waits. With the hint for the composer's border.
pub fn recording(app: &App, width: u16) -> Option<(Line<'static>, &'static str)> {
    let chat = app.chat.as_ref()?;
    let recording = app.voice.recording_in(&chat.id)?;
    let elapsed = audio::clock(recording.elapsed().floor());
    if recording.stopped {
        let limit = recording.elapsed() >= signal_backend::recorder::MAX_SECONDS;
        let (text, hint) = if limit {
            ("Voice message recording stopped because the maximum time limit was reached.".to_owned(), " Enter send anyway · Esc discard ")
        } else {
            (format!("Voice message {elapsed}"), " Enter send · Esc discard ")
        };
        let line = Line::from(vec![Span::styled("■ ", Style::default().fg(Color::Red)), Span::raw(timeline::truncate(&text, width.saturating_sub(2)))]);
        return Some((line, hint));
    }
    // The newest levels that fit, as the GUI's bars run right to left.
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let room = usize::from(width).saturating_sub(elapsed.chars().count() + 4);
    let levels: String = recording
        .levels
        .iter()
        .rev()
        .take(room)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|level| LEVELS[((level.clamp(0., 1.) * (LEVELS.len() - 1) as f32).round() as usize).min(LEVELS.len() - 1)])
        .collect();
    let line = Line::from(vec![
        Span::styled("● ", Style::default().fg(Color::Red)),
        Span::raw(elapsed),
        Span::raw(" "),
        Span::styled(levels, Style::default().fg(Color::Red)),
    ]);
    Some((line, " Recording · Enter send · Esc cancel "))
}

/// The draft's link preview, over the composer (the GUI's card): its
/// title and site, or that it's loading.
pub fn link_preview(app: &App, width: u16) -> Option<Line<'static>> {
    let staged = app.preview_shown()?;
    let (title, site) = match &staged.state {
        PreviewState::Ready(preview) => {
            // Its host, as the GUI shows the domain.
            let site = preview.url.split_once("://").and_then(|(_, rest)| rest.split(['/', '?', '#']).next()).unwrap_or_default().to_owned();
            (preview.title.clone(), site)
        }
        _ => ("Loading preview…".to_owned(), String::new()),
    };
    let hint = "  Esc removes";
    let room = width.saturating_sub(6 + hint.chars().count() as u16);
    let site_room = room / 3;
    let site = timeline::truncate(&site, site_room);
    let title = timeline::truncate(&title, room.saturating_sub(unicode_width::UnicodeWidthStr::width(site.as_str()) as u16 + 3));
    let mut spans = vec![Span::raw(" 🔗 "), Span::styled(title, Style::default().add_modifier(Modifier::BOLD))];
    if !site.is_empty() {
        spans.push(Span::styled(format!(" · {site}"), dim()));
    }
    spans.push(Span::styled(hint, dim()));
    Some(Line::from(spans))
}

/// `/sticker`'s picker over the chat: its sections across the top, the
/// one shown's stickers in a grid (each as its emoji), and the one picked.
pub fn draw_sticker_picker(frame: &mut Frame, app: &App) {
    let Some(picker) = &app.sticker_picker else { return };
    let sections = picker.sections();
    let cell = 4u16;
    let width = (COLUMNS as u16 * cell + 4).max(44);
    let rows = sections.get(picker.section).map_or(1, |(_, s)| s.len().div_ceil(COLUMNS).max(1)) as u16;
    let height = (rows + 6).min(frame.area().height);
    let area = Rect {
        x: frame.area().x + frame.area().width.saturating_sub(width) / 2,
        y: frame.area().y + frame.area().height.saturating_sub(height) / 2,
        width: width.min(frame.area().width),
        height,
    };
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" Stickers ")
        .title_bottom(Line::from(Span::styled(" Tab next set · Enter send · Esc close ", dim())).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut lines = Vec::new();
    if picker.packs.is_none() {
        lines.push(Line::from(Span::styled(" Loading…", dim())));
    } else if sections.is_empty() {
        // The GUI's words, but for its "+": the sticker manager isn't here.
        lines.push(Line::from(Span::styled(" No sticker packs installed. Add some in Signal on your phone.", dim())));
    } else {
        let tabs: Vec<Span> = sections
            .iter()
            .enumerate()
            .flat_map(|(ix, (title, _))| {
                let title = if title.is_empty() { "Stickers".to_owned() } else { title.clone() };
                let style = if ix == picker.section { Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED) } else { dim() };
                [Span::styled(format!(" {title} "), style), Span::raw(" ")]
            })
            .collect();
        lines.push(Line::from(tabs));
        lines.push(Line::default());
        let stickers = &sections[picker.section].1;
        for (row, chunk) in stickers.chunks(COLUMNS).enumerate() {
            let spans: Vec<Span> = chunk
                .iter()
                .enumerate()
                .map(|(col, (_, sticker))| {
                    let emoji = sticker.emoji.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| "·".into());
                    // Each cell two columns for the emoji and two of space.
                    let pad = 2usize.saturating_sub(unicode_width::UnicodeWidthStr::width(emoji.as_str()));
                    let text = format!(" {emoji}{} ", " ".repeat(pad));
                    if row * COLUMNS + col == picker.cursor {
                        Span::styled(text, Style::default().bg(timeline::FOUND))
                    } else {
                        Span::raw(text)
                    }
                })
                .collect();
            lines.push(Line::from(spans));
        }
        if let Some((pack, sticker)) = stickers.get(picker.cursor) {
            lines.push(Line::default());
            let pack_title = if pack.title.is_empty() { String::new() } else { format!(" · {}", pack.title) };
            let label = format!(" {}{pack_title}", sticker.emoji.as_deref().unwrap_or("Sticker"));
            lines.push(Line::from(Span::styled(timeline::truncate(&label, inner.width), dim())));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}
