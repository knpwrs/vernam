//! What the terminal draws pictures with, and turning pixels into what it
//! draws. ratatui-image finds the protocol (kitty's graphics, iTerm2's,
//! sixels, else half blocks) and the cell size in pixels. Kitty's images
//! are made here rather than by its picker, to choose their ids: a video
//! tile keeps one id, so each frame replaces the last in the terminal
//! rather than piling up, and a picture's image can be deleted when it
//! leaves the cache.

use std::io::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use image::{DynamicImage, RgbaImage};
use ratatui::layout::Size;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::protocol::kitty::Kitty;
use ratatui_image::{FontSize, Resize};

use crate::args;

#[derive(Clone)]
pub struct Graphics {
    pub picker: Picker,
    /// The terminal reads kitty images from shared memory (`t=s`): a video
    /// frame is a copy into memory and a short escape, not megabytes of
    /// base64.
    pub shared_memory: bool,
    /// The terminal inflates zlib-compressed kitty images (`o=z`).
    pub compression: bool,
}

impl Graphics {
    /// Asks the terminal what it draws with. Call before reading input:
    /// the answers come on stdin.
    pub fn detect(choice: Option<args::Graphics>) -> Self {
        let options = QueryStdioOptions {
            timeout_ms: 1000,
            kitty_shared_memory_object: QueryStdioOptions::probe_kitty_smo(),
            kitty_compression: true,
            ..Default::default()
        };
        let mut picker = Picker::from_query_stdio_with_options(options).unwrap_or_else(|error| {
            tracing::warn!(%error, "the terminal didn't say how it draws pictures: half blocks");
            Picker::halfblocks()
        });
        let caps = picker.capabilities().clone();
        if let Some(choice) = choice {
            picker.set_protocol_type(match choice {
                args::Graphics::Kitty => ProtocolType::Kitty,
                args::Graphics::Sixel => ProtocolType::Sixel,
                args::Graphics::Iterm2 => ProtocolType::Iterm2,
                args::Graphics::Halfblocks => ProtocolType::Halfblocks,
            });
        }
        let graphics = Self {
            picker,
            shared_memory: caps.contains(&Capability::KittySharedMemory),
            compression: caps.contains(&Capability::KittyCompression),
        };
        tracing::info!(
            protocol = ?graphics.picker.protocol_type(),
            font = ?graphics.font(),
            shared_memory = graphics.shared_memory,
            compression = graphics.compression,
            "terminal graphics"
        );
        graphics
    }

    /// Half blocks, for tests.
    #[cfg(test)]
    pub fn halfblocks() -> Self {
        Self { picker: Picker::halfblocks(), shared_memory: false, compression: false }
    }

    pub fn kitty(&self) -> bool {
        self.picker.protocol_type() == ProtocolType::Kitty
    }

    /// A cell's size in pixels.
    pub fn font(&self) -> FontSize {
        let font = self.picker.font_size();
        FontSize::new(font.width.max(1), font.height.max(1))
    }

    /// A picture of `width` by `height` pixels fitted into at most
    /// `max_cols` by `max_rows` cells, keeping its shape: its size in
    /// cells (at least one by one).
    pub fn fit(&self, width: u32, height: u32, max_cols: u16, max_rows: u16) -> Size {
        fit(width, height, self.font(), max_cols, max_rows)
    }

    /// A protocol drawing `image` in `size` cells. A kitty image takes `id`
    /// (see [`new_id`]); `video` sends it the fastest way the terminal
    /// takes (shared memory, else compressed): a picture's image always
    /// goes inline, since one made and never drawn would leave its shared
    /// memory behind.
    pub fn protocol(&self, image: DynamicImage, size: Size, id: u32, video: bool) -> anyhow::Result<Protocol> {
        if self.kitty() {
            let image = scale_to(image, size, self.font());
            let tmux = self.picker.tmux_detected();
            let shm = video && self.shared_memory;
            let compress = video && !shm && self.compression;
            return Ok(Protocol::Kitty(Kitty::new(image, size, id, tmux, compress, shm)?));
        }
        Ok(self.picker.new_protocol(image, size, Resize::Fit(None))?)
    }

