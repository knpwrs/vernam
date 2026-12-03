//! Preparing images to send: lossless optimization and metadata stripping.
//! And keeping received photos smaller (`compact_received`, `compact_file`):
//! the same lossless optimization, with all their metadata kept.
//!
//! - PNG: oxipng at its maximum preset (`-o max`), keeping only chunks that
//!   affect how the image looks (colour profile, gamma, physical size).
//! - JPEG: mozjpeg's lossless transcode, as `jpegtran -optimize -progressive`
//!   does: the DCT coefficients are copied untouched, so the pixels are
//!   identical; only the entropy coding is re-optimized. The ICC profile and
//!   the EXIF orientation are kept (dropping either would change how the
//!   photo looks); everything else, including GPS, is dropped.
//! - WebP: the EXIF and XMP chunks are removed; the image data is untouched.
//! - GIF is sent as it is.

use std::panic::AssertUnwindSafe;

use anyhow::{Context as _, anyhow, bail};

/// The MIME type to send a file with, from its extension (what Desktop's
/// `mime` lookup does for the common kinds); unknown kinds are
/// `application/octet-stream`.
pub fn content_type_for_file(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pages" => "application/vnd.apple.pages",
        "numbers" => "application/vnd.apple.numbers",
        "key" => "application/vnd.apple.keynote",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// A file name safe to save under: the last path component, without
/// control characters, at most 100 characters.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base.chars().filter(|c| !c.is_control()).take(100).collect();
    let clean = clean.trim().trim_start_matches('.').to_owned();
    if clean.is_empty() { "file".into() } else { clean }
}

/// An image ready to upload.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedImage {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    pub extension: &'static str,
    /// As displayed (EXIF rotation applied).
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageKind {
    /// From the file's signature, not its name.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0x89, b'P', b'N', b'G', ..] => Some(Self::Png),
            [0xFF, 0xD8, 0xFF, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', ..] => Some(Self::Gif),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(Self::Webp),
            _ => None,
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }
}

/// Converts formats Signal clients can't show (TIFF, BMP — macOS often puts
/// a copied image on the clipboard as TIFF) to PNG, losslessly. Other
/// formats pass through untouched.
pub fn normalize(bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let convertible = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") || bytes.starts_with(b"BM");
    if !convertible {
        return Ok(bytes);
    }
    let image = image::load_from_memory(&bytes).context("reading image")?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .context("converting image to PNG")?;
    Ok(png)
}

/// Cheap check before optimizing: the kind and displayed size, or `None` if
/// this isn't an image we can send.
/// The longest side of a quote's thumbnail (Desktop's `THUMBNAIL_SIZE`).
pub const QUOTE_THUMBNAIL_SIZE: u32 = 150;

/// A small PNG of an image, upright, for a quote of it (Desktop sends one
/// with a quoted photo so the reply shows it).
pub fn quote_thumbnail(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    use image::ImageDecoder as _;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let thumbnail = image.thumbnail(QUOTE_THUMBNAIL_SIZE, QUOTE_THUMBNAIL_SIZE);
    let mut out = Vec::new();
    thumbnail.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

/// A group photo's side (Desktop's `processImageFile`: at most 512 pixels).
pub const GROUP_AVATAR_SIZE: u32 = 512;

/// A picked image as Desktop makes it a group photo (`processImageFile`):
/// upright, cropped to a square from its middle ("cover"), at most 512
/// pixels a side, as a JPEG.
pub fn group_avatar(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    use image::ImageDecoder as _;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder).context("reading the image")?;
    image.apply_orientation(orientation);
    let side = image.width().min(image.height()).min(GROUP_AVATAR_SIZE);
    let square = image.resize_to_fill(side, side, image::imageops::FilterType::Triangle).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&square)?;
    Ok(out)
}

pub fn probe(bytes: &[u8]) -> Option<(ImageKind, u32, u32)> {
    let kind = ImageKind::sniff(bytes)?;
    let size = imagesize::blob_size(bytes).ok()?;
    let (width, height) = (size.width as u32, size.height as u32);
    let quarter_turn = kind == ImageKind::Jpeg && matches!(jpeg_orientation(bytes), Some(5..=8));
    Some(if quarter_turn { (kind, height, width) } else { (kind, width, height) })
}

/// The EXIF orientation of a JPEG, read from its APP1 segment without
/// decoding anything.
fn jpeg_orientation(bytes: &[u8]) -> Option<u16> {
    let mut at = 2;
    while at + 4 <= bytes.len() && bytes[at] == 0xFF {
        let marker = bytes[at + 1];
        let len = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        let data = bytes.get(at + 4..at + 2 + len)?;
        if marker == 0xE1 && data.starts_with(EXIF_SIGNATURE) {
            return exif_orientation(&data[EXIF_SIGNATURE.len()..]);
        }
        // Metadata comes before the image data; stop at start-of-scan.
        if marker == 0xDA {
            return None;
        }
        at += 2 + len;
    }
    None
}

/// How hard to work on images sent, and on photos received. Every level is
/// lossless; only the time spent shrinking the file differs. Sending
/// removes metadata at every level, even `Off`; received photos keep theirs
/// and are left as they came at `Off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Optimization {
    /// oxipng `-o max`; mozjpeg with searched progressive scans.
    #[default]
    Max,
    /// oxipng preset 2; mozjpeg with optimized Huffman tables only.
    Fast,
    /// Rewrite only as far as needed to drop metadata.
    Off,
}

impl Optimization {
    pub fn as_setting(self) -> &'static str {
        match self {
            Self::Max => "max",
            Self::Fast => "fast",
            Self::Off => "off",
        }
    }

    /// Unknown or missing values mean the default.
    pub fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("fast") => Self::Fast,
            Some("off") => Self::Off,
            _ => Self::Max,
        }
    }
}

