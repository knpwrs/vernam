//! Making a JPEG smaller without changing it: its entropy coding is redone
//! in Rust (libjpeg-turbo-rs, as `jpegtran -copy all -optimize` does),
//! copying the DCT coefficients and every APPn and comment marker. A JPEG to
//! send has its metadata removed first (`strip`); a received one keeps all
//! of it (`compact`).
//!
//! Anyone can send a JPEG, and a link preview's comes from any website, so
//! the transcoder sees only files that pass a walk over their segments in
//! safe Rust (`layout`), which refuses what it would mishandle or spend too
//! long on: more after the image's end (an Ultra HDR gain map, a motion
//! photo's video), which it would drop; Content Credentials; a height given
//! later in a DNL marker; anything but 8-bit Huffman-coded baseline or
//! progressive; and hundreds of scans. Then `entropy::check` reads the image
//! data as libjpeg would and refuses any damage. The result is kept only
//! when a strict decoder (zune-jpeg, which also shows images in the app)
//! reads the original and the result to the same pixels, and the result
//! carries the same metadata. A JPEG to send that isn't transcoded goes with
//! only its metadata removed.

use std::hash::{BuildHasher as _, Hasher as _};
use std::panic::AssertUnwindSafe;

use anyhow::{Context as _, anyhow, bail};
use libjpeg_turbo_rs::{MarkerCopyMode, TransformOptions, transform_jpeg_with_options};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::{EXIF_SIGNATURE, ICC_SIGNATURE, MAX_RECEIVED_JPEG_SAMPLES, MAX_RECEIVED_PIXELS, Optimization, exif_orientation, minimal_exif};

mod entropy;

/// The most scans a received JPEG may have: each is a pass over the whole
/// image, and real ones have about ten. zune-jpeg, which shows JPEGs in the
/// app, refuses more than 100 (libjpeg-turbo suggests 500 for untrusted
/// files). 98 empty refinement scans over 49 megapixels take about a second
/// here.
const MAX_SCANS: usize = 100;

/// The most APPn and comment segments a received JPEG may have. A camera
/// writes a handful; an ICC profile or extended XMP split into 64 KB pieces
/// adds tens. Each is kept in a list here and by the transcoder.
const MAX_METADATA_SEGMENTS: usize = 1000;

/// The most frames, Huffman tables, restart intervals and scans a received
/// JPEG may have, together: a progressive one has a table or two a scan.
const MAX_CODING_SEGMENTS: usize = 1000;

const SOF0: u8 = 0xC0;
const SOF2: u8 = 0xC2;
const DHT: u8 = 0xC4;
const SOI: u8 = 0xD8;
const EOI: u8 = 0xD9;
const SOS: u8 = 0xDA;
const DQT: u8 = 0xDB;
const DRI: u8 = 0xDD;
const APP0: u8 = 0xE0;
const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const APP11: u8 = 0xEB;
const APP14: u8 = 0xEE;
const APP15: u8 = 0xEF;
const COM: u8 = 0xFE;

/// What a JPEG's segments say, read without decoding it.
#[derive(Debug, PartialEq)]
struct Layout<'a> {
    width: u16,
    height: u16,
    components: u8,
    /// APPn and comment segments in file order, as (marker, data).
    metadata: Vec<(u8, &'a [u8])>,
    /// The frame, Huffman tables, restart intervals and scans, in order.
    coding: Vec<Segment<'a>>,
}

/// A segment `entropy::check` reads.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Segment<'a> {
    code: u8,
    data: &'a [u8],
    /// A scan's entropy-coded data, restart markers and all.
    entropy: &'a [u8],
}

/// A JPEG to send, and its EXIF orientation: `strip`ped, then made smaller
/// by `compact` where it can be (not at `Off`). One `compact` refuses goes
/// as `strip` left it.
pub(super) fn prepare(bytes: &[u8], level: Optimization) -> anyhow::Result<(Vec<u8>, Option<u16>)> {
    let (stripped, orientation) = strip(bytes).map_err(|reason| anyhow!("removing a JPEG's metadata: {reason}"))?;
    if level == Optimization::Off {
        return Ok((stripped, orientation));
    }
    match compact(&stripped, level) {
        Ok(smaller) if smaller.len() < stripped.len() => Ok((smaller, orientation)),
        Ok(_) => Ok((stripped, orientation)),
        Err(reason) => {
            tracing::debug!(reason = %format!("{reason:#}"), "sending a JPEG with only its metadata removed");
            Ok((stripped, orientation))
        }
    }
}

