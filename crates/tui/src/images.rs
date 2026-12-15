//! Pictures in chats: decoded and scaled on worker threads, then kept
//! ready to draw in a cache bounded by entries and bytes. A kitty picture's
//! image is deleted from the terminal when it leaves the cache, so the
//! terminal holds only what the cache does.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use ratatui::layout::Size;
use ratatui_image::protocol::Protocol;

use crate::graphics::{self, Graphics};

/// Pictures kept ready to draw, at most.
const MAX_ENTRIES: usize = 48;
/// And at most this many bytes of them (their pixels, as sent).
const MAX_BYTES: usize = 64 << 20;
/// Threads decoding pictures. A photo decodes whole before it's scaled
/// (12 megapixels is 48 MB for a moment), so only a few at once.
const WORKERS: usize = 2;

/// A picture at a size: the same file drawn at another size is another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub path: PathBuf,
    pub size: (u16, u16),
}

pub enum State {
    Loading,
    Ready(Protocol),
    Failed,
}

struct Entry {
    state: State,
    /// The kitty image's id, for deleting it.
    id: u32,
    bytes: usize,
    /// When it was last asked for (a draw counter).
    used: u64,
}

struct Job {
    key: Key,
    /// How to decode it; `None` for a backup thumbnail, whose format
    /// nothing stores (Desktop made it), which is read from its bytes.
    content_type: Option<String>,
    id: u32,
}

/// A finished job, for [`Images::loaded`].
pub struct Loaded {
    key: Key,
    result: Result<Protocol, String>,
}

pub struct Images {
    graphics: Graphics,
    entries: HashMap<Key, Entry>,
    jobs: mpsc::Sender<Job>,
    /// Counts draws: what wasn't asked for in this one isn't on screen.
    draw: u64,
    bytes: usize,
}

impl Images {
    /// `done` is called with each finished job (on a worker thread), to
    /// hand it to the UI thread's [`Images::loaded`].
    pub fn new(graphics: Graphics, done: impl Fn(Loaded) + Send + Sync + 'static) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        let queue = Arc::new(Mutex::new(queue));
        let done = Arc::new(done);
        for n in 0..WORKERS {
            let (queue, done, graphics) = (queue.clone(), done.clone(), graphics.clone());
            let spawned = std::thread::Builder::new().name(format!("picture-{n}")).spawn(move || {
                loop {
                    // Only one worker waits on the queue at a time.
                    let job = match queue.lock() {
                        Ok(queue) => queue.recv(),
                        Err(_) => return,
                    };
                    let Ok(job) = job else { return };
                    // A decoder that panics on a stranger's file fails that
                    // picture, not the worker (two of them would stop every
                    // picture loading).
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(&graphics, &job)))
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("its decoder panicked")))
                        .map_err(|error| format!("{error:#}"));
                    if let Err(error) = &result {
                        tracing::warn!("couldn't show {}: {error}", job.key.path.display());
                    }
                    done(Loaded { key: job.key, result });
                }
            });
            if let Err(error) = spawned {
                tracing::error!(%error, "couldn't start a picture thread");
            }
        }
        Self { graphics, entries: HashMap::new(), jobs, draw: 0, bytes: 0 }
    }

    /// A new draw starts: what's asked for from now on is on screen.
    pub fn begin_draw(&mut self) {
        self.draw += 1;
    }

    /// The picture `key`, loading it if it isn't yet. `content_type` is the
    /// attachment's, which says how to decode it (`None`: a backup
    /// thumbnail, see [`Job::content_type`]).
    pub fn get(&mut self, key: &Key, content_type: Option<&str>) -> &State {
        let draw = self.draw;
        if !self.entries.contains_key(key) {
            let id = graphics::new_id();
            let _ = self.jobs.send(Job { key: key.clone(), content_type: content_type.map(str::to_owned), id });
            self.entries.insert(key.clone(), Entry { state: State::Loading, id, bytes: 0, used: draw });
        }
        let entry = self.entries.get_mut(key).expect("just inserted");
        entry.used = draw;
        &entry.state
    }

    /// A worker finished `loaded`.
    pub fn loaded(&mut self, loaded: Loaded) {
        // Gone from the cache meanwhile: nothing to keep it for.
        let Some(entry) = self.entries.get_mut(&loaded.key) else { return };
        match loaded.result {
            Ok(protocol) => {
                let size = protocol.size();
                let font = self.graphics.font();
                entry.bytes = usize::from(size.width) * usize::from(font.width) * usize::from(size.height) * usize::from(font.height) * 4;
                self.bytes += entry.bytes;
                entry.state = State::Ready(protocol);
            }
            Err(_) => entry.state = State::Failed,
        }
        self.evict();
    }

    /// Drops the least recently drawn pictures over the bounds, never one
    /// on screen (it would load again at once), deleting their kitty
    /// images.
    fn evict(&mut self) {
        let mut deleted = Vec::new();
        while self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.used < self.draw && !matches!(entry.state, State::Loading))
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest else { break };
            let entry = self.entries.remove(&key).expect("found");
            self.bytes -= entry.bytes;
            deleted.push(entry.id);
        }
        self.graphics.delete_images(&deleted);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Decodes a picture by its content type (never by sniffing its bytes,
/// but for a backup thumbnail), scales it to its cells and makes what
/// draws it.
const PICTURE_FORMATS: &[image::ImageFormat] =
    &[image::ImageFormat::Png, image::ImageFormat::Jpeg, image::ImageFormat::WebP, image::ImageFormat::Gif];

/// Anyone can send a picture: one claiming to be huge is refused before
/// it's decoded rather than taking gigabytes on each worker. 16384 pixels
/// a side and 256 MiB (64 megapixels of RGBA) is beyond any camera's photo
/// that Signal would carry.
fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits
}