/// Optimizes `bytes` losslessly. CPU-heavy (seconds for large PNGs at
/// `Max`): call it off the async runtime.
pub fn prepare(bytes: &[u8], level: Optimization) -> anyhow::Result<PreparedImage> {
    let kind = ImageKind::sniff(bytes).context("not a PNG, JPEG, GIF or WebP image")?;
    let size = imagesize::blob_size(bytes).map_err(|e| anyhow!("can't read image size: {e}"))?;
    let (width, height) = (size.width as u32, size.height as u32);
    let (bytes, rotated) = match kind {
        ImageKind::Png => (optimize_png(bytes, level)?, false),
        ImageKind::Jpeg => {
            let (bytes, orientation) = optimize_jpeg(bytes, level)?;
            // Orientations 5–8 turn the image a quarter turn.
            (bytes, matches!(orientation, Some(5..=8)))
        }
        ImageKind::Webp => (strip_webp_metadata(bytes)?, false),
        ImageKind::Gif => (bytes.to_vec(), false),
    };
    let (width, height) = if rotated { (height, width) } else { (width, height) };
    Ok(PreparedImage { bytes, content_type: kind.content_type(), extension: kind.extension(), width, height })
}

/// Drops a WebP's `EXIF` and `XMP ` chunks (which can hold GPS), clearing
/// their flags in the `VP8X` header. Every other chunk is copied as is.
fn strip_webp_metadata(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    const EXIF_FLAG: u8 = 0x08;
    const XMP_FLAG: u8 = 0x04;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        bail!("not a WebP file");
    }
    let mut out = bytes[..12].to_vec();
    let mut rest = &bytes[12..];
    while !rest.is_empty() {
        if rest.len() < 8 {
            bail!("truncated WebP chunk");
        }
        let size = u32::from_le_bytes(rest[4..8].try_into().expect("4 bytes")) as usize;
        // Chunks are padded to an even length.
        let end = 8 + size + (size & 1);
        let chunk = rest.get(..end).or_else(|| rest.get(..8 + size)).context("truncated WebP chunk")?;
        match &chunk[..4] {
            b"EXIF" | b"XMP " => {}
            b"VP8X" if size >= 1 => {
                let start = out.len();
                out.extend_from_slice(chunk);
                out[start + 8] &= !(EXIF_FLAG | XMP_FLAG);
            }
            _ => out.extend_from_slice(chunk),
        }
        rest = &rest[chunk.len()..];
    }
    let riff_size = u32::try_from(out.len() - 8).context("WebP too large")?;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Ok(out)
}

fn png_options(level: Optimization) -> oxipng::Options {
    match level {
        Optimization::Max => oxipng::Options::max_compression(),
        Optimization::Fast => oxipng::Options::from_preset(2),
        Optimization::Off => oxipng::Options::from_preset(0),
    }
}

fn optimize_png(bytes: &[u8], level: Optimization) -> anyhow::Result<Vec<u8>> {
    let mut options = png_options(level);
    options.strip = oxipng::StripChunks::Safe;
    // Keep the result even when it isn't smaller, so metadata is always gone.
    options.force = true;
    oxipng::optimize_from_memory(bytes, &options).map_err(|e| anyhow!("optimizing PNG: {e}"))
}

/// After this long oxipng starts no new trials on a received PNG and keeps
/// the best so far (decoding and the final pass still run past it).
const RECEIVED_PNG_TIME: std::time::Duration = std::time::Duration::from_secs(5);

/// The most pixels a received photo may have to be made smaller: 50
/// megapixels. A few kilobytes of header can claim a 65,500-pixel square,
/// which libjpeg and oxipng would allocate in full.
const MAX_RECEIVED_PIXELS: u64 = 50_000_000;

/// The most samples (pixels times components) a received JPEG may have.
/// libjpeg keeps 2 bytes of coefficients a sample, for every component of
/// up to 10, so this caps them at 300 MB: a 50-megapixel color photo, or a
/// 37-megapixel CMYK one.
const MAX_RECEIVED_JPEG_SAMPLES: u64 = 3 * MAX_RECEIVED_PIXELS;

/// How long decoding a received JPEG may take; a small file of empty
/// refinement scans can make each of its 500 a pass over every block.
const RECEIVED_JPEG_TIME: std::time::Duration = std::time::Duration::from_secs(10);

/// The most bytes oxipng may inflate a received PNG to; a small file can
/// inflate to gigabytes. 64 MB holds a 16-megapixel RGBA image. Each of
/// oxipng's trials copies it, so received PNGs run on `received_png_pool`.
const MAX_RECEIVED_PNG_DATA: usize = 64 << 20;

/// Two threads for received PNGs, so at most two of oxipng's trials (each
/// with its own copy of the image) run at once, rather than one a core.
/// oxipng runs its trials with `rayon::spawn`, and a pool without a panic
/// handler aborts the app when one panics: here a panic is counted and the
/// PNG kept as it came.
fn received_png_pool() -> Option<&'static PngPool> {
    static POOL: std::sync::OnceLock<Option<PngPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(PngPool::new).as_ref()
}

