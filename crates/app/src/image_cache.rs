//! Bounded image caches.
//!
//! Without one, gpui keeps every decoded image for the life of the app. A
//! decoded photo is width × height × 4 bytes (about 48 MB for 12 megapixels),
//! so scrolling through a photo-heavy group, opening photos or browsing the
//! chat list's avatars would grow memory without limit. A cache keeps the
//! most recently drawn images within a byte budget and drops the rest, and
//! releases everything it holds when it goes.
//!
//! Views with many or large pictures have their own, so closing them frees
//! what they decoded: each chat's timeline, the image viewer, the story
//! viewer and All Media. Every other image is drawn through the app's
//! shared one ([`shared`]). A cache made with [`LruImageCache::covering`]
//! also scales what it decodes down to the size it's drawn at.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use gpui_kit::{
    AnyImageCache, App, AppContext as _, Asset as _, Entity, EntityId, ImageCache, ImageCacheElement, ImageCacheError, ImageCacheItem,
    ImageCacheProvider, ImgResourceLoader, IntoElement, ParentElement as _, RenderImage, Resource, Task, WeakEntity, Window,
};

/// Decoded bytes kept before evicting the least recently drawn image.
const BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// Never evicts an image on screen: it would only be decoded again for the
/// next frame, forever, and gpui keeps views that didn't change from frame
/// to frame without drawing them again (view retention), so an image they
/// show isn't asked for and its texture would go from under them. So once
/// a frame goes over budget, every window is drawn again in full (a
/// refresh draws retained views too), which asks for every image on
/// screen, and after that frame the least recently used of the rest go.
/// The budget can be exceeded while that many are visible.
/// How long after a round that left the cache over budget another one runs.
const RECHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

pub struct LruImageCache {
    this: WeakEntity<Self>,
    items: HashMap<u64, Item>,
    /// Least recently used first.
    order: VecDeque<u64>,
    budget: usize,
    /// Scale decoded images down until their shorter side is this many
    /// pixels, if it's longer.
    cover: Option<u32>,
    /// Bumped before each full redraw; an image drawn in it has this one.
    pass: u64,
    eviction: Eviction,
    /// Decoded bytes left by the last eviction, more than the budget when
    /// that much was on screen: until something new is decoded, another
    /// round (a full redraw of every window) would only find the same.
    after_eviction: usize,
    /// While a round leaves the cache over budget: another round, a while
    /// later, whether or not anything new is decoded by then. What was on
    /// screen may have left it (a closed picker), and nothing else would
    /// start a round to free it.
    recheck: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Eviction {
    Idle,
    /// Over budget: a full redraw comes once this frame is drawn.
    Redrawing,
    /// The full redraw is drawing: what it didn't ask for may go.
    Marking,
    /// The full redraw has asked; eviction runs once it's drawn.
    Evicting,
}

struct Item {
    load: Load,
    /// The pass it was last drawn in.
    pass: u64,
}

enum Load {
    Full(ImageCacheItem),
    Scaled(Rc<ScaledLoad>),
}

/// A load that's scaled down once decoded. Dropping it cancels the load.
struct ScaledLoad {
    result: RefCell<Option<Result<Arc<RenderImage>, ImageCacheError>>>,
    /// Views that drew it while it loaded, redrawn when it's done.
    waiting: RefCell<Vec<EntityId>>,
    task: RefCell<Option<Task<()>>>,
}

impl Load {
    fn get(&self) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        match self {
            Load::Full(item) => item.get(),
            Load::Scaled(load) => load.result.borrow().clone(),
        }
    }

    fn use_image(&self, window: &Window) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        match self {
            Load::Full(item) => item.use_image(window),
            Load::Scaled(load) => {
                let result = load.result.borrow().clone();
                if result.is_none() {
                    let view = window.current_view();
                    let mut waiting = load.waiting.borrow_mut();
                    if !waiting.contains(&view) {
                        waiting.push(view);
                    }
                }
                result
            }
        }
    }
}