/// A JPEG with its metadata removed, and its EXIF orientation. Every other
/// segment and the image data are copied byte for byte, so this takes any
/// kind of JPEG (arithmetic-coded or 12-bit included) and changes no pixel.
/// Kept: JFIF markers, without a thumbnail, and Adobe markers, which say how
/// to read the colors; ICC profiles; and the orientation, as an EXIF block
/// of its own in the first EXIF block's place. Dropped: the rest of EXIF
/// (GPS and the camera's thumbnail among it), XMP, IPTC, comments, any other
/// APPn segment, and anything after the image's end, such as a motion
/// photo's video or an Ultra HDR gain map. A file cut off in its image
/// data is ended where it stops. Bytes past the end of a scan's coded data
/// but before the next marker can't be told from it without decoding, so
/// they stay.
fn strip(bytes: &[u8]) -> Result<(Vec<u8>, Option<u16>), &'static str> {
    if bytes.get(..2) != Some(&[0xFF, SOI]) {
        return Err("not a JPEG");
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, SOI]);
    let mut at = 2;
    let mut orientation = None;
    let mut exif_seen = false;
    let mut scans = false;
    loop {
        // The next marker, as libjpeg's `next_marker` (jdmarker.c) finds
        // it: stray bytes before its 0xFF, fill bytes (more 0xFF) after
        // it, and a 0xFF 0x00 in between are skipped, and dropped here.
        at += bytes.get(at..).and_then(|rest| rest.iter().position(|b| *b == 0xFF)).ok_or("cut off")?;
        while bytes.get(at) == Some(&0xFF) {
            at += 1;
        }
        let code = *bytes.get(at).ok_or("cut off")?;
        at += 1;
        match code {
            EOI => {
                if !scans {
                    return Err("no image data");
                }
                out.extend_from_slice(&[0xFF, EOI]);
                return Ok((out, orientation));
            }
            // libjpeg passes over TEM and a restart outside a scan, which
            // have no length.
            0x00 | 0x01 | 0xD0..=0xD7 => continue,
            SOI => return Err("a damaged image"),
            // Frames, tables, restart intervals, scans, DNL and metadata:
            // every other marker libjpeg refuses, and a segment it doesn't
            // read could carry anything.
            0xC0..=0xC7 | 0xC9..=0xCF | SOS | DQT | 0xDC | DRI | APP0..=APP15 | COM => {}
            _ => return Err("an unknown marker"),
        }
        let len = usize::from(u16::from_be_bytes(bytes.get(at..at + 2).ok_or("cut off")?.try_into().unwrap()));
        if len < 2 {
            return Err("a damaged image");
        }
        let data = bytes.get(at + 2..at + len).ok_or("cut off")?;
        at += len;
        let kept: Option<std::borrow::Cow<[u8]>> = match code {
            // libjpeg reads a JFIF marker's first 14 bytes; past them is a
            // thumbnail, whose size is zeroed.
            APP0 if data.starts_with(b"JFIF\0") => data.get(..14).map(|jfif| {
                let mut jfif = jfif.to_vec();
                jfif[12..].fill(0);
                jfif.into()
            }),
            // And an Adobe marker's first 12.
            APP14 if data.starts_with(b"Adobe") => data.get(..12).map(Into::into),
            APP2 if data.starts_with(ICC_SIGNATURE) => Some(data.into()),
            // Viewers read orientation from the first EXIF block before the
            // image data.
            APP1 if !scans && !exif_seen && data.starts_with(EXIF_SIGNATURE) => {
                exif_seen = true;
                orientation = exif_orientation(&data[EXIF_SIGNATURE.len()..]);
                orientation.filter(|o| *o != 1).map(|o| minimal_exif(o).into())
            }
            APP0..=APP15 | COM => None,
            // A DNL segment holds the height in its first two bytes.
            0xDC => data.get(..2).map(Into::into),
            _ => Some(data.into()),
        };
        if let Some(data) = kept {
            out.extend_from_slice(&[0xFF, code]);
            out.extend_from_slice(&u16::try_from(data.len() + 2).map_err(|_| "a damaged image")?.to_be_bytes());
            out.extend_from_slice(&data);
        }
        if code == SOS {
            scans = true;
            // The entropy-coded data runs to the next marker. As in libjpeg
            // (jdhuff.c, jdmarker.c), 0xFF and any fill bytes (more 0xFF)
            // before 0x00 are a stuffed 0xFF, and before RST0 to RST7 a
            // restart; `layout` is stricter, refusing fill bytes there. A
            // file cut off in it (a download that stopped) is ended where
            // it stops, as libjpeg reads it: viewers show the part that's
            // there, as they did for the original.
            let start = at;
            let cut = loop {
                let Some(next) = bytes.get(at..).and_then(|rest| rest.iter().position(|b| *b == 0xFF)) else {
                    break true;
                };
                at += next;
                let mut code = at + 1;
                while bytes.get(code) == Some(&0xFF) {
                    code += 1;
                }
                match bytes.get(code) {
                    Some(0x00 | 0xD0..=0xD7) => at = code + 1,
                    Some(_) => break false,
                    None => break true,
                }
            };
            if cut {
                // Without the 0xFF bytes at the end, which would start a
                // marker.
                let end = bytes.len() - bytes[start..].iter().rev().take_while(|b| **b == 0xFF).count();
                out.extend_from_slice(&bytes[start..end]);
                out.extend_from_slice(&[0xFF, EOI]);
                return Ok((out, orientation));
            }
            out.extend_from_slice(&bytes[start..at]);
        }
    }
}