struct PngPool {
    pool: rayon::ThreadPool,
    /// Panics in its jobs so far.
    panics: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl PngPool {
    fn new() -> Option<Self> {
        let panics = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = panics.clone();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .thread_name(|i| format!("received-png-{i}"))
            .panic_handler(move |_| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
            .build()
            .ok()?;
        Some(Self { pool, panics })
    }

    /// `work` on the pool; `None` if any job panicked meanwhile (this
    /// one's, or another PNG's at the same time): a trial's result may be
    /// missing, so none is trusted.
    fn run<T: Send>(&self, work: impl FnOnce() -> T + Send) -> Option<T> {
        let before = self.panics.load(std::sync::atomic::Ordering::SeqCst);
        let result = self.pool.install(work);
        (self.panics.load(std::sync::atomic::Ordering::SeqCst) == before).then_some(result)
    }
}

/// The most scans a received JPEG may have: each is a pass over the whole
/// image, and real ones have about ten (libjpeg-turbo suggests limiting to
/// 500 for untrusted files).
const MAX_RECEIVED_SCANS: i32 = 500;

/// A received image made smaller to keep on disk, the pixels and every
/// piece of metadata unchanged (unlike `prepare`, which removes metadata
/// before sending). `None` when there's nothing to gain: `Off`, not a PNG
/// or JPEG (by its stored content type, which the bytes must match), an
/// unreadable, damaged or oversized file, anything after the image's end
/// (an Ultra HDR gain map, a motion photo's video), or no saving.
/// CPU-heavy, as `prepare` is.
///
/// Desktop keeps received files byte for byte; this app shrinks them, as
/// it does images it sends, to save disk.
pub fn compact_received(bytes: &[u8], content_type: &str, level: Optimization) -> Option<Vec<u8>> {
    match compact(bytes, content_type, level) {
        Ok(smaller) => Some(smaller),
        Err(reason) => {
            tracing::debug!(reason = %format!("{reason:#}"), "keeping a received image as it came");
            None
        }
    }
}

/// A smaller copy of a saved received image (`compact_received`), written
/// beside it (`<path>.compacting-<n>`) and on disk before it's returned;
/// `None` when it's left as it is. CPU-heavy and blocking.
pub fn compact_file(path: &std::path::Path, content_type: &str, level: Optimization) -> std::io::Result<Option<Compacted>> {
    use std::io::Write as _;
    if level == Optimization::Off {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let Some(smaller) = compact_received(&bytes, content_type, level) else { return Ok(None) };
    // A name of its own: the same photo can be compacted twice at once
    // (downloaded again while a compaction runs).
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut beside = path.as_os_str().to_owned();
    beside.push(format!(".compacting-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let compacted = Compacted { path: path.to_owned(), beside: beside.into(), from: bytes.len(), to: smaller.len(), done: false };
    // Synced before it can replace the only copy: a power loss after the
    // rename mustn't leave an empty photo.
    let mut file = std::fs::File::create(&compacted.beside)?;
    file.write_all(&smaller)?;
    file.sync_all()?;
    Ok(Some(compacted))
}

/// A smaller copy written beside the image it's of: `replace` puts it in
/// the image's place; dropped, it's removed.
pub struct Compacted {
    path: std::path::PathBuf,
    beside: std::path::PathBuf,
    pub from: usize,
    pub to: usize,
    done: bool,
}

impl Compacted {
    /// Renamed over the image, so a reader sees the old file or the new
    /// one, never half of either.
    pub fn replace(mut self) -> std::io::Result<()> {
        std::fs::rename(&self.beside, &self.path)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Compacted {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.beside);
        }
    }
}

fn compact(bytes: &[u8], content_type: &str, level: Optimization) -> anyhow::Result<Vec<u8>> {
    if level == Optimization::Off {
        bail!("optimization is off");
    }
    let kind = ImageKind::sniff(bytes)
        .filter(|kind| kind.content_type() == content_type)
        .with_context(|| format!("not a PNG or JPEG stored as {content_type}"))?;
    let size = imagesize::blob_size(bytes).map_err(|e| anyhow!("can't read its size: {e}"))?;
    if (size.width as u64).saturating_mul(size.height as u64) > MAX_RECEIVED_PIXELS {
        bail!("{} x {} pixels is over the limit", size.width, size.height);
    }
    let smaller = match kind {
        ImageKind::Png => {
            let chunks = png_chunks(bytes).context("a damaged PNG, or one with more after its end")?;
            // An animated PNG's frames have sizes of their own, which oxipng
            // allocates without checking; a few hundred bytes can claim
            // petabytes, and a failed allocation aborts the app.
            if chunks.iter().any(|c| matches!(c, b"acTL" | b"fcTL" | b"fdAT")) {
                bail!("an animated PNG");
            }
            // Content Credentials (C2PA), which oxipng drops.
            if chunks.iter().any(|c| c == b"caBX") {
                bail!("a PNG with Content Credentials");
            }
            let mut options = png_options(level);
            options.strip = oxipng::StripChunks::None;
            options.timeout = Some(RECEIVED_PNG_TIME);
            options.max_decompressed_size = Some(MAX_RECEIVED_PNG_DATA);
            // Interlaced or not, as it was.
            options.interlace = None;
            // oxipng drops these when it changes the bit depth or color
            // type, so it mustn't.
            if chunks.iter().any(|c| matches!(c, b"bKGD" | b"sBIT" | b"hIST")) {
                options.bit_depth_reduction = false;
                options.color_type_reduction = false;
                options.palette_reduction = false;
                options.grayscale_reduction = false;
            }
            let pool = received_png_pool().context("no thread pool for PNGs")?;
            pool.run(|| oxipng::optimize_from_memory(bytes, &options))
                .context("optimizing PNG panicked")?
                .map_err(|e| anyhow!("optimizing PNG: {e}"))?
        }
        ImageKind::Jpeg => run_transcode(bytes, level, Markers::All)?.0,
        ImageKind::Gif | ImageKind::Webp => bail!("not a PNG or JPEG"),
    };
    if smaller.len() >= bytes.len() {
        bail!("no smaller");
    }
    Ok(smaller)
}

/// A PNG's chunk types in order, or `None` if it doesn't parse or doesn't
/// end with its IEND chunk (anything after it would be lost).
fn png_chunks(bytes: &[u8]) -> Option<Vec<[u8; 4]>> {
    let mut rest = bytes.get(8..)?;
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = rest.get(4..8)?.try_into().ok()?;
        rest = rest.get(12usize.checked_add(length)?..)?;
        chunks.push(kind);
        if &kind == b"IEND" {
            return rest.is_empty().then_some(chunks);
        }
    }
    None
}

/// Returns the transcoded JPEG and the source's EXIF orientation.
fn optimize_jpeg(bytes: &[u8], level: Optimization) -> anyhow::Result<(Vec<u8>, Option<u16>)> {
    run_transcode(bytes, level, Markers::Sending)
}

/// Which of the source's markers a transcode writes.
#[derive(Clone, Copy, PartialEq)]
enum Markers {
    /// The ICC profile, and an EXIF block with only the orientation.
    Sending,
    /// Every APPn and comment marker, as they were.
    All,
}

fn run_transcode(bytes: &[u8], level: Optimization, markers: Markers) -> anyhow::Result<(Vec<u8>, Option<u16>)> {
    // libjpeg reports errors through `error_exit`, which must not return; it
    // panics instead and the panic is caught here (mozjpeg-sys is built with
    // unwinding support for exactly this).
    match std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { transcode_jpeg(bytes, level, markers) })) {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(reason)) => bail!("{reason}"),
        Err(panic) => {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown error".into());
            bail!("optimizing JPEG: {message}")
        }
    }
}