impl LruImageCache {
    pub fn new(cx: &mut App) -> Entity<Self> {
        Self::with_budget(BUDGET_BYTES, cx)
    }

    pub fn with_budget(budget: usize, cx: &mut App) -> Entity<Self> {
        Self::build(budget, None, cx)
    }

    /// A cache whose images are scaled down to cover `side` pixels: for
    /// pictures drawn no bigger than that (in device pixels) on their
    /// shorter side.
    pub fn covering(side: u32, cx: &mut App) -> Entity<Self> {
        Self::build(BUDGET_BYTES, Some(side), cx)
    }

    fn build(budget: usize, cover: Option<u32>, cx: &mut App) -> Entity<Self> {
        let cache = cx.new(|cx| Self {
            this: cx.weak_entity(),
            items: HashMap::new(),
            order: VecDeque::new(),
            budget,
            cover,
            pass: 0,
            eviction: Eviction::Idle,
            after_eviction: 0,
            recheck: None,
        });
        cx.observe_release(&cache, |cache, cx| {
            for (_, item) in cache.items.drain() {
                if let Some(Ok(image)) = item.load.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        cache
    }

    fn decoded_bytes(&self) -> usize {
        self.items.values().filter_map(|item| item.load.get()?.ok()).map(|image| image_bytes(&image)).sum()
    }

    /// Moves eviction along after an image is drawn: the steps run once the
    /// frame is drawn (deferred: while a window draws, gpui has taken it out
    /// of the app, and `drop_image` wouldn't find it).
    fn after_draw(&mut self, cx: &mut App) {
        let next = match self.eviction {
            Eviction::Idle => {
                let bytes = self.decoded_bytes();
                if bytes <= self.budget || bytes <= self.after_eviction {
                    return;
                }
                Eviction::Redrawing
            }
            Eviction::Marking => Eviction::Evicting,
            _ => return,
        };
        self.step(next, cx);
    }

    fn step(&mut self, next: Eviction, cx: &mut App) {
        self.eviction = next;
        let this = self.this.clone();
        cx.defer(move |cx| {
            let _ = this.update(cx, |cache, cx| match next {
                Eviction::Redrawing => {
                    cache.pass += 1;
                    cache.eviction = Eviction::Marking;
                    cx.refresh_windows();
                }
                _ => cache.evict(cx),
            });
        });
    }

    /// Evicts least recently used images until within budget, sparing
    /// those the full redraw asked for.
    fn evict(&mut self, cx: &mut App) {
        self.eviction = Eviction::Idle;
        let mut total = self.decoded_bytes();
        let mut position = 0;
        while total > self.budget && position < self.order.len() {
            let key = self.order[position];
            if self.items.get(&key).is_some_and(|item| item.pass == self.pass) {
                position += 1;
                continue;
            }
            self.order.remove(position);
            if let Some(item) = self.items.remove(&key)
                && let Some(Ok(image)) = item.load.get()
            {
                total -= image_bytes(&image);
                cx.drop_image(image, None);
            }
        }
        self.after_eviction = total;
        self.recheck = None;
        if total > self.budget {
            self.schedule_recheck(cx);
        }
    }

    /// Another round in a while, for a cache a round left over budget.
    /// Should nothing from the cache be drawn in that round's full redraw
    /// (it never leaves `Marking`), the next check evicts: every window has
    /// drawn in full since, so has marked what it shows. Not while a window
    /// isn't shown (covered, minimized, on a sleeping display): it gets no
    /// frames, so it hasn't, and what it shows would go from under it.
    fn schedule_recheck(&mut self, cx: &mut App) {
        let this = self.this.clone();
        self.recheck = Some(cx.spawn(async move |cx| {
            cx.background_executor().timer(RECHECK_AFTER).await;
            let _ = this.update(cx, |cache, cx| match cache.eviction {
                Eviction::Marking => {
                    let windows = cx.windows();
                    let drawing = windows.into_iter().all(|handle| handle.update(cx, |_, window, _| window.is_visible()).unwrap_or(true));
                    if drawing {
                        cache.evict(cx);
                    } else {
                        cache.schedule_recheck(cx);
                    }
                }
                Eviction::Idle if cache.decoded_bytes() > cache.budget => {
                    cache.after_eviction = 0;
                    cache.step(Eviction::Redrawing, cx);
                    cache.schedule_recheck(cx);
                }
                _ => cache.recheck = None,
            });
        }));
    }

    fn start(&self, resource: &Resource, cx: &mut App) -> Load {
        let Some(side) = self.cover.filter(|_| !is_svg(resource)) else {
            return Load::Full(ImageCacheItem::new(resource, cx));
        };
        let load = Rc::new(ScaledLoad { result: RefCell::new(None), waiting: RefCell::new(Vec::new()), task: RefCell::new(None) });
        let decode = ImgResourceLoader::load(resource.clone(), cx);
        let scaled = cx.background_spawn(async move { decode.await.map(|image| cover(image, side)) });
        let weak: Weak<ScaledLoad> = Rc::downgrade(&load);
        let task = cx.spawn(async move |cx| {
            let result = scaled.await;
            // Gone (evicted or its cache dropped): nothing drew the image,
            // so it was never in a window to remove from.
            let Some(load) = weak.upgrade() else { return };
            *load.result.borrow_mut() = Some(result);
            let waiting = std::mem::take(&mut *load.waiting.borrow_mut());
            cx.update(|cx| {
                for view in waiting {
                    App::notify(cx, view);
                }
            });
        });
        *load.task.borrow_mut() = Some(task);
        Load::Scaled(load)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    pub fn loaded(&self) -> usize {
        self.items.values().filter(|item| matches!(item.load.get(), Some(Ok(_)))).count()
    }

    /// The image at `path`, once decoded.
    #[cfg(test)]
    pub fn image(&self, path: &std::path::Path) -> Option<Arc<RenderImage>> {
        let key = Self::key(&Resource::Path(path.into()));
        self.items.get(&key)?.load.get()?.ok()
    }

    /// Whether the image at `path` has finished loading, decoded or not.
    #[cfg(test)]
    pub fn has_finished(&self, path: &std::path::Path) -> bool {
        let key = Self::key(&Resource::Path(path.into()));
        self.items.get(&key).is_some_and(|item| item.load.get().is_some())
    }

    /// The shared cache (`shared`), once something has been drawn through it.
    #[cfg(test)]
    pub fn app_cache(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<AppImages>().map(|images| images.0.clone())
    }

    /// Whether the image at `path` has decoded.
    #[cfg(test)]
    pub fn has_loaded(&self, path: &std::path::Path) -> bool {
        self.image(path).is_some()
    }

    fn key(resource: &Resource) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        resource.hash(&mut hasher);
        hasher.finish()
    }
}

/// gpui draws an SVG at a scale of its own, which a scaled copy would lose.
fn is_svg(resource: &Resource) -> bool {
    match resource {
        Resource::Path(path) => path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg")),
        Resource::Uri(uri) => uri.ends_with(".svg"),
        _ => false,
    }
}

/// `image` scaled down (every frame, keeping their timing) so its shorter
/// side is `side` pixels, or as it is if that's already no longer.
fn cover(image: Arc<RenderImage>, side: u32) -> Arc<RenderImage> {
    let size = image.size(0);
    let (width, height) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
    let shorter = width.min(height);
    if shorter <= side || image.frame_count() == 0 {
        return image;
    }
    let scale = side as f64 / shorter as f64;
    let mut frames = Vec::with_capacity(image.frame_count());
    for index in 0..image.frame_count() {
        let size = image.size(index);
        let (w, h) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
        let Some(bytes) = image.as_bytes(index) else { return image };
        let (to_w, to_h) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
        let Some(scaled) = scale_frame(bytes, (w, h), (to_w, to_h)) else { return image };
        frames.push(image::Frame::from_parts(scaled, 0, 0, image.delay(index)));
    }
    Arc::new(RenderImage::new(frames))
}

/// One frame of gpui's pixels (BGRA, alpha not premultiplied) scaled to
/// `to`. Scaling treats the colour channels alike, so their order doesn't
/// matter; but it averages them as if premultiplied, so a frame with any
/// transparency is premultiplied first, or the colour hidden under clear
/// pixels (often black) would bleed into the edges.
fn scale_frame(bytes: &[u8], (w, h): (u32, u32), (to_w, to_h): (u32, u32)) -> Option<image::RgbaImage> {
    use image::imageops::{FilterType, resize};
    let filter = FilterType::Triangle;
    if bytes.chunks_exact(4).all(|pixel| pixel[3] == 255) {
        // Opaque: scaled straight from gpui's buffer, without a copy.
        let source = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w, h, bytes)?;
        return Some(resize(&source, to_w, to_h, filter));
    }
    let mut source = image::RgbaImage::from_raw(w, h, bytes.to_vec())?;
    for pixel in source.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let mut scaled = resize(&source, to_w, to_h, filter);
    for pixel in scaled.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
    Some(scaled)
}

fn image_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .map(|frame| {
            let size = image.size(frame);
            size.width.0 as usize * size.height.0 as usize * 4
        })
        .sum()
}

impl ImageCache for LruImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = Self::key(resource);
        if let Some(position) = self.order.iter().position(|k| *k == key) {
            self.order.remove(position);
        }
        self.order.push_back(key);
        if !self.items.contains_key(&key) {
            let load = self.start(resource, cx);
            self.items.insert(key, Item { load, pass: self.pass });
        }
        let pass = self.pass;
        let item = self.items.get_mut(&key).expect("inserted above");
        item.pass = pass;
        let result = item.load.use_image(window);
        self.after_draw(cx);
        result
    }
}

