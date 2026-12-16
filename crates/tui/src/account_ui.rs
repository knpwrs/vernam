//! Drawing `/settings` and `/profile` over the chat.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use signal_backend::profiles::{ABOUT_BYTES, ABOUT_GRAPHEMES, DEFAULT_BIOS, NAME_BYTES, NAME_GRAPHEMES};
use signal_store::remaining_count;

use crate::app::App;
use crate::app::own_profile::{Page, ProfileView, Row, about_emoji};
use crate::app::settings::ROWS;
use crate::input::Input;
use crate::ui::{centered, field_view};

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn marker(on: bool) -> Span<'static> {
    Span::styled(if on { " ▸ " } else { "   " }, Style::default().fg(Color::Cyan))
}

fn chosen(on: bool) -> Style {
    if on { Style::default().add_modifier(Modifier::REVERSED) } else { Style::default() }
}

fn bold(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(format!(" {}", text.into()), Style::default().add_modifier(Modifier::BOLD)))
}

fn note(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(format!(" {}", text.into()), dim()))
}

/// The settings list: each section's title, its rows with their values,
/// and under it what the chosen row does.
pub fn draw_settings(frame: &mut Frame, app: &App) {
    let Some(view) = &app.settings else { return };
    let prefs = &app.prefs;
    let width = crate::ui::beside_rail(frame).width.min(80);
    let mut lines: Vec<Line> = Vec::new();
    let mut at = 0;
    let mut section = "";
    for (ix, (title, item)) in ROWS.iter().enumerate() {
        if *title != section {
            if !section.is_empty() {
                lines.push(Line::default());
            }
            section = title;
            lines.push(bold(*title));
        }
        let on = ix == view.cursor;
        if on {
            at = lines.len();
        }
        let label_width = usize::from(width.saturating_sub(24));
        let style = if item.disabled(prefs) { dim() } else { Style::default() };
        lines.push(Line::from(vec![
            marker(on),
            Span::styled(format!("{:<label_width$}", item.label()), style),
            Span::styled(format!(" {} ", item.value(prefs)), if item.disabled(prefs) { dim() } else { chosen(on) }),
        ]));
    }
    let mut footer = vec![note(view.item().description(prefs))];
    if let Some((_, question, _)) = &view.asked {
        footer.push(Line::from(Span::styled(format!(" {question}"), Style::default().fg(Color::Yellow))));
    }
    if let Some(text) = view.note {
        footer.push(Line::from(Span::styled(format!(" {text}"), Style::default().fg(Color::Yellow))));
    }
    let footer_height = 5;
    let area = centered(crate::ui::beside_rail(frame), width, lines.len() as u16 + footer_height + 3);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" Settings ")
        .title_bottom(Line::from(Span::styled(" ↑↓ move · Enter or Space changes (- back) · ← tabs · Esc close ", dim())).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [list, _, about] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(footer_height)]).areas(inner);
    // The chosen row stays in sight.
    let scroll = (at + 1).saturating_sub(usize::from(list.height)) as u16;
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), list);
    frame.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), about);
}