unsafe extern "C-unwind" fn jpeg_error_exit(cinfo: &mut mozjpeg_sys::jpeg_common_struct) {
    let mut buffer = [0u8; 80]; // JMSG_LENGTH_MAX
    unsafe {
        if let Some(format) = (*cinfo.err).format_message {
            // libjpeg writes the message into the buffer, which mozjpeg-sys
            // declares as a shared reference; call it with a pointer instead.
            type Format = unsafe extern "C-unwind" fn(&mut mozjpeg_sys::jpeg_common_struct, *mut [u8; 80]);
            let format: Format = std::mem::transmute(format);
            format(cinfo, &mut buffer);
        }
    }
    let message = std::ffi::CStr::from_bytes_until_nul(&buffer)
        .map(|m| m.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::panic::panic_any(message);
}

unsafe extern "C-unwind" fn jpeg_quiet(_: &mut mozjpeg_sys::jpeg_common_struct) {}

/// Stops decoding a received JPEG with too many scans (`MAX_RECEIVED_SCANS`)
/// or past its deadline (an `Instant` in `client_data`).
/// Takes a pointer, not mozjpeg-sys's `&mut jpeg_common_struct`, since it
/// reads the whole decompressor that the common fields start.
unsafe extern "C-unwind" fn jpeg_count_scans(cinfo: *mut mozjpeg_sys::jpeg_common_struct) {
    if unsafe { (*cinfo).is_decompressor } == 0 {
        return;
    }
    let scans = unsafe { (*cinfo.cast::<mozjpeg_sys::jpeg_decompress_struct>()).input_scan_number };
    if scans > MAX_RECEIVED_SCANS {
        std::panic::panic_any(format!("more than {MAX_RECEIVED_SCANS} scans"));
    }
    let deadline = unsafe { (*cinfo).client_data.cast::<std::time::Instant>() };
    if !deadline.is_null() && std::time::Instant::now() > unsafe { *deadline } {
        std::panic::panic_any("took too long to decode".to_owned());
    }
}

const APP0: i32 = 0xE0;
const APP1: i32 = 0xE1;
const APP2: i32 = 0xE2;
const APP11: i32 = 0xEB;
const APP14: i32 = 0xEE;
const APP15: i32 = 0xEF;
const COM: i32 = 0xFE;
const ICC_SIGNATURE: &[u8] = b"ICC_PROFILE\0";
const EXIF_SIGNATURE: &[u8] = b"Exif\0\0";

/// libjpeg state for one transcode. Boxed so the pointers libjpeg keeps
/// between its structs stay valid; dropped (and destroyed) even when an error
/// unwinds out of libjpeg.
struct JpegSession {
    src: Box<mozjpeg_sys::jpeg_decompress_struct>,
    dst: Box<mozjpeg_sys::jpeg_compress_struct>,
    _src_err: Box<mozjpeg_sys::jpeg_error_mgr>,
    _dst_err: Box<mozjpeg_sys::jpeg_error_mgr>,
    out: *mut u8,
    out_len: std::os::raw::c_ulong,
    /// Only after `jpeg_finish_compress` does `out` own the final buffer;
    /// before that libjpeg may already have freed it. An error midway leaks
    /// the partial buffer rather than risk a double free.
    finished: bool,
}

impl JpegSession {
    unsafe fn new() -> Self {
        use mozjpeg_sys::*;
        unsafe {
            let mut src_err: Box<jpeg_error_mgr> = Box::new(std::mem::zeroed());
            let mut dst_err: Box<jpeg_error_mgr> = Box::new(std::mem::zeroed());
            let mut src: Box<jpeg_decompress_struct> = Box::new(std::mem::zeroed());
            let mut dst: Box<jpeg_compress_struct> = Box::new(std::mem::zeroed());
            src.common.err = jpeg_std_error(&mut src_err);
            src_err.error_exit = Some(jpeg_error_exit);
            src_err.output_message = Some(jpeg_quiet);
            dst.common.err = jpeg_std_error(&mut dst_err);
            dst_err.error_exit = Some(jpeg_error_exit);
            dst_err.output_message = Some(jpeg_quiet);
            jpeg_create_decompress(&mut *src);
            jpeg_create_compress(&mut *dst);
            Self { src, dst, _src_err: src_err, _dst_err: dst_err, out: std::ptr::null_mut(), out_len: 0, finished: false }
        }
    }
}

impl Drop for JpegSession {
    fn drop(&mut self) {
        unsafe {
            mozjpeg_sys::jpeg_destroy_compress(&mut self.dst);
            mozjpeg_sys::jpeg_destroy_decompress(&mut self.src);
            if self.finished && !self.out.is_null() {
                libc_free(self.out.cast());
            }
        }
    }
}

/// `Err` for a received JPEG that's kept as it came (`Markers::All`);
/// libjpeg's own errors panic (see `run_transcode`).
unsafe fn transcode_jpeg(bytes: &[u8], level: Optimization, markers: Markers) -> Result<(Vec<u8>, Option<u16>), String> {
    use mozjpeg_sys::*;
    unsafe {
        // Declared first so it outlives the session that points at it.
        let mut progress = Box::new(jpeg_progress_mgr {
            progress_monitor: Some(std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut jpeg_common_struct),
                unsafe extern "C-unwind" fn(&mut jpeg_common_struct),
            >(jpeg_count_scans)),
            pass_counter: 0,
            pass_limit: 0,
            completed_passes: 0,
            total_passes: 0,
        });
        let mut deadline = Box::new(std::time::Instant::now() + RECEIVED_JPEG_TIME);
        let mut s = JpegSession::new();
        if markers == Markers::All {
            s.src.common.progress = &mut *progress;
            s.src.common.client_data = (&raw mut *deadline).cast();
        }
        jpeg_mem_src(&mut s.src, bytes.as_ptr(), bytes.len() as _);
        match markers {
            Markers::Sending => {
                jpeg_save_markers(&mut s.src, APP1, 0xFFFF);
                jpeg_save_markers(&mut s.src, APP2, 0xFFFF);
            }
            Markers::All => {
                for marker in APP0..=APP15 {
                    jpeg_save_markers(&mut s.src, marker, 0xFFFF);
                }
                jpeg_save_markers(&mut s.src, COM, 0xFFFF);
            }
        }
        jpeg_read_header(&mut s.src, 1);
        if markers == Markers::All {
            let pixels = u64::from(s.src.image_width) * u64::from(s.src.image_height);
            if pixels > MAX_RECEIVED_PIXELS || pixels * s.src.num_components.max(0) as u64 > MAX_RECEIVED_JPEG_SAMPLES {
                return Err("too many pixels".into());
            }
        }
        let coefficients = jpeg_read_coefficients(&mut s.src);
        if markers == Markers::All {
            // Damaged: refused here, before the encode, as well as after.
            if (*s.src.common.err).num_warnings > 0 {
                return Err("a damaged image".into());
            }
            // APP11 holds JUMBF boxes, Content Credentials (C2PA) among them,
            // whose signature covers the file's bytes: rewritten, a genuine
            // photo would read as altered.
            let mut marker = s.src.marker_list;
            while !marker.is_null() {
                if i32::from((*marker).marker) == APP11 {
                    return Err("it has APP11 (JUMBF) data, such as Content Credentials".into());
                }
                marker = (*marker).next;
            }
        }

        // At Max, mozjpeg's strongest settings: optimized Huffman tables and
        // searched progressive scans. None of the levels touch the
        // coefficients.
        let profile = if level == Optimization::Max { JCP_MAX_COMPRESSION } else { JCP_FASTEST };
        jpeg_c_set_int_param(&mut s.dst, J_INT_PARAM::JINT_COMPRESS_PROFILE, profile as i32);
        jpeg_copy_critical_parameters(&s.src, &mut s.dst);
        match level {
            Optimization::Max => {
                s.dst.optimize_coding = 1;
                jpeg_c_set_bool_param(&mut s.dst, J_BOOLEAN_PARAM::JBOOLEAN_OPTIMIZE_SCANS, 1);
                jpeg_simple_progression(&mut s.dst);
            }
            Optimization::Fast => s.dst.optimize_coding = 1,
            Optimization::Off => {}
        }
        if markers == Markers::All {
            // A JFIF marker only if it had one: libjpeg adds one to any
            // YCbCr or gray image, which would put it before a camera's
            // EXIF, which belongs right after the start. (Never one libjpeg
            // wouldn't write, as for CMYK: then the source's is copied.)
            let mut jfif = false;
            let mut marker = s.src.marker_list;
            while !marker.is_null() {
                let m = &*marker;
                jfif |= i32::from(m.marker) == APP0 && std::slice::from_raw_parts(m.data, m.data_length as usize).starts_with(b"JFIF\0");
                marker = m.next;
            }
            s.dst.write_JFIF_header = (s.dst.write_JFIF_header != 0 && jfif).into();
        }
        let (out, out_len) = (&raw mut s.out, &raw mut s.out_len);
        jpeg_mem_dest(&mut s.dst, out, out_len);
        jpeg_write_coefficients(&mut s.dst, coefficients);

        let mut orientation = None;
        let mut marker = s.src.marker_list;
        while !marker.is_null() {
            let m = &*marker;
            let data = std::slice::from_raw_parts(m.data, m.data_length as usize);
            let code = i32::from(m.marker);
            if code == APP1 && data.starts_with(EXIF_SIGNATURE) {
                orientation = exif_orientation(&data[EXIF_SIGNATURE.len()..]);
            }
            match markers {
                Markers::Sending if code == APP2 && data.starts_with(ICC_SIGNATURE) => {
                    jpeg_write_marker(&mut s.dst, APP2, data.as_ptr(), data.len() as _);
                }
                Markers::Sending => {}
                // libjpeg writes its own JFIF and Adobe markers when the
                // color space calls for them; the source's would be
                // doubled (jpegtran's `jcopy_markers_execute` skips them
                // the same way).
                Markers::All if code == APP0 && s.dst.write_JFIF_header != 0 && data.starts_with(b"JFIF\0") => {}
                Markers::All if code == APP14 && s.dst.write_Adobe_marker != 0 && data.starts_with(b"Adobe") => {}
                Markers::All => jpeg_write_marker(&mut s.dst, code, data.as_ptr(), data.len() as _),
            }
            marker = m.next;
        }
        if markers == Markers::Sending
            && let Some(orientation) = orientation.filter(|o| *o != 1)
        {
            let exif = minimal_exif(orientation);
            jpeg_write_marker(&mut s.dst, APP1, exif.as_ptr(), exif.len() as _);
        }

        jpeg_finish_compress(&mut s.dst);
        s.finished = true;
        jpeg_finish_decompress(&mut s.src);
        if markers == Markers::All {
            // libjpeg reads past damage with a warning, filling in what's
            // missing: kept, that would change the picture.
            if (*s.src.common.err).num_warnings > 0 {
                return Err("a damaged image".into());
            }
            // Anything after the image's end (a gain map, a motion photo's
            // video) isn't copied.
            if (*s.src.src).bytes_in_buffer > 0 {
                return Err("more after the image's end".into());
            }
        }
        Ok((std::slice::from_raw_parts(s.out, s.out_len as usize).to_vec(), orientation))
    }
}

