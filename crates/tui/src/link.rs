//! The linking screen's QR code, two modules to a cell (`▀`, the top one
//! as the text color and the bottom one as the background), in black and
//! white whatever the terminal's colors are, so a phone can scan it.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Modules of light around the code, as the QR spec asks.
const QUIET: usize = 4;

/// The QR code for `url`, as lines of cells.
pub fn qr_lines(url: &str) -> Option<Vec<Line<'static>>> {
    qr_bytes(url.as_bytes())
}

/// The QR code for `bytes` (a safety number's fingerprint), as lines of
/// cells.
pub fn qr_bytes(bytes: &[u8]) -> Option<Vec<Line<'static>>> {
    let code = qrcode::QrCode::new(bytes).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let dark = |x: usize, y: usize| -> bool {
        x >= QUIET && y >= QUIET && x - QUIET < width && y - QUIET < width && colors[(y - QUIET) * width + (x - QUIET)] == qrcode::Color::Dark
    };
    let side = width + 2 * QUIET;
    let color = |dark: bool| if dark { Color::Black } else { Color::White };
    let mut lines = Vec::new();
    for y in (0..side).step_by(2) {
        let spans: Vec<Span<'static>> = (0..side)
            .map(|x| {
                let (top, bottom) = (dark(x, y), y + 1 < side && dark(x, y + 1));
                Span::styled("▀", Style::default().fg(color(top)).bg(color(bottom)))
            })
            .collect();
        lines.push(Line::from(spans));
    }
    Some(lines)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_code_is_square_in_modules() {
        let lines = super::qr_lines("sgnl://linkdevice?uuid=abc&pub_key=def").unwrap();
        let cols = lines[0].spans.len();
        // Two rows of modules per line.
        assert_eq!(lines.len(), cols.div_ceil(2));
    }
}