fn load(graphics: &Graphics, job: &Job) -> anyhow::Result<Protocol> {
    use anyhow::Context as _;
    let file = std::io::BufReader::new(std::fs::File::open(&job.key.path)?);
    let mut reader = match &job.content_type {
        Some(content_type) => {
            let format = image::ImageFormat::from_mime_type(content_type).with_context(|| format!("can't decode {content_type}"))?;
            image::ImageReader::with_format(file, format)
        }
        None => image::ImageReader::new(file).with_guessed_format()?,
    };
    // What Signal's apps send as pictures, and nothing else: the decoders
    // the rest of the workspace enables (TIFF, BMP, ICO) aren't for files
    // from strangers.
    let format = reader.format();
    if !format.is_some_and(|format| PICTURE_FORMATS.contains(&format)) {
        anyhow::bail!("not a picture format shown here: {format:?}");
    }
    reader.limits(decode_limits());
    let image = reader.decode()?;
    let (cols, rows) = job.key.size;
    let size = graphics.fit(image.width(), image.height(), cols, rows);
    graphics.protocol(image, Size::new(size.width, size.height), job.id, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(rx: &mpsc::Receiver<Loaded>) -> Loaded {
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("loaded")
    }

    #[test]
    fn pictures_load_on_workers_and_failures_say_so() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([200, 10, 10, 255])).save(&png).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut images = Images::new(Graphics::halfblocks(), move |loaded| {
            let _ = tx.lock().unwrap().send(loaded);
        });
        images.begin_draw();
        let key = Key { path: png.clone(), size: (10, 5) };
        assert!(matches!(images.get(&key, Some("image/png")), State::Loading));
        images.loaded(wait(&rx));
        assert!(matches!(images.get(&key, Some("image/png")), State::Ready(_)));
        // Named a JPEG, it isn't decoded as anything else.
        let wrong = Key { path: png, size: (10, 5) };
        images.entries.clear();
        images.get(&wrong, Some("image/jpeg"));
        images.loaded(wait(&rx));
        assert!(matches!(images.get(&wrong, Some("image/jpeg")), State::Failed));
        // A BMP, which the workspace can decode, from a stranger: not here,
        // whether it's named one or only looks like one.
        let bmp = dir.path().join("a.bmp");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 255])).save(&bmp).unwrap();
        for content_type in [Some("image/bmp"), None] {
            let key = Key { path: bmp.clone(), size: (10, 5) };
            images.entries.clear();
            images.get(&key, content_type);
            images.loaded(wait(&rx));
            assert!(matches!(images.get(&key, content_type), State::Failed), "{content_type:?}");
        }
        let missing = Key { path: dir.path().join("gone.png"), size: (10, 5) };
        images.get(&missing, Some("image/png"));
        images.loaded(wait(&rx));
        assert!(matches!(images.get(&missing, Some("image/png")), State::Failed));
    }

    #[test]
    fn the_cache_keeps_what_is_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut images = Images::new(Graphics::halfblocks(), move |loaded| {
            let _ = tx.lock().unwrap().send(loaded);
        });
        let keys: Vec<Key> = (0..MAX_ENTRIES + 5).map(|n| Key { path: dir.path().join(format!("{n}.png")), size: (4, 2) }).collect();
        for key in &keys {
            image::RgbaImage::new(8, 8).save(&key.path).unwrap();
        }
        // All on screen in one draw: none goes, however many.
        images.begin_draw();
        for key in &keys {
            images.get(key, Some("image/png"));
        }
        for _ in &keys {
            images.loaded(wait(&rx));
        }
        assert_eq!(images.len(), keys.len());
        // The next draw shows only the last: the rest can go.
        images.begin_draw();
        images.get(keys.last().unwrap(), Some("image/png"));
        let extra = Key { path: keys[0].path.clone(), size: (5, 2) };
        images.get(&extra, Some("image/png"));
        images.loaded(wait(&rx));
        assert_eq!(images.len(), MAX_ENTRIES);
        assert!(matches!(images.get(keys.last().unwrap(), Some("image/png")), State::Ready(_)));
    }
}