/// Draws `image` (sized to fill it) through the app's shared cache: style
/// the returned element as the image would be. For every small image
/// outside a view's own cache: it's scaled down to `SHARED_SIDE` pixels.
///
/// Wrapping each image, not whole windows or views: gpui paints dialogs
/// and floating elements (`deferred`) after everything else, outside every
/// cache around them, and an image without one there is kept for good; and
/// gpui-fast redraws only the view that changed (its splice) only where no
/// image cache is on the element stack, which a wrapper around a view
/// would turn off for everything inside it.
pub fn shared(image: impl IntoElement) -> ImageCacheElement {
    gpui_kit::image_cache(SharedCache).child(image)
}

/// The shorter side, in device pixels, the shared cache scales images down
/// to: what it draws is small (avatars, badges, thumbnails, stickers), at
/// most 160 points, which is 960 pixels on a Retina display at the
/// largest zoom (3x). A 12-megapixel story photo in a thumbnail takes
/// 5.6 MB, not 48. A picture drawn bigger needs a cache of its own, as the
/// story creator's photo has.
const SHARED_SIDE: u32 = 1024;

/// Provides the app's shared cache, made the first time it's asked for.
struct SharedCache;

impl ImageCacheProvider for SharedCache {
    fn provide(&mut self, _: &mut Window, cx: &mut App) -> AnyImageCache {
        if !cx.has_global::<AppImages>() {
            let cache = LruImageCache::covering(SHARED_SIDE, cx);
            cx.set_global(AppImages(cache));
        }
        cx.global::<AppImages>().0.clone().into()
    }
}