/// A smaller copy of a JPEG (see the module's comment), or why there's
/// none. It may come out no smaller; the caller checks.
pub(super) fn compact(bytes: &[u8], level: Optimization) -> anyhow::Result<Vec<u8>> {
    // Neither the transcoder nor the decoder should panic, but either would
    // only cost this one photo its compaction.
    std::panic::catch_unwind(AssertUnwindSafe(|| transcode(bytes, level)))
        .map_err(|panic| {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown error".into());
            anyhow!("optimizing JPEG panicked: {message}")
        })?
}

fn transcode(bytes: &[u8], level: Optimization) -> anyhow::Result<Vec<u8>> {
    let source = layout(bytes).map_err(|reason| anyhow!("{reason}"))?;
    // Before anything works through the image. This is the only size check
    // for a JPEG to send or a link preview's; for a received one,
    // `media::compact` checked the size `imagesize` read, which a frame
    // hidden in a comment can fool.
    let pixels = u64::from(source.width) * u64::from(source.height);
    if pixels > MAX_RECEIVED_PIXELS || pixels * u64::from(source.components) > MAX_RECEIVED_JPEG_SAMPLES {
        bail!("{} x {} pixels is over the limit", source.width, source.height);
    }
    entropy::check(&source.coding).map_err(|reason| anyhow!("a damaged image: {reason}"))?;
    // Hashed with a key of this run's, so a file can't be made to collide.
    let keys = std::hash::RandomState::new();
    let before = decoded(bytes, &keys).context("it doesn't decode cleanly")?;
    let options = TransformOptions {
        optimize: true,
        progressive: level == Optimization::Max,
        copy_markers: MarkerCopyMode::All,
        ..Default::default()
    };
    let out = transform_jpeg_with_options(bytes, &options).map_err(|e| anyhow!("optimizing JPEG: {e}"))?;
    let out = same_metadata(&source, out)?;
    if decoded(&out, &keys).context("the result doesn't decode")? != before {
        bail!("the result's pixels differ");
    }
    Ok(out)
}