    /// Deletes kitty images by id, with their data, from the terminal.
    pub fn delete_images(&self, ids: &[u32]) {
        if !self.kitty() || ids.is_empty() {
            return;
        }
        let mut out = std::io::stdout().lock();
        for id in ids {
            let _ = out.write_all(self.passthrough(&format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")).as_bytes());
        }
        let _ = out.flush();
    }

    /// `escape` as it reaches the terminal: inside tmux, wrapped for its
    /// passthrough (each ESC doubled), as ratatui-image wraps its images,
    /// since tmux drops a graphics escape that isn't.
    fn passthrough(&self, escape: &str) -> String {
        if self.picker.tmux_detected() {
            format!("\x1bPtmux;{}\x1b\\", escape.replace('\x1b', "\x1b\x1b"))
        } else {
            escape.to_owned()
        }
    }

    /// Deletes every kitty image the terminal holds for this screen (at
    /// exit).
    pub fn delete_all_images(&self) {
        if self.kitty() {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(self.passthrough("\x1b_Ga=d,d=A,q=2\x1b\\").as_bytes());
            let _ = out.flush();
        }
    }
}

/// See [`Graphics::fit`].
pub fn fit(width: u32, height: u32, font: FontSize, max_cols: u16, max_rows: u16) -> Size {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let (cell_w, cell_h) = (f64::from(font.width.max(1)), f64::from(font.height.max(1)));
    // Pixels a cell box holds at most, then the scale that fits.
    let scale = (f64::from(max_cols) * cell_w / width).min(f64::from(max_rows) * cell_h / height);
    let cols = (width * scale / cell_w).round().clamp(1.0, f64::from(max_cols.max(1)));
    let rows = (height * scale / cell_h).round().clamp(1.0, f64::from(max_rows.max(1)));
    Size::new(cols as u16, rows as u16)
}

/// Scales `image` down to the pixels `size` cells hold, if it's bigger:
/// the terminal scales it to the cells anyway, and fewer pixels are less to
/// send.
fn scale_to(image: DynamicImage, size: Size, font: FontSize) -> DynamicImage {
    let (width, height) = (u32::from(size.width) * u32::from(font.width), u32::from(size.height) * u32::from(font.height));
    if image.width() <= width && image.height() <= height {
        return image;
    }
    image.resize(width.max(1), height.max(1), image::imageops::FilterType::Triangle)
}

/// A kitty image id no other image of this process has. The top byte is
/// kept nonzero, apart from the low ids other programs tend to use.
pub fn new_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    // Different per run, so a terminal still holding a crashed run's
    // images doesn't show one of them in place of ours.
    let seed = || std::process::id().wrapping_mul(2_654_435_761) & 0x00ff_ff00;
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    0x0100_0000 | (seed().wrapping_add(n) & 0x00ff_ffff)
}

/// A BGRA frame (as calls hand them over) scaled by nearest neighbor to at
/// most `max_width` by `max_height`, keeping its shape, as RGBA. Video
/// frames come 30 times a second, so this is one pass with no filtering.
pub fn bgra_frame(bgra: &[u8], width: u32, height: u32, max_width: u32, max_height: u32) -> Option<RgbaImage> {
    // In u64: a frame's size comes from the far end.
    if width == 0 || height == 0 || (bgra.len() as u64) < u64::from(width) * u64::from(height) * 4 {
        return None;
    }
    let scale = (f64::from(max_width.max(1)) / f64::from(width)).min(f64::from(max_height.max(1)) / f64::from(height)).min(1.0);
    let out_w = ((f64::from(width) * scale).round() as u32).max(1);
    let out_h = ((f64::from(height) * scale).round() as u32).max(1);
    let mut rgba = Vec::with_capacity((out_w * out_h * 4) as usize);
    for y in 0..out_h {
        let sy = (u64::from(y) * u64::from(height) / u64::from(out_h)) as usize;
        let row = &bgra[sy * width as usize * 4..(sy + 1) * width as usize * 4];
        for x in 0..out_w {
            let sx = (u64::from(x) * u64::from(width) / u64::from(out_w)) as usize * 4;
            rgba.extend_from_slice(&[row[sx + 2], row[sx + 1], row[sx], 255]);
        }
    }
    RgbaImage::from_raw(out_w, out_h, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_their_cells_keeping_their_shape() {
        let font = FontSize::new(10, 20);
        // 400x200 px is 40x10 cells: fits 40x16 as it is.
        assert_eq!(fit(400, 200, font, 40, 16), Size::new(40, 10));
        // Twice as big: halved.
        assert_eq!(fit(800, 400, font, 40, 16), Size::new(40, 10));
        // Tall: the rows bound it (320 of 800 px high, so 80 px wide).
        assert_eq!(fit(200, 800, font, 40, 16), Size::new(8, 16));
        // Never nothing.
        assert_eq!(fit(1, 1000, font, 40, 16), Size::new(1, 16));
    }

    #[test]
    fn frames_scale_down_and_swap_to_rgba() {
        // 4x2 BGRA: blue, green, red, white in each row.
        let px = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 255, 255]];
        let bgra: Vec<u8> = (0..2).flat_map(|_| px.iter().flatten().copied()).collect();
        let full = bgra_frame(&bgra, 4, 2, 100, 100).unwrap();
        assert_eq!(full.dimensions(), (4, 2), "never scaled up");
        assert_eq!(full.get_pixel(0, 0).0, [0, 0, 255, 255], "blue");
        assert_eq!(full.get_pixel(2, 1).0, [255, 0, 0, 255], "red");
        let half = bgra_frame(&bgra, 4, 2, 2, 100).unwrap();
        assert_eq!(half.dimensions(), (2, 1));
        assert_eq!(half.get_pixel(1, 0).0, [255, 0, 0, 255]);
        assert!(bgra_frame(&bgra[..8], 4, 2, 2, 2).is_none(), "short");
    }

    #[test]
    fn ids_differ() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert!(a >> 24 != 0 && b >> 24 != 0);
    }
}