struct AppImages(Entity<LruImageCache>);

impl gpui_kit::Global for AppImages {}

#[cfg(test)]
mod tests {
    use gpui_kit::{Context, IntoElement, Render, Styled as _, TestAppContext, div, img, px};

    use super::*;

    /// A 1×1 PNG: 4 bytes once decoded.
    const PIXEL_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00,
        0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF,
        0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    /// Draws one image through the cache.
    struct Show {
        path: std::path::PathBuf,
        cache: Entity<LruImageCache>,
    }

    impl Render for Show {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().image_cache(self.cache.clone()).child(img(self.path.clone()).size(px(10.)))
        }
    }

    #[gpui_kit::test]
    fn evicts_least_recently_drawn_images_over_budget(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a.png", "b.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });
        // Room for one decoded pixel image, not two.
        let cache = cx.update(|cx| LruImageCache::with_budget(6, cx));
        let window = cx.add_window(|_, _| Show { path: a.clone(), cache: cache.clone() });
        let draw_until_loaded = |cx: &mut TestAppContext| {
            for _ in 0..200 {
                window.update(cx, |_, window, _| window.refresh()).unwrap();
                cx.run_until_parked();
                if cx.read(|cx| cache.read(cx).loaded()) >= 1 {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("image never loaded");
        };

        draw_until_loaded(cx);
        assert_eq!(cx.read(|cx| cache.read(cx).len()), 1);
        // Drawing b pushes the total over budget: a, the older one, goes.
        window.update(cx, |show, _, _| show.path = b.clone()).unwrap();
        for _ in 0..200 {
            window.update(cx, |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
            if cx.read(|cx| cache.read(cx).len()) == 1 && cx.read(|cx| cache.read(cx).loaded()) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(cx.read(|cx| (cache.read(cx).len(), cache.read(cx).loaded())), (1, 1));
    }

    /// Draws two images at once through the cache.
    struct ShowTwo {
        paths: [std::path::PathBuf; 2],
        cache: Entity<LruImageCache>,
    }

    impl Render for ShowTwo {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().image_cache(self.cache.clone()).children(self.paths.clone().map(|path| img(path).size(px(10.))))
        }
    }

    fn redraw_until(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, what: &str, done: impl Fn(&mut TestAppContext) -> bool) {
        for _ in 0..200 {
            window.update(cx, |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    #[gpui_kit::test]
    fn keeps_images_on_screen_over_budget(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.png", "b.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });
        // Room for one, but both are drawn: evicting either would only
        // decode it again next frame, forever.
        let cache = cx.update(|cx| LruImageCache::with_budget(6, cx));
        let window = cx.add_window(|_, _| ShowTwo { paths, cache: cache.clone() });
        redraw_until(cx, window.into(), "both images", |cx| cx.read(|cx| cache.read(cx).loaded()) == 2);
        for _ in 0..10 {
            window.update(cx, |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| (cache.read(cx).len(), cache.read(cx).loaded())), (2, 2));
        }
    }

    struct Toggle {
        paths: [std::path::PathBuf; 2],
        shown: bool,
        cache: Entity<LruImageCache>,
    }

    impl Render for Toggle {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let paths = if self.shown { self.paths.to_vec() } else { Vec::new() };
            div().image_cache(self.cache.clone()).children(paths.into_iter().map(|path| img(path).size(px(10.))))
        }
    }

    #[gpui_kit::test]
    fn images_over_budget_go_once_off_screen_even_with_nothing_new(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.png", "b.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });
        let cache = cx.update(|cx| LruImageCache::with_budget(6, cx));
        let window = cx.add_window(|_, _| Toggle { paths, shown: true, cache: cache.clone() });
        redraw_until(cx, window.into(), "both images", |cx| cx.read(|cx| cache.read(cx).loaded()) == 2);
        // Both on screen: kept over budget. Then neither is, and nothing
        // new is decoded to start a round.
        window.update(cx, |view, window, _| {
            view.shown = false;
            window.refresh();
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| cache.read(cx).len()), 2);
        // While the window isn't shown it draws nothing, so hasn't marked
        // what it shows: nothing goes.
        cx.simulate_window_visibility_change(window.into(), gpui_kit::WindowVisibility::Hidden);
        for _ in 0..3 {
            cx.executor().advance_clock(RECHECK_AFTER);
            cx.run_until_parked();
        }
        assert_eq!(cx.read(|cx| cache.read(cx).len()), 2);
        cx.simulate_window_visibility_change(window.into(), gpui_kit::WindowVisibility::Visible);
        for _ in 0..2 {
            cx.executor().advance_clock(RECHECK_AFTER);
            cx.run_until_parked();
        }
        assert_eq!(cx.read(|cx| cache.read(cx).len()), 1);
    }

    #[gpui_kit::test]
    fn a_covering_cache_scales_images_down_to_their_size(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let png = |name: &str, w: u32, h: u32| {
            let path = dir.path().join(name);
            image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
            path
        };
        let (large, small) = (png("large.png", 40, 20), png("small.png", 8, 4));
        let cache = cx.update(|cx| LruImageCache::covering(10, cx));
        let window = cx.add_window(|_, _| ShowTwo { paths: [large.clone(), small.clone()], cache: cache.clone() });
        redraw_until(cx, window.into(), "both images", |cx| cx.read(|cx| cache.read(cx).loaded()) == 2);
        let size = |path: &std::path::Path, cx: &mut TestAppContext| {
            let image = cx.read(|cx| cache.read(cx).image(path)).unwrap();
            let size = image.size(0);
            (size.width.0, size.height.0)
        };
        // The shorter side down to 10, keeping the shape.
        assert_eq!(size(&large, cx), (20, 10));
        // Already smaller: as it is.
        assert_eq!(size(&small, cx), (8, 4));
        let pixel = cx.read(|cx| cache.read(cx).image(&large)).unwrap().as_bytes(0).unwrap()[..4].to_vec();
        // gpui's BGRA, colors kept.
        assert_eq!(pixel, [30, 20, 10, 255]);
    }

    #[test]
    fn transparent_edges_scale_without_darkening() {
        // Red on the left, fully clear (stored as black) on the right.
        let (w, h) = (40u32, 20u32);
        let mut bgra = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(if x < w / 2 { &[0, 0, 255, 255] } else { &[0, 0, 0, 0] });
            }
        }
        let scaled = scale_frame(&bgra, (w, h), (20, 10)).unwrap();
        for pixel in scaled.pixels().filter(|p| p[3] > 0) {
            // Straight alpha again: any pixel that shows is still full red.
            assert!(pixel[2] >= 250, "{pixel:?}");
        }
        assert!(scaled.pixels().any(|p| p[3] > 0 && p[3] < 255), "the edge blends");
    }

    #[gpui_kit::test]
    fn shared_images_are_drawn_from_the_shared_cache_even_floating(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let [inline, floating] = ["inline.png", "floating.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });

        /// One image in place, one floating (deferred, as dialogs and
        /// popovers are), with no cache around either.
        struct Both([std::path::PathBuf; 2]);
        impl Render for Both {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let [inline, floating] = self.0.clone();
                div()
                    .size_full()
                    .child(shared(img(inline)).size(px(10.)))
                    .child(gpui_kit::deferred(div().child(shared(img(floating)).size(px(10.)))))
            }
        }

        let window = cx.add_window(|_, _| Both([inline.clone(), floating.clone()]));
        let loaded = |cx: &mut TestAppContext, path: &std::path::Path| {
            cx.read(|cx| LruImageCache::app_cache(cx).is_some_and(|cache| cache.read(cx).has_loaded(path)))
        };
        redraw_until(cx, window.into(), "both images", |cx| loaded(cx, &inline) && loaded(cx, &floating));
        // Drawn from the cache's copies, not second ones in gpui's own
        // (which is what a floating image without one paints).
        for path in [&inline, &floating] {
            let image = cx.read(|cx| LruImageCache::app_cache(cx).unwrap().read(cx).image(path)).unwrap();
            redraw_until(cx, window.into(), "the image's texture", |cx| window.update(cx, |_, window, _| window.has_image_atlas_entry(&image)).unwrap());
        }
    }

    #[gpui_kit::test]
    fn shared_images_are_scaled_down_to_small_pictures(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.png");
        image::RgbaImage::from_pixel(SHARED_SIDE * 2, SHARED_SIDE * 3, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
        struct Shared(std::path::PathBuf);
        impl Render for Shared {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(shared(img(self.0.clone())).size(px(10.)))
            }
        }
        let window = cx.add_window(|_, _| Shared(path.clone()));
        let image = |cx: &mut TestAppContext| cx.read(|cx| LruImageCache::app_cache(cx).and_then(|cache| cache.read(cx).image(&path)));
        redraw_until(cx, window.into(), "the photo", |cx| image(cx).is_some());
        let size = image(cx).unwrap().size(0);
        assert_eq!((size.width.0, size.height.0), (SHARED_SIDE as i32, SHARED_SIDE as i32 * 3 / 2));
    }

    #[gpui_kit::test]
    fn images_all_on_screen_over_budget_dont_redraw_every_frame(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.png", "b.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });
        let cache = cx.update(|cx| LruImageCache::with_budget(6, cx));
        let window = cx.add_window(|_, _| ShowTwo { paths, cache: cache.clone() });
        redraw_until(cx, window.into(), "both images", |cx| cx.read(|cx| cache.read(cx).loaded()) == 2);
        let rounds = cx.read(|cx| cache.read(cx).pass);
        for _ in 0..20 {
            window.update(cx, |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
        }
        // Nothing new was decoded: another round would find the same.
        assert_eq!(cx.read(|cx| cache.read(cx).pass), rounds);
    }

    /// One image, in a view of its own.
    struct One(std::path::PathBuf);

    impl Render for One {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            img(self.0.clone()).size(px(10.))
        }
    }

    /// Two views side by side, as the chat list beside a chat.
    struct Siblings {
        still: Entity<One>,
        changing: Entity<One>,
        cache: Entity<LruImageCache>,
    }

    impl Render for Siblings {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().image_cache(self.cache.clone()).child(self.still.clone()).child(self.changing.clone())
        }
    }

    #[gpui_kit::test]
    fn keeps_images_of_views_that_arent_redrawn(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c] = ["a.png", "b.png", "c.png"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, PIXEL_PNG).unwrap();
            path
        });
        // Room for one: always over budget once two show.
        let cache = cx.update(|cx| LruImageCache::with_budget(6, cx));
        let window = cx.add_window(|_, cx| Siblings { still: cx.new(|_| One(a.clone())), changing: cx.new(|_| One(b.clone())), cache: cache.clone() });
        redraw_until(cx, window.into(), "a and b", |cx| cx.read(|cx| cache.read(cx).loaded()) == 2);
        // Only the changing view is notified. (Here gpui asks the still one
        // for a again anyway; where it draws a view from the last frame
        // without asking, the full redraw before evicting is what asks.)
        let changing = window.update(cx, |view, _, _| view.changing.clone()).unwrap();
        changing.update(cx, |one, cx| {
            one.0 = c.clone();
            cx.notify();
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if cx.read(|cx| cache.read(cx).has_loaded(&c) && !cache.read(cx).has_loaded(&b)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // b went; a stayed, texture and all.
        assert!(cx.read(|cx| cache.read(cx).has_loaded(&c) && !cache.read(cx).has_loaded(&b)), "b wasn't evicted");
        assert!(cx.read(|cx| cache.read(cx).has_loaded(&a)), "a was evicted");
        let image = cx.read(|cx| cache.read(cx).image(&a)).unwrap();
        assert!(window.update(cx, |_, window, _| window.has_image_atlas_entry(&image)).unwrap());
    }
}