/// The transcoder's output if it carries the source's metadata, in order.
/// Like jpegtran, it writes its own JFIF marker first in every YCbCr or
/// gray image, in place of the source's, and its own Adobe marker in place
/// of the source's in an RGB or CMYK one. An added JFIF marker is taken out
/// again when the source had none: a camera's EXIF belongs right after the
/// start. A replaced one must say what the source's said, but for its
/// version; the Adobe marker says how the colors were transformed, which the
/// pixel check covers.
fn same_metadata(source: &Layout, mut out: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    if !source.metadata.iter().any(is_jfif)
        && out.get(2..4) == Some(&[0xFF, APP0])
        && let Some(len) = out.get(4..6).map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])))
        && out.get(6..4 + len).is_some_and(|data| data.starts_with(b"JFIF\0"))
    {
        out.drain(2..4 + len);
    }
    let result = layout(&out).map_err(|reason| anyhow!("the result: {reason}"))?;
    entropy::check(&result.coding).map_err(|reason| anyhow!("the result: {reason}"))?;
    if sorted(&result) != sorted(source) {
        bail!("its metadata would change");
    }
    if (result.width, result.height, result.components) != (source.width, source.height, source.components) {
        bail!("its size would change");
    }
    Ok(out)
}

/// A layout's JFIF markers past their version (units, density and
/// thumbnail), its number of Adobe markers, and its other metadata in
/// order.
#[allow(clippy::type_complexity)]
fn sorted<'a>(layout: &Layout<'a>) -> (Vec<&'a [u8]>, usize, Vec<(u8, &'a [u8])>) {
    let (mut jfif, mut adobe, mut others) = (Vec::new(), 0, Vec::new());
    for m in &layout.metadata {
        if is_jfif(m) {
            jfif.push(m.1.get(7..).unwrap_or_default());
        } else if is_adobe(m) {
            adobe += 1;
        } else {
            others.push(*m);
        }
    }
    (jfif, adobe, others)
}

fn is_jfif((code, data): &(u8, &[u8])) -> bool {
    *code == APP0 && data.starts_with(b"JFIF\0")
}

fn is_adobe((code, data): &(u8, &[u8])) -> bool {
    *code == APP14 && data.starts_with(b"Adobe")
}

/// A keyed hash of the image's decoded pixels and size, decoding strictly:
/// any damage zune-jpeg would otherwise read past is an error.
fn decoded(bytes: &[u8], keys: &std::hash::RandomState) -> anyhow::Result<u64> {
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        // `transcode` has already capped the pixels; this only lifts the
        // decoder's default 16,384 on either side.
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|e| anyhow!("{e:?}"))?;
    let info = decoder.info().context("no header")?;
    let mut hasher = keys.build_hasher();
    hasher.write_u16(info.width);
    hasher.write_u16(info.height);
    hasher.write(&pixels);
    Ok(hasher.finish())
}