unsafe extern "C" {
    #[link_name = "free"]
    fn libc_free(ptr: *mut std::ffi::c_void);
}

/// The orientation tag (0x0112) from IFD0 of a TIFF-structured EXIF block.
fn exif_orientation(tiff: &[u8]) -> Option<u16> {
    let big_endian = match tiff.get(..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(at..at + 2)?.try_into().ok()?;
        Some(if big_endian { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at + 4)?.try_into().ok()?;
        Some(if big_endian { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    (0..count).find_map(|i| {
        let entry = ifd + 2 + i * 12;
        (u16_at(entry)? == 0x0112).then(|| u16_at(entry + 8)).flatten()
    })
}

/// An EXIF block holding only the orientation tag.
pub(crate) fn minimal_exif(orientation: u16) -> Vec<u8> {
    let mut exif = EXIF_SIGNATURE.to_vec();
    exif.extend_from_slice(b"MM\0\x2a\0\0\0\x08"); // big-endian TIFF, IFD0 at 8
    exif.extend_from_slice(&1u16.to_be_bytes()); // one entry
    exif.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation
    exif.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    exif.extend_from_slice(&1u32.to_be_bytes()); // count
    exif.extend_from_slice(&orientation.to_be_bytes());
    exif.extend_from_slice(&[0, 0]); // padding to 4 bytes
    exif.extend_from_slice(&0u32.to_be_bytes()); // no next IFD
    exif
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_types_and_names() {
        assert_eq!(content_type_for_file("Report.PDF"), "application/pdf");
        assert_eq!(content_type_for_file("notes.txt"), "text/plain");
        assert_eq!(content_type_for_file("archive"), "application/octet-stream");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("a\\b\u{7}.txt"), "b.txt");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name(""), "file");
    }

    use super::*;

    #[test]
    fn webp_metadata_is_removed() {
        fn chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut c = fourcc.to_vec();
            c.extend_from_slice(&(data.len() as u32).to_le_bytes());
            c.extend_from_slice(data);
            if data.len() % 2 == 1 {
                c.push(0);
            }
            c
        }
        let vp8x = chunk(b"VP8X", &[0x08 | 0x04 | 0x10, 0, 0, 0, 9, 0, 0, 9, 0, 0]);
        let image = chunk(b"VP8L", &[1, 2, 3]);
        let body = [vp8x.clone(), image.clone(), chunk(b"EXIF", b"GPS here"), chunk(b"XMP ", b"<x/>")].concat();
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&body);

        let out = strip_webp_metadata(&webp).unwrap();
        let mut expected_vp8x = vp8x;
        expected_vp8x[8] = 0x10; // alpha flag kept
        assert_eq!(&out[12..], [expected_vp8x, image].concat().as_slice());
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize, out.len() - 8);
        assert!(!out.windows(3).any(|w| w == b"GPS"));
        assert!(strip_webp_metadata(&webp[..20]).is_err());
    }

    fn gradient(width: u32, height: u32) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [(x * 255 / width) as u8, (y * 255 / height) as u8, 128]))
            .collect()
    }

    fn encode_png(width: u32, height: u32, text: Option<&str>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        if let Some(text) = text {
            encoder.add_text_chunk("Comment".into(), text.into()).unwrap();
        }
        encoder.write_header().unwrap().write_image_data(&gradient(width, height)).unwrap();
        out
    }

    fn decode_png(bytes: &[u8]) -> Vec<u8> {
        // oxipng may switch to a palette or lower bit depth; expand back to
        // 8-bit samples so pixels compare directly.
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        pixels.truncate(info.buffer_size());
        pixels
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn png_is_smaller_identical_and_stripped() {
        let original = encode_png(64, 48, Some("taken at 47.6N 122.3W"));
        let prepared = prepare(&original, Optimization::Max).unwrap();
        assert_eq!((prepared.content_type, prepared.width, prepared.height), ("image/png", 64, 48));
        assert!(prepared.bytes.len() < original.len(), "{} >= {}", prepared.bytes.len(), original.len());
        assert!(!contains(&prepared.bytes, b"47.6N"));
        assert_eq!(decode_png(&prepared.bytes), gradient(64, 48));
    }

    #[test]
    fn quote_thumbnails_are_small_upright_pngs() {
        let thumbnail = quote_thumbnail(&encode_jpeg(600, 300)).unwrap();
        assert_eq!(probe(&thumbnail).map(|(kind, w, h)| (kind.content_type(), w, h)), Some(("image/png", 150, 75)));
        // Turned a quarter (EXIF orientation 6): upright, so tall.
        let turned = quote_thumbnail(&with_metadata(&encode_jpeg(600, 300), 6)).unwrap();
        assert_eq!(probe(&turned).map(|(_, w, h)| (w, h)), Some((75, 150)));
        assert!(quote_thumbnail(b"not an image").is_err());
    }

    #[test]
    fn group_avatars_are_square_jpegs_of_at_most_512() {
        let wide = group_avatar(&encode_jpeg(800, 400)).unwrap();
        assert_eq!(probe(&wide).map(|(kind, w, h)| (kind.content_type(), w, h)), Some(("image/jpeg", 400, 400)));
        let big = group_avatar(&encode_jpeg(1000, 2000)).unwrap();
        assert_eq!(probe(&big).map(|(_, w, h)| (w, h)), Some((512, 512)));
        assert!(group_avatar(b"not an image").is_err());
    }

    fn encode_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 90)
            .encode(&gradient(width.into(), height.into()), width, height, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        out
    }

    /// Splices an APP1 EXIF block (orientation + a fake GPS note) and an
    /// ICC-style APP2 block in after SOI.
    fn with_metadata(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        let mut exif = minimal_exif(orientation);
        exif.extend_from_slice(b"GPS 47.6N 122.3W");
        let mut icc = ICC_SIGNATURE.to_vec();
        icc.extend_from_slice(&[1, 1]);
        icc.extend_from_slice(b"fake profile");
        let mut out = jpeg[..2].to_vec();
        for (marker, data) in [(0xE1u8, exif), (0xE2, icc)] {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&data);
        }
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn decode_jpeg(bytes: &[u8]) -> Vec<u8> {
        jpeg_decoder::Decoder::new(bytes).decode().unwrap()
    }

    #[test]
    fn jpeg_is_lossless_and_keeps_only_icc_and_orientation() {
        let original = with_metadata(&encode_jpeg(64, 48), 6);
        let prepared = prepare(&original, Optimization::Max).unwrap();
        assert_eq!(prepared.content_type, "image/jpeg");
        // Orientation 6 is a quarter turn: displayed portrait.
        assert_eq!((prepared.width, prepared.height), (48, 64));
        assert_eq!(probe(&original), Some((ImageKind::Jpeg, 48, 64)));
        assert_eq!(decode_jpeg(&prepared.bytes), decode_jpeg(&original));
        assert!(!contains(&prepared.bytes, b"47.6N"));
        assert!(contains(&prepared.bytes, b"fake profile"));
        let tiff = prepared.bytes.windows(6).position(|w| w == EXIF_SIGNATURE).unwrap() + 6;
        assert_eq!(exif_orientation(&prepared.bytes[tiff..]), Some(6));
        // Progressive (SOF2) now.
        assert!(contains(&prepared.bytes, &[0xFF, 0xC2]));
    }

    #[test]
    fn every_level_is_lossless_and_strips_metadata() {
        let png = encode_png(64, 48, Some("taken at 47.6N 122.3W"));
        let jpeg = with_metadata(&encode_jpeg(64, 48), 6);
        for level in [Optimization::Max, Optimization::Fast, Optimization::Off] {
            let p = prepare(&png, level).unwrap();
            assert_eq!(decode_png(&p.bytes), gradient(64, 48), "{level:?}");
            assert!(!contains(&p.bytes, b"47.6N"), "{level:?}");
            let j = prepare(&jpeg, level).unwrap();
            assert_eq!(decode_jpeg(&j.bytes), decode_jpeg(&jpeg), "{level:?}");
            assert!(!contains(&j.bytes, b"47.6N") && contains(&j.bytes, b"fake profile"), "{level:?}");
        }
        assert_eq!(Optimization::from_setting(None), Optimization::Max);
        assert_eq!(Optimization::from_setting(Some(Optimization::Off.as_setting())), Optimization::Off);
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack.windows(needle.len()).filter(|w| *w == needle).count()
    }

    #[test]
    fn received_images_shrink_keeping_pixels_and_every_marker() {
        let png = encode_png(64, 48, Some("taken at 47.6N 122.3W"));
        let mut jpeg = with_metadata(&encode_jpeg(64, 48), 6);
        // A comment, first.
        let comment = b"\xFF\xFE\x00\x0Bshot here".to_vec();
        jpeg.splice(2..2, comment);
        for level in [Optimization::Max, Optimization::Fast] {
            let p = compact_received(&png, "image/png", level).unwrap();
            assert!(p.len() < png.len(), "{level:?}");
            assert_eq!(decode_png(&p), gradient(64, 48), "{level:?}");
            assert!(contains(&p, b"47.6N"), "{level:?}");

            let j = compact_received(&jpeg, "image/jpeg", level).unwrap();
            assert!(j.len() < jpeg.len(), "{level:?}");
            assert_eq!(decode_jpeg(&j), decode_jpeg(&jpeg), "{level:?}");
            for kept in [&b"47.6N"[..], b"fake profile", b"shot here"] {
                assert!(contains(&j, kept), "{level:?} {}", String::from_utf8_lossy(kept));
            }
            // Orientation as it was, and libjpeg's own JFIF marker not doubled.
            assert_eq!(probe(&j), probe(&jpeg), "{level:?}");
            assert_eq!(count(&j, b"JFIF\0"), count(&jpeg, b"JFIF\0").max(1), "{level:?}");
        }
    }

    #[test]
    fn a_saved_received_image_is_replaced_by_a_smaller_one_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1-2-0.png");
        let png = encode_png(64, 48, Some("taken at 47.6N 122.3W"));
        std::fs::write(&path, &png).unwrap();
        // Not yet in its place: the image is as it was; dropped, it goes.
        let compacted = compact_file(&path, "image/png", Optimization::Fast).unwrap().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), png);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        drop(compacted);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let compacted = compact_file(&path, "image/png", Optimization::Fast).unwrap().unwrap();
        let (from, to) = (compacted.from, compacted.to);
        compacted.replace().unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert_eq!((from, to), (png.len(), saved.len()));
        assert!(saved.len() < png.len());
        assert_eq!(decode_png(&saved), gradient(64, 48));
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["1-2-0.png"]);

        // Already as small as it gets, the wrong kind, or optimization off:
        // left as it is.
        assert!(compact_file(&path, "image/png", Optimization::Fast).unwrap().is_none());
        assert!(compact_file(&path, "image/jpeg", Optimization::Max).unwrap().is_none());
        std::fs::write(&path, &png).unwrap();
        assert!(compact_file(&path, "image/png", Optimization::Off).unwrap().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), png);
        // Gone meanwhile: an error, and nothing written.
        std::fs::remove_file(&path).unwrap();
        assert!(compact_file(&path, "image/png", Optimization::Fast).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// The markers between SOI and the first frame or table, as (code, data).
    fn app_markers(jpeg: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut at = 2;
        let mut out = Vec::new();
        while at + 4 <= jpeg.len() && jpeg[at] == 0xFF && matches!(jpeg[at + 1], 0xE0..=0xEF | 0xFE) {
            let len = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
            out.push((jpeg[at + 1], jpeg[at + 4..at + 2 + len].to_vec()));
            at += 2 + len;
        }
        out
    }

    /// A JPEG without its JFIF marker, as cameras write them.
    fn without_jfif(jpeg: &[u8]) -> Vec<u8> {
        assert_eq!(&jpeg[2..4], &[0xFF, 0xE0]);
        let len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        [&jpeg[..2], &jpeg[4 + len..]].concat()
    }

    #[test]
    fn received_jpegs_keep_their_markers_in_order_and_gain_none() {
        let camera = with_metadata(&without_jfif(&encode_jpeg(64, 48)), 6);
        let out = compact_received(&camera, "image/jpeg", Optimization::Max).unwrap();
        // EXIF right after the start, no JFIF added, the rest in order.
        assert_eq!(app_markers(&out), app_markers(&camera));
        assert_eq!(app_markers(&out)[0].0, 0xE1);

        // CMYK: libjpeg writes its own Adobe marker; one, not two.
        let pixels: Vec<u8> = gradient(32, 32).chunks(3).flat_map(|p| [p[0], p[1], p[2], 40]).collect();
        let mut cmyk = Vec::new();
        jpeg_encoder::Encoder::new(&mut cmyk, 90).encode(&pixels, 32, 32, jpeg_encoder::ColorType::Cmyk).unwrap();
        // The transcode itself: an image this small comes out no smaller.
        let out = run_transcode(&cmyk, Optimization::Max, Markers::All).unwrap().0;
        assert_eq!(count(&out, b"Adobe"), 1);
        assert_eq!(count(&out, b"JFIF\0"), count(&cmyk, b"JFIF\0"));
        assert_eq!(decode_jpeg(&out), decode_jpeg(&cmyk));
    }

    #[test]
    fn received_images_with_more_after_their_end_are_left_alone() {
        // An Ultra HDR gain map or a motion photo's video follows the image.
        let mut jpeg = encode_jpeg(64, 48);
        jpeg.extend_from_slice(b"ftypmp42 video here");
        assert_eq!(compact_received(&jpeg, "image/jpeg", Optimization::Max), None);
        let mut png = encode_png(64, 48, None);
        png.extend_from_slice(b"more");
        assert_eq!(compact_received(&png, "image/png", Optimization::Max), None);
    }

    #[test]
    fn damaged_or_oversized_received_images_are_left_alone() {
        // Cut off midway through its image data: libjpeg would fill in the
        // rest with a warning.
        let jpeg = encode_jpeg(64, 48);
        let cut = jpeg[..jpeg.len() * 3 / 4].to_vec();
        assert_eq!(compact_received(&cut, "image/jpeg", Optimization::Max), None);
        // A small file claiming 65,000 x 65,000 pixels.
        let mut huge = jpeg.clone();
        let sof = huge.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        huge[sof + 5..sof + 9].copy_from_slice(&[0xFD, 0xE8, 0xFD, 0xE8]);
        assert_eq!(probe(&huge).map(|(_, w, h)| (w, h)), Some((65000, 65000)));
        assert_eq!(compact_received(&huge, "image/jpeg", Optimization::Max), None);
    }

    #[test]
    fn received_pngs_keep_chunks_that_a_reduction_would_drop() {
        // A background color chunk, which oxipng drops when it reduces the
        // color type: this image is gray, stored as RGB.
        let gray: Vec<u8> = (0..64 * 48).flat_map(|i| [(i % 251) as u8; 3]).collect();
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 64, 48);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Fast);
        encoder.write_header().unwrap().write_image_data(&gray).unwrap();
        let with_bkgd = png_with(&png, &[(b"bKGD", &[0, 9, 0, 9, 0, 9])]);
        let out = compact_received(&with_bkgd, "image/png", Optimization::Max).unwrap();
        assert!(contains(&out, b"bKGD"));
        assert_eq!(decode_png(&out), gray);
    }

    /// `png` with `extra` chunks put in before its first IDAT.
    fn png_with(png: &[u8], extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut c = (data.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(data);
            // PNG's CRC-32, bit by bit.
            let crc = ![&kind[..], data].concat().iter().fold(!0u32, |mut crc, byte| {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                }
                crc
            });
            c.extend_from_slice(&crc.to_be_bytes());
            c
        }
        let idat = png.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
        let added: Vec<u8> = extra.iter().flat_map(|(kind, data)| chunk(kind, data)).collect();
        [&png[..idat], &added, &png[idat..]].concat()
    }

    #[test]
    fn animated_and_credentialed_received_images_are_left_alone() {
        let png = encode_png(64, 48, None);
        assert!(compact_received(&png, "image/png", Optimization::Max).is_some());
        // Its frames' sizes go unchecked by oxipng.
        let animated = png_with(&png, &[(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0])]);
        assert_eq!(compact_received(&animated, "image/png", Optimization::Max), None);
        // Content Credentials, which oxipng drops.
        let signed = png_with(&png, &[(b"caBX", b"jumb")]);
        assert_eq!(compact_received(&signed, "image/png", Optimization::Max), None);
        // In a JPEG, APP11, whose signature covers the file's bytes.
        let jpeg = encode_jpeg(64, 48);
        assert!(compact_received(&jpeg, "image/jpeg", Optimization::Max).is_some());
        let mut signed = jpeg[..2].to_vec();
        signed.extend_from_slice(&[0xFF, 0xEB, 0x00, 0x08]);
        signed.extend_from_slice(b"JPjumb");
        signed.extend_from_slice(&jpeg[2..]);
        assert_eq!(compact_received(&signed, "image/jpeg", Optimization::Max), None);
    }

    #[test]
    fn a_panic_in_the_received_png_pool_is_counted_not_an_abort() {
        // Its own pool, built as the shared one is, so other tests' PNGs
        // don't see this panic.
        let pool = PngPool::new().unwrap();
        // As oxipng spawns its trials, and waits for them.
        let panics = pool.panics.clone();
        let result = pool.run(move || {
            rayon::spawn(|| panic!("a trial failed"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while panics.load(std::sync::atomic::Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        assert_eq!(result, None);
        // And the pool still works.
        assert_eq!(pool.run(|| 1 + 1), Some(2));
    }

    #[test]
    fn received_images_are_left_alone_when_nothing_is_gained() {
        let png = encode_png(64, 48, None);
        assert_eq!(compact_received(&png, "image/png", Optimization::Off), None);
        // The stored type says what it is; bytes that disagree are left.
        assert_eq!(compact_received(&png, "image/jpeg", Optimization::Max), None);
        assert_eq!(compact_received(&png, "application/octet-stream", Optimization::Max), None);
        assert_eq!(compact_received(b"GIF89a....", "image/gif", Optimization::Max), None);
        let mut broken = encode_jpeg(32, 32);
        broken.truncate(40);
        assert_eq!(compact_received(&broken, "image/jpeg", Optimization::Max), None);
        // Already as small as it gets: no second pass.
        let once = compact_received(&png, "image/png", Optimization::Max).unwrap();
        assert_eq!(compact_received(&once, "image/png", Optimization::Max), None);
    }

    #[test]
    fn corrupt_jpeg_is_an_error_not_a_crash() {
        let mut broken = encode_jpeg(32, 32);
        broken.truncate(40);
        assert!(prepare(&broken, Optimization::Max).is_err());
    }

    #[test]
    fn tiff_becomes_identical_png() {
        let pixels = gradient(16, 8);
        let mut tiff = Vec::new();
        image::RgbImage::from_raw(16, 8, pixels.clone())
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut tiff), image::ImageFormat::Tiff)
            .unwrap();
        let png = normalize(tiff).unwrap();
        assert_eq!(ImageKind::sniff(&png), Some(ImageKind::Png));
        assert_eq!(decode_png(&prepare(&png, Optimization::Max).unwrap().bytes), pixels);
        // Already sendable: untouched.
        let original = encode_png(4, 4, None);
        assert_eq!(normalize(original.clone()).unwrap(), original);
    }

    #[test]
    fn other_files_are_rejected() {
        assert!(prepare(b"%PDF-1.7", Optimization::Max).is_err());
        assert_eq!(ImageKind::sniff(b"GIF89a...."), Some(ImageKind::Gif));
    }
}