/// The profile editor's page.
pub fn draw_profile(frame: &mut Frame, app: &App, show_cursor: bool) {
    let Some(view) = &app.profile_view else { return };
    let width = frame.area().width.min(76);
    let field_width = width.saturating_sub(26);
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor = None;
    let current = view.row();
    let mut field = |lines: &mut Vec<Line<'static>>, row: Row, label: &str, input: &Input, placeholder: &str, extra: Option<String>| {
        let on = current == row;
        let (text, column) = field_view(input, field_width);
        let shown = if input.is_empty() { Span::styled(placeholder.to_owned(), dim()) } else { Span::raw(text) };
        if on {
            cursor = Some((lines.len() as u16, 3 + 20 + column));
        }
        let mut spans = vec![marker(on), Span::styled(format!("{label:<20}"), Style::default().add_modifier(Modifier::BOLD)), shown];
        if let Some(extra) = extra {
            spans.push(Span::styled(format!("  {extra}"), dim()));
        }
        lines.push(Line::from(spans));
    };
    let counter = |input: &Input, graphemes: usize, bytes: usize| remaining_count(input.text(), graphemes, bytes).map(|(left, _)| left.to_string());
    let profile = view.profile.as_ref();
    match (view.page, profile) {
        (_, None) => lines.push(note("Loading…")),
        (Page::Main, Some(profile)) => {
            let item = |lines: &mut Vec<Line<'static>>, row: Row, label: &str, value: String| {
                let on = current == row;
                lines.push(Line::from(vec![
                    marker(on),
                    Span::styled(format!("{label:<12}"), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(value, chosen(on)),
                ]));
            };
            item(&mut lines, Row::Name, "Name", profile.name().unwrap_or_else(|| "Your name".into()));
            let about = if profile.about.is_empty() {
                "About".to_owned()
            } else {
                format!("{} {}", profile.about_emoji, profile.about).trim().to_owned()
            };
            item(&mut lines, Row::About, "About", about);
            item(&mut lines, Row::Username, "Username", profile.username.clone().unwrap_or_else(|| "Username".into()));
            if profile.username.is_some() {
                item(&mut lines, Row::Link, "", "QR code or link".into());
                item(&mut lines, Row::DeleteUsername, "", "Delete username".into());
            }
            lines.push(Line::default());
            lines.push(note(if profile.username.is_some() {
                "Your username, QR code & link aren’t visible on your profile. Only share them with people you trust."
            } else {
                "People can now message you using your optional username so you don’t have to give out your phone number."
            }));
            lines.push(note("Your profile and changes to it will be visible to people you message, contacts and groups."));
        }
        (Page::Name, Some(_)) => {
            field(&mut lines, Row::Given, "First name", &view.given, "First Name (Required)", counter(&view.given, NAME_GRAPHEMES, NAME_BYTES));
            field(&mut lines, Row::Family, "Last name", &view.family, "Last Name (Optional)", counter(&view.family, NAME_GRAPHEMES, NAME_BYTES));
        }
        (Page::About, Some(_)) => {
            let emoji = about_emoji(view.emoji.text()).filter(|e| !e.is_empty() && *e != view.emoji.text().trim());
            field(&mut lines, Row::Emoji, "Emoji", &view.emoji, "An emoji, or :shortcode", emoji);
            field(&mut lines, Row::AboutText, "About", &view.about, "Write something about yourself...", counter(&view.about, ABOUT_GRAPHEMES, ABOUT_BYTES));
            lines.push(Line::default());
            for (ix, (emoji, text)) in DEFAULT_BIOS.iter().enumerate() {
                let on = current == Row::Preset(ix);
                lines.push(Line::from(vec![marker(on), Span::styled(format!("{emoji} {text}"), chosen(on))]));
            }
        }
        (Page::Username, Some(_)) => {
            field(&mut lines, Row::Nickname, "Username", &view.nickname, "Username", None);
            field(&mut lines, Row::Digits, "Digits", &view.digits, "00", None);
            lines.push(Line::default());
            let username = &view.username;
            if let Some(problem) = username.problem {
                lines.push(Line::from(Span::styled(format!(" {}", problem.message("")), Style::default().fg(Color::Red))));
            } else if username.reserving {
                lines.push(note("Checking…"));
            } else if let Some(reservation) = &username.reservation {
                lines.push(note(format!("Save to make it {}", reservation.username)));
            }
            if username.confirming {
                lines.push(note("Saving…"));
            }
            lines.push(note("Usernames are always paired with a set of numbers."));
        }
        (Page::Link, Some(profile)) => {
            let url = profile.username_link.as_ref().and_then(|link| link.url());
            match &url {
                Some(url) => lines.push(Line::from(Span::raw(format!(" {url}")))),
                // Desktop's "Something went wrong with your QR code and link".
                None => lines.push(Line::from(Span::styled(" Your QR code and link need a reset.", Style::default().fg(Color::Yellow)))),
            }
            if let Some(qr) = url.as_deref().and_then(crate::link::qr_lines)
                && qr.len() as u16 + 12 <= frame.area().height
                && qr.first().map_or(0, |l| l.spans.len()) as u16 + 4 <= width
            {
                lines.push(Line::default());
                lines.extend(qr.into_iter().map(|line| line.centered()));
            }
            lines.push(Line::default());
            lines.push(note(
                "Only share your QR code and link with people you trust. When shared others will be able to view your username and start a chat with you.",
            ));
            let on = current == Row::ResetLink;
            let label = if view.resetting_link { "Resetting link..." } else { "Reset" };
            lines.push(Line::from(vec![marker(on), Span::styled(format!(" {label} "), chosen(on))]));
        }
    }
    footer(&mut lines, view);
    // Wrapped lines take more rows.
    let inner_width = usize::from(width.saturating_sub(2).max(1));
    let rows: usize = lines.iter().map(|line| line.width().div_ceil(inner_width).max(1)).sum();
    let area = centered(frame.area(), width, rows as u16 + 2);
    frame.render_widget(Clear, area);
    let hint = match view.page {
        Page::Main => " ↑↓ move · Enter opens · Esc close ",
        Page::About => " Tab ↑↓ move · Enter saves, or picks · Esc back ",
        Page::Link => " Enter resets · Esc back ",
        _ => " Tab ↑↓ move · Enter saves · Esc back ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(format!(" {} ", view.page.title()))
        .title_bottom(Line::from(Span::styled(hint, dim())).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
    if show_cursor && let Some((row, column)) = cursor {
        frame.set_cursor_position((inner.x + column.min(inner.width.saturating_sub(1)), inner.y + row));
    }
}

/// What waits on the page: a question, a save, or why one failed.
fn footer(lines: &mut Vec<Line<'static>>, view: &ProfileView) {
    if let Some((ask, _)) = &view.asked {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(format!(" {} Enter again to go on.", ask.text()), Style::default().fg(Color::Yellow))));
    }
    if view.saving {
        lines.push(Line::default());
        lines.push(note("Saving…"));
    }
    if let Some(error) = &view.error {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(format!(" {error}"), Style::default().fg(Color::Red))));
    }
}
