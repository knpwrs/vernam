//! A call's video in the terminal. Each tile (their camera, ours, a group
//! member's) keeps one kitty image id: a new frame is a new image under
//! that id, which the terminal swaps in, while the cells that place it stay
//! the same, so the screen's text isn't redrawn for it. Frames go through
//! shared memory where the terminal reads it that way; otherwise they're
//! scaled down to the tile and sent compressed, at a lower rate.

use std::time::{Duration, Instant};

use image::DynamicImage;
use ratatui::Frame;
use ratatui::layout::{Rect, Size};
use ratatui_image::Image;
use ratatui_image::protocol::Protocol;
use signal_backend::FrameSlot;

use crate::graphics::{self, Graphics};

/// How often a tile takes a new frame, at most, when frames go through
/// shared memory (cheap) and when they go inline (megabytes a second).
const SHARED_INTERVAL: Duration = Duration::from_millis(1000 / 30);
const INLINE_INTERVAL: Duration = Duration::from_millis(1000 / 15);
/// The most pixels across an inline frame is sent at.
const INLINE_MAX_WIDTH: u32 = 640;

/// Which tile: one per stream, so each keeps its image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileId {
    Remote,
    Local,
    Member(u32),
}

struct Tile {
    which: TileId,
    id: u32,
    /// The frame and the area it was made for.
    seq: u64,
    area: Rect,
    made: Instant,
    protocol: Option<Protocol>,
    /// Drawn in the current draw.
    drawn: bool,
}

#[derive(Default)]
pub struct Video {
    tiles: Vec<Tile>,
    /// Something is drawn over the screen this draw (help, an incoming
    /// call): no video under it. Kitty's image goes out in its area's first
    /// cell, and a frame whose cell is drawn over is never sent, its shared
    /// memory left behind.
    pub covered: bool,
}

impl Video {
    /// Starts a draw: tiles not drawn in it are dropped at [`Video::end_draw`].
    pub fn begin_draw(&mut self) {
        for tile in &mut self.tiles {
            tile.drawn = false;
        }
    }

    /// Draws `slot`'s latest frame centered in `area`, keeping its shape.
    /// Returns whether there was a frame to draw.
    pub fn draw(&mut self, frame: &mut Frame, graphics: &Graphics, which: TileId, slot: &FrameSlot, area: Rect) -> bool {
        if self.covered || area.width == 0 || area.height == 0 {
            return false;
        }
        let Some(latest) = slot.latest() else { return false };
        let index = match self.tiles.iter().position(|tile| tile.which == which) {
            Some(index) => index,
            None => {
                self.tiles.push(Tile {
                    which,
                    id: graphics::new_id(),
                    seq: 0,
                    area: Rect::default(),
                    made: Instant::now() - INLINE_INTERVAL,
                    protocol: None,
                    drawn: false,
                });
                self.tiles.len() - 1
            }
        };
        let tile = &mut self.tiles[index];
        tile.drawn = true;
        let cells = graphics.fit(latest.width, latest.height, area.width, area.height);
        let placed = Rect {
            x: area.x + (area.width - cells.width) / 2,
            y: area.y + (area.height - cells.height) / 2,
            width: cells.width,
            height: cells.height,
        };
        let interval = if graphics.kitty() && graphics.shared_memory { SHARED_INTERVAL } else { INLINE_INTERVAL };
        let moved = placed != tile.area;
        if moved || (latest.seq != tile.seq && tile.made.elapsed() >= interval) {
            let font = graphics.font();
            let (mut max_w, max_h) = (u32::from(cells.width) * u32::from(font.width), u32::from(cells.height) * u32::from(font.height));
            if !(graphics.kitty() && graphics.shared_memory) {
                max_w = max_w.min(INLINE_MAX_WIDTH);
            }
            if let Some(rgba) = graphics::bgra_frame(&latest.bgra, latest.width, latest.height, max_w, max_h) {
                match graphics.protocol(DynamicImage::ImageRgba8(rgba), Size::new(cells.width, cells.height), tile.id, true) {
                    Ok(protocol) => tile.protocol = Some(protocol),
                    Err(error) => tracing::warn!(%error, "couldn't draw a video frame"),
                }
            }
            tile.seq = latest.seq;
            tile.area = placed;
            tile.made = Instant::now();
        }
        match &tile.protocol {
            Some(protocol) => {
                frame.render_widget(Image::new(protocol), placed);
                true
            }
            None => false,
        }
    }

    /// Ends a draw: tiles it didn't draw lose their kitty images.
    pub fn end_draw(&mut self, graphics: &Graphics) {
        let gone: Vec<u32> = self.tiles.iter().filter(|tile| !tile.drawn).map(|tile| tile.id).collect();
        self.tiles.retain(|tile| tile.drawn);
        graphics.delete_images(&gone);
    }

    /// Whether any tile is showing.
    pub fn active(&self) -> bool {
        !self.tiles.is_empty()
    }
}