/// The frame and metadata of a JPEG made of only what `transcode` accepts:
/// one 8-bit baseline or progressive Huffman-coded frame, at most
/// `MAX_SCANS` scans, no Content Credentials, and nothing after its end.
fn layout(bytes: &[u8]) -> Result<Layout<'_>, &'static str> {
    if bytes.get(..2) != Some(&[0xFF, SOI]) {
        return Err("not a JPEG");
    }
    let mut at = 2;
    let mut frame = None;
    let mut scans = 0;
    let mut metadata = Vec::new();
    let mut coding = Vec::new();
    loop {
        // A marker: 0xFF, any number of fill bytes (0xFF), then its code.
        if bytes.get(at) != Some(&0xFF) {
            return Err("a damaged image");
        }
        while bytes.get(at) == Some(&0xFF) {
            at += 1;
        }
        let code = *bytes.get(at).ok_or("cut off")?;
        at += 1;
        if code == EOI {
            if at != bytes.len() {
                return Err("more after the image's end");
            }
            let (width, height, components) = frame.ok_or("no frame")?;
            if scans == 0 {
                return Err("no image data");
            }
            return Ok(Layout { width, height, components, metadata, coding });
        }
        let len = usize::from(u16::from_be_bytes(bytes.get(at..at + 2).ok_or("cut off")?.try_into().unwrap()));
        let data = bytes.get(at + 2..at + len.max(2)).ok_or("cut off")?;
        if len < 2 {
            return Err("a damaged image");
        }
        at += len;
        let mut entropy: &[u8] = &[];
        match code {
            // Baseline, extended or progressive, Huffman-coded.
            SOF0..=SOF2 => {
                if frame.is_some() {
                    return Err("more than one frame");
                }
                let [precision, h0, h1, w0, w1, n, ..] = *data else { return Err("a damaged image") };
                if precision != 8 {
                    return Err("not 8 bits a sample");
                }
                let (width, height) = (u16::from_be_bytes([w0, w1]), u16::from_be_bytes([h0, h1]));
                // A height of 0 is given later, in a DNL marker.
                if width == 0 || height == 0 {
                    return Err("no size in its frame header");
                }
                if !(1..=4).contains(&n) || data.len() != 6 + 3 * usize::from(n) {
                    return Err("a damaged image");
                }
                frame = Some((width, height, n));
            }
            SOS => {
                if frame.is_none() {
                    return Err("a scan before its frame");
                }
                scans += 1;
                if scans > MAX_SCANS {
                    return Err("too many scans");
                }
                // The entropy-coded data runs to the next marker; 0xFF 0x00
                // is a stuffed 0xFF and RST0 to RST7 are restarts within it.
                let start = at;
                loop {
                    at += bytes.get(at..).and_then(|rest| rest.iter().position(|b| *b == 0xFF)).ok_or("cut off")?;
                    match bytes.get(at + 1) {
                        Some(0x00 | 0xD0..=0xD7) => at += 2,
                        Some(_) => break,
                        None => return Err("cut off"),
                    }
                }
                entropy = &bytes[start..at];
            }
            // libjpeg takes each component's quantization table at its
            // first scan, zune-jpeg every component's at the first scan, and
            // the transcoder writes the last one defined: a table changed
            // between scans can look the same to the Rust decoders and not
            // to libjpeg.
            DQT if scans > 0 => return Err("a quantization table changed between scans"),
            DHT | DQT | DRI => {}
            // APP11 holds JUMBF boxes, Content Credentials (C2PA) among
            // them, whose signature covers the file's bytes: rewritten, a
            // genuine photo would read as altered.
            APP11 => return Err("it has APP11 (JUMBF) data, such as Content Credentials"),
            // The transcoder writes every marker after the start, and libjpeg
            // reads JFIF and Adobe markers (the colors) up to the first scan:
            // one after it would come to count.
            APP0..=APP15 | COM if scans > 0 => return Err("metadata after the image data begins"),
            APP0..=APP15 | COM => {
                if metadata.len() == MAX_METADATA_SEGMENTS {
                    return Err("too many metadata segments");
                }
                metadata.push((code, data));
            }
            // Lossless, hierarchical or arithmetic-coded frames, arithmetic
            // conditioning, a DNL height, a second SOI, a restart outside
            // a scan, or a reserved marker.
            _ => return Err("a kind of JPEG that isn't optimized"),
        }
        if matches!(code, SOF0..=SOF2 | DHT | DRI | SOS) {
            if coding.len() == MAX_CODING_SEGMENTS {
                return Err("too many segments");
            }
            coding.push(Segment { code, data, entropy });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(code: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, code];
        out.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    /// A JPEG's segments, without decoding: SOI, then `parts`, then EOI.
    fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
        [&[0xFF, SOI][..], &parts.concat(), &[0xFF, EOI]].concat()
    }

    fn frame(code: u8, precision: u8, width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![precision];
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        segment(code, &data)
    }

    /// A scan header and some entropy-coded data: a stuffed 0xFF, a
    /// restart, and fill bytes before the next marker.
    fn scan() -> Vec<u8> {
        let mut out = segment(SOS, &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
        out.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD3, 0x56, 0xFF, 0xFF]);
        out
    }

    fn photo() -> Vec<u8> {
        let pixels: Vec<u8> = (0..64 * 48 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 90).encode(&pixels, 64, 48, jpeg_encoder::ColorType::Rgb).unwrap();
        out
    }

    #[test]
    fn stripping_keeps_only_what_shows_the_photo() {
        let mut exif = minimal_exif(6);
        exif.extend_from_slice(b"GPS 47.6N");
        let mut jfif = b"JFIF\0\x01\x02\x01\x00\x48\x00\x48".to_vec();
        jfif.extend_from_slice(&[1, 1, 9, 9, 9]); // a 1x1 thumbnail
        let mut adobe = b"Adobe\0\x64\0\0\0\0\x01".to_vec();
        adobe.extend_from_slice(b"extra");
        let icc = [ICC_SIGNATURE, b"\x01\x01profile"].concat();
        let dqt = segment(DQT, &[0; 65]);
        let mut file = jpeg(&[
            segment(APP0, &jfif),
            segment(APP1, &exif),
            segment(APP1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>"),
            segment(APP1, &minimal_exif(3)),
            segment(APP2, &icc),
            segment(0xED, b"Photoshop 3.0\0IPTC"),
            segment(APP14, &adobe),
            dqt.clone(),
            frame(0xC9, 8, 64, 48), // arithmetic-coded: copied all the same
            segment(COM, b"shot here"),
            scan(),
            segment(COM, b"after the first scan"),
            scan(),
        ]);
        file.extend_from_slice(b"ftypmp42 a motion photo's video");
        let (out, orientation) = strip(&file).unwrap();
        assert_eq!(orientation, Some(6));
        // The fill bytes before a marker go too.
        let scan = || scan()[..scan().len() - 2].to_vec();
        let expected = jpeg(&[
            segment(APP0, b"JFIF\0\x01\x02\x01\x00\x48\x00\x48\0\0"),
            segment(APP1, &minimal_exif(6)),
            segment(APP2, &icc),
            segment(APP14, b"Adobe\0\x64\0\0\0\0\x01"),
            dqt,
            frame(0xC9, 8, 64, 48),
            scan(),
            scan(),
        ]);
        assert_eq!(out, expected);

        // Upright needs no EXIF; no image data, or a cut, is an error.
        let upright = jpeg(&[segment(APP1, &minimal_exif(1)), frame(SOF0, 8, 64, 48), scan()]);
        assert_eq!(strip(&upright).unwrap(), (jpeg(&[frame(SOF0, 8, 64, 48), scan()]), Some(1)));
        assert_eq!(strip(&jpeg(&[frame(SOF0, 8, 64, 48)])), Err("no image data"));
        // Cut off in its image data, it's ended there; in a header, it's an
        // error.
        let whole = jpeg(&[frame(SOF0, 8, 64, 48), scan()]);
        let ended = |cut: usize| [&whole[..cut], &[0xFF, EOI][..]].concat();
        assert_eq!(strip(&whole[..whole.len() - 2]).unwrap().0, whole);
        assert_eq!(strip(&whole[..whole.len() - 1]).unwrap().0, whole);
        assert_eq!(strip(&whole[..whole.len() - 3]).unwrap().0, ended(whole.len() - 3));
        assert_eq!(strip(&whole[..12]), Err("cut off"));

        // Stray bytes, a stuffed zero, TEM or a restart between segments are
        // passed over, as libjpeg passes over them; an unknown marker, which
        // libjpeg refuses, is refused; a DNL segment keeps only its height.
        let mut messy = segment(DQT, &[0; 65]);
        messy.extend_from_slice(b"stray");
        messy.extend_from_slice(&[0xFF, 0x00, 0xFF, 0x01, 0xFF, 0xD4]);
        let clean = |dnl: &[u8]| jpeg(&[segment(DQT, &[0; 65]), frame(SOF0, 8, 64, 0), scan(), segment(0xDC, dnl)]);
        let file = jpeg(&[messy, frame(SOF0, 8, 64, 0), scan(), segment(0xDC, b"\0\x30 hidden")]);
        assert_eq!(strip(&file).unwrap().0, clean(b"\0\x30"));
        for unknown in [0x02, 0xC8, 0xDE, 0xDF, 0xF0, 0xFD] {
            let file = jpeg(&[segment(unknown, b"hidden"), frame(SOF0, 8, 64, 48), scan()]);
            assert_eq!(strip(&file), Err("an unknown marker"), "{unknown:#x}");
        }

        // Fill bytes before a stuffed zero or a restart are image data, as
        // libjpeg reads them (an encoder wrote a photo this way).
        let mut filled = segment(SOS, &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
        filled.extend_from_slice(&[0x12, 0xFF, 0xFF, 0x00, 0x34, 0xFF, 0xFF, 0xD0, 0x56]);
        let file = jpeg(&[frame(SOF0, 8, 64, 48), filled]);
        assert_eq!(strip(&file).unwrap().0, file);
        assert_eq!(strip(&file[..file.len() - 5]).unwrap().0, [&file[..file.len() - 6], &[0xFF, EOI][..]].concat());
    }

    fn photo_tagged(photo: &[u8], exif: &[u8]) -> Vec<u8> {
        [&photo[..2], &segment(APP1, exif), &photo[2..]].concat()
    }

    #[test]
    fn a_photo_to_send_the_transcoder_refuses_goes_stripped() {
        // Damaged (see below), with a GPS position.
        let whole = photo();
        let damaged = [&whole[..whole.len() - 2], &[0x12; 12][..], &[0xFF, EOI][..]].concat();
        let mut exif = minimal_exif(6);
        exif.extend_from_slice(b"GPS 47.6N");
        let tagged = [&damaged[..2], &segment(APP1, &exif), &damaged[2..]].concat();
        assert!(compact(&strip(&tagged).unwrap().0, Optimization::Max).is_err());
        assert_eq!(prepare(&tagged, Optimization::Max).unwrap(), strip(&tagged).unwrap());
        // At Off, only stripped.
        assert_eq!(prepare(&photo_tagged(&whole, &exif), Optimization::Off).unwrap(), strip(&photo_tagged(&whole, &exif)).unwrap());
        // Whole, it's transcoded: progressive, and smaller.
        let tagged = [&whole[..2], &segment(APP1, &exif), &whole[2..]].concat();
        let (sent, orientation) = prepare(&tagged, Optimization::Max).unwrap();
        assert_eq!(orientation, Some(6));
        assert!(sent.len() < strip(&tagged).unwrap().0.len());
        assert!(layout(&sent).unwrap().coding.iter().any(|s| s.code == SOF2));
        assert!(!sent.windows(5).any(|w| w == b"47.6N"));
    }

    #[test]
    fn a_damaged_photo_the_transcoder_reads_past_is_left_alone() {
        // Twelve bytes too many at the end of its image data: libjpeg warns
        // of extraneous data, and decoders that read past it may not agree
        // on the picture. The transcoder takes it.
        let whole = photo();
        let damaged = [&whole[..whole.len() - 2], &[0x12; 12][..], &[0xFF, EOI][..]].concat();
        assert!(layout(&damaged).is_ok());
        let options = TransformOptions { optimize: true, ..Default::default() };
        assert!(transform_jpeg_with_options(&damaged, &options).is_ok());
        let reason = compact(&damaged, Optimization::Max).unwrap_err();
        assert_eq!(format!("{reason:#}"), "a damaged image: extraneous data");
        // Whole, it's made smaller.
        assert!(compact(&whole, Optimization::Max).is_ok());
    }

    #[test]
    fn the_size_is_checked_before_the_image_data() {
        // A 65,535-pixel square, its frame after fill bytes (which the size
        // `media::compact` checks may not see): refused for its size, not
        // after a pass over its image data.
        let mut huge = jpeg(&[frame(SOF0, 8, 65535, 65535), scan()]);
        huge.splice(2..2, [0xFF, 0xFF]);
        let reason = compact(&huge, Optimization::Max).unwrap_err();
        assert_eq!(format!("{reason:#}"), "65535 x 65535 pixels is over the limit");
    }

    #[test]
    fn the_layout_lists_the_frame_and_metadata_in_order() {
        let exif = segment(0xE1, b"Exif\0\0rest");
        let comment = segment(COM, b"shot here");
        let file = jpeg(&[exif, segment(DQT, &[0; 65]), frame(SOF2, 8, 640, 480), comment, scan(), scan()]);
        let l = layout(&file).unwrap();
        assert_eq!((l.width, l.height, l.components), (640, 480, 3));
        assert_eq!(l.metadata, [(0xE1, &b"Exif\0\0rest"[..]), (COM, b"shot here")]);
        // The frame and scans, each scan with its entropy-coded data.
        assert_eq!(l.coding.iter().map(|s| s.code).collect::<Vec<_>>(), [SOF2, SOS, SOS]);
        assert_eq!(l.coding[1].entropy, &scan()[14..21]);
    }

    #[test]
    fn the_layout_refuses_what_the_transcoder_would_mishandle() {
        let ok = |parts: &[Vec<u8>]| layout(&jpeg(parts)).map(|_| ());
        assert_eq!(ok(&[frame(SOF0, 8, 64, 48), scan()]), Ok(()));
        // More after the end: a gain map or a motion photo's video.
        let mut more = jpeg(&[frame(SOF0, 8, 64, 48), scan()]);
        more.extend_from_slice(b"ftypmp42");
        assert_eq!(layout(&more).map(|_| ()), Err("more after the image's end"));
        // Cut off: no end, or mid-segment.
        let whole = jpeg(&[frame(SOF0, 8, 64, 48), scan()]);
        assert_eq!(layout(&whole[..whole.len() - 2]).map(|_| ()), Err("cut off"));
        assert_eq!(layout(&whole[..12]).map(|_| ()), Err("cut off"));
        // Content Credentials.
        assert!(ok(&[segment(APP11, b"JP\0\0jumb"), frame(SOF0, 8, 64, 48), scan()]).is_err());
        // A height given later (DNL), or no width.
        assert!(ok(&[frame(SOF0, 8, 64, 0), scan()]).is_err());
        assert!(ok(&[frame(SOF0, 8, 0, 48), scan()]).is_err());
        // 12 bits, lossless, arithmetic-coded, two frames, no frame, no scan.
        assert!(ok(&[frame(SOF0, 12, 64, 48), scan()]).is_err());
        assert!(ok(&[frame(0xC3, 8, 64, 48), scan()]).is_err());
        assert!(ok(&[frame(0xC9, 8, 64, 48), scan()]).is_err());
        assert!(ok(&[frame(SOF0, 8, 64, 48), frame(SOF0, 8, 64, 48), scan()]).is_err());
        assert!(ok(&[scan()]).is_err());
        assert!(ok(&[frame(SOF0, 8, 64, 48)]).is_err());
        // A quantization table changed between scans (before them is fine).
        let dqt = segment(DQT, &[0; 65]);
        assert_eq!(ok(&[dqt.clone(), frame(SOF2, 8, 64, 48), dqt.clone(), scan()]), Ok(()));
        assert_eq!(ok(&[frame(SOF2, 8, 64, 48), scan(), dqt, scan()]), Err("a quantization table changed between scans"));
        // Metadata after the first scan.
        assert_eq!(ok(&[frame(SOF2, 8, 64, 48), scan(), segment(COM, b"x"), scan()]), Err("metadata after the image data begins"));
        // Bytes between segments.
        let mut stray = frame(SOF0, 8, 64, 48);
        stray.push(0);
        assert!(ok(&[stray, scan()]).is_err());
        // Too many scans, or too many metadata segments.
        let mut parts = vec![frame(SOF2, 8, 64, 48)];
        parts.extend(std::iter::repeat_n(scan(), MAX_SCANS));
        assert_eq!(ok(&parts), Ok(()));
        parts.push(scan());
        assert_eq!(ok(&parts), Err("too many scans"));
        let mut parts = vec![segment(COM, b"x"); MAX_METADATA_SEGMENTS];
        parts.extend([frame(SOF0, 8, 64, 48), scan()]);
        assert_eq!(ok(&parts), Ok(()));
        parts.insert(0, segment(COM, b"x"));
        assert_eq!(ok(&parts), Err("too many metadata segments"));
    }
}
