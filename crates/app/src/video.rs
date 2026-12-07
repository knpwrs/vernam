//! Looping silent video (Signal's GIFs are MP4s) decoded into an animated
//! image with the `ffmpeg` command-line tool. Frames are scaled to display
//! size and capped in rate and length, so memory stays modest.
//!
//! The videos come from other people, and FFmpeg parses them as soon as a
//! chat shows them. Desktop decodes video in Chromium's sandboxed renderer;
//! here FFmpeg runs confined (`signal_sandbox`): it reads the one video,
//! writes nothing, opens no connection, and hands back what it made through
//! a pipe.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, bail};
use gpui_kit::RenderImage;

/// GIFs are short; this bounds memory for unusually long ones.
const MAX_SECONDS: u32 = 15;
const MAX_FPS: f32 = 30.;

/// `ffmpeg`, also where Homebrew puts it (an app started from
/// Finder doesn't get the shell's PATH), or else on the PATH (its absolute
/// directories: never one relative to wherever the app runs from).
fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        .iter()
        .map(PathBuf::from)
        .chain(std::env::split_paths(&path))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

/// `name` (ffmpeg), confined to reading `input`, and told to
/// open local files only, in the containers Signal's videos come in (MP4
/// and QuickTime, Matroska and WebM, Ogg, and GIF for GIFs sent as such),
/// with the codecs they carry (`DECODERS`), not whatever its probing
/// guesses: a Cinepak or RealVideo file named `.mp4` is refused.
fn confined(name: &str, input: &Path) -> anyhow::Result<Command> {
    let program = tool(name).with_context(|| format!("{name} isn't installed (brew install ffmpeg)"))?;
    let mut command = signal_sandbox::command(&program, &[input]).with_context(|| format!("couldn't confine {name}, so it didn't run"))?;
    command.args(["-v", "error", "-protocol_whitelist", "file", "-format_whitelist", "mov,matroska,ogg,gif", "-codec_whitelist", DECODERS]);
    Ok(command)
}

/// FFmpeg's decoders for what videos sent from Signal's apps and the web
/// hold: Chromium's video codecs, which Desktop plays (H.264, HEVC, VP8,
/// VP9, AV1), and GIF. Desktop plays no MPEG-4 Part 2 or Theora; they're
/// here on purpose, for older Android phones' 3GP videos and Ogg files, at
/// the cost of two small decoders. No sound: nothing here plays it, and
/// ffmpeg leaves a track it may not decode alone.
const DECODERS: &str = "h264,hevc,vp8,libvpx,vp9,libvpx-vp9,av1,libdav1d,libaom-av1,mpeg4,theora,gif";

/// How long a run may take: a crafted file can make it wait without using
/// the CPU time `signal_sandbox` caps.
const DEADLINE: Duration = Duration::from_secs(60);

/// What a run sent and how it ended.
struct Run {
    out: Vec<u8>,
    /// Its errors, when asked for (`err_bytes`).
    err: Vec<u8>,
    status: std::process::ExitStatus,
    /// Whether its output was cut off at the limit.
    capped: bool,
}

/// Runs `command` for its output, at most `max_bytes` of it (what it sends
/// past that is cut off and the run stopped), at most `err_bytes` of its
/// errors (none at 0), and for at most `deadline` (a run past it is stopped
/// and fails).
fn output_capped(mut command: Command, max_bytes: u64, err_bytes: u64, deadline: Duration) -> anyhow::Result<Run> {
    command.stdout(Stdio::piped()).stderr(if err_bytes > 0 { Stdio::piped() } else { Stdio::null() });
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().context("no output")?;
    // Its errors, read alongside so neither pipe fills while the other is read.
    let err = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            let mut err = Vec::new();
            let _ = stderr.take(err_bytes).read_to_end(&mut err);
            err
        })
    });
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(max_bytes).read_to_end(&mut out);
        let _ = send.send((out, read));
    });
    let (result, late) = match receive.recv_timeout(deadline) {
        Ok(result) => (result, false),
        Err(_) => {
            // It can't start other processes, so its pipes close with it.
            let _ = child.kill();
            (receive.recv().context("reading its output")?, true)
        }
    };
    let (out, read) = result;
    let capped = out.len() as u64 >= max_bytes;
    if capped || read.is_err() {
        // It may still be writing; never wait on a blocked pipe.
        let _ = child.kill();
    }
    let status = child.wait()?;
    let err = err.and_then(|reader| reader.join().ok()).unwrap_or_default();
    if late {
        bail!("stopped after {} seconds", deadline.as_secs_f32());
    }
    read?;
    Ok(Run { out, err, status, capped })
}

/// Width, height (as shown, after any rotation) and frame rate of the first
/// video stream. ffmpeg decodes its first frame for the size and names the
/// rate as it reads the file. Not ffprobe: it opens a decoder for every
/// stream, and fails on a sound or subtitle track whose codec isn't one of
/// `DECODERS`, where ffmpeg leaves the track alone.
fn probe(path: &Path) -> anyhow::Result<(u32, u32, f32)> {
    let mut command = confined("ffmpeg", path)?;
    // It says what it read at `info`; the last `-v` given counts.
    command.args(["-v", "info", "-hide_banner", "-i"]).arg(path).args(["-map", "0:V:0", "-frames:v", "1", "-c:v", "pam", "-pix_fmt", "rgba", "-f", "image2pipe", "-"]);
    // The frame's header is enough; it's stopped there.
    let run = output_capped(command, 256, 1 << 20, DEADLINE).context("running ffmpeg")?;
    if !run.capped && !run.status.success() {
        bail!("ffmpeg read no frame: {}", run.status);
    }
    let (width, height) = pam_size(&run.out).context("ffmpeg read no frame")?;
    if width == 0 || height == 0 {
        bail!("video has no size");
    }
    Ok((width, height, input_fps(&String::from_utf8_lossy(&run.err)).unwrap_or(25.)))
}

/// A PAM frame's width and height, from its header.
fn pam_size(pam: &[u8]) -> Option<(u32, u32)> {
    let header = pam.strip_prefix(b"P7\n")?;
    let header = &header[..header.windows(6).position(|w| w == b"ENDHDR")?];
    let text = std::str::from_utf8(header).ok()?;
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.trim().parse::<u32>().ok());
    Some((field("WIDTH ")?, field("HEIGHT ")?))
}

/// The frame rate ffmpeg names for its input's first video stream
/// (`Stream #0:0...: Video: h264 ..., 29.97 fps, 30 tbr, ...`), from its
/// log. A crafted file can make a line of its log look like one (ffmpeg
/// prints metadata keys and a stream's language as they are), but it then
/// only picks its own frame rate, which it does anyway, and the caller caps
/// it at `MAX_FPS`.
fn input_fps(log: &str) -> Option<f32> {
    let input = log.split("\nOutput #").next()?;
    let line = input
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("Stream #0:") && line.contains(": Video: ") && !line.contains("(attached pic)"))?;
    let rate = |unit: &str| {
        line.split(", ").find_map(|part| {
            let number = part.strip_suffix(unit)?;
            let (number, scale) = match number.strip_suffix('k') {
                Some(n) => (n, 1000.),
                None => (number, 1.),
            };
            number.parse::<f32>().ok().map(|n| n * scale)
        })
    };
    rate(" fps").or_else(|| rate(" tbr")).filter(|fps| fps.is_finite() && *fps > 0.)
}

/// Tallest output: a very tall video still fits a sane buffer.
const MAX_HEIGHT: u32 = 1200;

/// Output size: at most `max_width` wide and `MAX_HEIGHT` tall, keeping the
/// aspect ratio, even dimensions (as encoders like).
fn output_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    let scale = (max_width as f32 / width as f32).min(MAX_HEIGHT as f32 / height as f32).min(1.);
    let w = ((width as f32 * scale).round() as u32).max(2) & !1;
    let h = ((height as f32 * scale).round() as u32).max(2) & !1;
    (w, h)
}

/// Decodes the video at `path` into an animated image `max_width` wide at
/// most. Blocking: run it off the UI thread.
pub fn decode_loop(path: &Path, max_width: u32) -> anyhow::Result<RenderImage> {
    let (width, height, fps) = probe(path)?;
    let (w, h) = output_size(width, height, max_width);
    let fps = fps.min(MAX_FPS);
    let mut command = confined("ffmpeg", path)?;
    command
        .arg("-i")
        .arg(path)
        // The stream `probe` measured, not whichever ffmpeg would pick
        // (`V`: a video, not a cover image).
        .args(["-map", "0:V:0"])
        .args(["-t", &MAX_SECONDS.to_string(), "-an"])
        .args(["-vf", &format!("fps={fps},scale={w}:{h}")])
        // gpui's images are BGRA, so ask for that directly.
        .args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
    // No more than the frames we asked for, whatever ffmpeg sends.
    let max_bytes = (w * h * 4) as u64 * (MAX_SECONDS as f32 * fps).ceil() as u64;
    let Run { out: raw, status, capped, .. } = output_capped(command, max_bytes, 0, DEADLINE).context("running ffmpeg")?;
    // A decode that failed partway isn't a loop to show (a capped one, which
    // we stopped, is).
    if !capped && !status.success() {
        bail!("ffmpeg failed: {status}");
    }

    let frame_bytes = (w * h * 4) as usize;
    // The exact rate ffmpeg resampled to (29.97 isn't 30).
    let delay = image::Delay::from_numer_denom_ms((1_000_000. / fps.max(1.)) as u32, 1000);
    let frames: Vec<image::Frame> = raw
        .chunks_exact(frame_bytes)
        .filter_map(|chunk| image::RgbaImage::from_raw(w, h, chunk.to_vec()))
        .map(|buffer| image::Frame::from_parts(buffer, 0, 0, delay))
        .collect();
    if frames.is_empty() {
        bail!("no frames decoded");
    }
    Ok(RenderImage::new(frames))
}

/// A still of the video's first frame (at most `MAX_POSTER_WIDTH` wide),
/// saved beside it, for showing it in a message. Made once; blocking.
pub fn poster(path: &Path) -> anyhow::Result<PathBuf> {
    let out = path.with_extension("poster.png");
    if out.exists() {
        return Ok(out);
    }
    // ffmpeg may write no file, so it sends the PNG through its output.
    let mut command = confined("ffmpeg", path)?;
    command
        .arg("-i")
        .arg(path)
        .args(["-map", "0:V:0"])
        // At most MAX_POSTER_WIDTH wide and MAX_HEIGHT tall, its shape
        // kept, and even sides of at least 2 (a 2 × 4000 video is 2 wide
        // and as tall as it is).
        .args(["-frames:v", "1", "-vf", &format!("scale=w='max(2,trunc(min({MAX_POSTER_WIDTH},min(iw,{MAX_HEIGHT}*iw/ih))/2)*2)':h='max(2,round(ow*ih/iw/2)*2)'")])
        .args(["-c:v", "png", "-f", "image2pipe", "-"]);
    let Run { out: png, status: made, capped, .. } = output_capped(command, MAX_POSTER_BYTES, 0, DEADLINE).context("running ffmpeg")?;
    if !made.success() || capped {
        bail!("ffmpeg made no still: {made}");
    }
    // The app decodes it, so it's checked to be the size asked for.
    let Some((width, height)) = png_size(&png) else { bail!("ffmpeg's still isn't a PNG") };
    if width > MAX_POSTER_WIDTH || width as u64 * height as u64 > MAX_POSTER_PIXELS {
        bail!("ffmpeg's still is {width} × {height}");
    }
    // Written under another name, and renamed once whole: a write that
    // dies partway leaves no poster to be reused.
    let partial = path.with_extension("poster.partial.png");
    std::fs::write(&partial, &png)?;
    std::fs::rename(&partial, &out)?;
    Ok(out)
}

/// A poster is shown at most this wide (Desktop's media width, at 2×).
const MAX_POSTER_WIDTH: u32 = 600;
/// A 600 × 1200 PNG is under 3 MB raw; anything past this isn't one.
const MAX_POSTER_BYTES: u64 = 16 << 20;
/// No poster has more pixels than one `MAX_POSTER_WIDTH` × `MAX_HEIGHT`
/// (a very thin one is 2 wide and taller than that, but smaller).
const MAX_POSTER_PIXELS: u64 = MAX_POSTER_WIDTH as u64 * MAX_HEIGHT as u64;

/// A PNG's width and height, from its header.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let number = |at: usize| png.get(at..at + 4).map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
    Some((number(16)?, number(20)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_output_and_sizes() {
        assert_eq!(input_fps("  Stream #0:0: Video: png, 90k tbr (attached pic)\n  Stream #0:1: Video: h264, 24 fps\n"), Some(24.), "not a cover image");
        let log = "Input #0, mov,mp4, from 'x.mp4':\n  Metadata:\n    title           : one\n                    : Stream #0:9: Video: x, 99 fps\n  Stream #0:0[0x1](und): Audio: aac, 44100 Hz\n  Stream #0:1[0x2](und): Video: h264 (High), yuv420p, 480x270, 29.97 fps, 29.97 tbr, 30k tbn\nOutput #0, image2pipe, to 'pipe:':\n  Stream #0:0: Video: pam, 60 fps\n";
        assert!((input_fps(log).unwrap() - 29.97).abs() < 0.01, "the input's video, not metadata or the output");
        assert_eq!(input_fps("  Stream #0:0: Video: gif, bgra, 64x48, 1k tbr, 100 tbn\n"), Some(1000.), "tbr without fps");
        assert_eq!(input_fps("  Stream #0:0: Audio: aac\n"), None);
        assert_eq!(pam_size(b"P7\nWIDTH 64\nHEIGHT 48\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\xff"), Some((64, 48)));
        assert_eq!(pam_size(b"P7\nWIDTH 64\n"), None, "cut short");
        assert_eq!(output_size(480, 270, 300), (300, 168));
        assert_eq!(output_size(201, 101, 400), (200, 100));
        assert_eq!(output_size(2, 20_000, 300), (2, 1200), "tall videos are capped");
    }

    /// Needs ffmpeg installed.
    #[test]
    fn decodes_a_generated_clip() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=320x180:rate=10:duration=1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        let image = decode_loop(&clip, 160).unwrap();
        assert_eq!(image.frame_count(), 10);
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (160, 90));
    }

    /// Needs ffmpeg installed.
    #[test]
    fn a_video_gets_a_poster_once() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("wide.mp4");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=1280x720:rate=10:duration=1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        let poster = poster(&clip).unwrap();
        assert_eq!(poster, dir.path().join("wide.poster.png"));
        let size = image::image_dimensions(&poster).unwrap();
        assert_eq!(size, (600, 338), "at most 600 wide, its shape kept");
        let made_at = std::fs::metadata(&poster).unwrap().modified().unwrap();
        assert_eq!(super::poster(&clip).unwrap(), poster);
        assert_eq!(std::fs::metadata(&poster).unwrap().modified().unwrap(), made_at, "made once");
    }

    /// Needs ffmpeg installed.
    #[test]
    fn a_tall_video_gets_a_poster_no_taller_than_loops() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("tall.mp4");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=100x4000:rate=10:duration=1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        let size = image::image_dimensions(poster(&clip).unwrap()).unwrap();
        assert_eq!(size, (30, 1200));
        // Thinner than 600:1200 can shrink to: 2 wide, as tall as it is.
        let thin = dir.path().join("thin.mp4");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=2x4000:rate=10:duration=1", "-pix_fmt", "yuv420p"])
            .arg(&thin)
            .status()
            .unwrap();
        assert!(made.success());
        assert_eq!(image::image_dimensions(poster(&thin).unwrap()).unwrap(), (2, 4000));
    }

    /// Needs ffmpeg (with VP8) installed.
    #[test]
    fn an_ogg_video_gets_a_poster() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.ogv");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1", "-c:v", "libvpx"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg with VP8 not available; skipping");
            return;
        }
        assert_eq!(image::image_dimensions(poster(&clip).unwrap()).unwrap(), (64, 48));
    }

    /// Needs ffmpeg installed. A phone's portrait video is stored wide and
    /// marked turned; it's measured as shown.
    #[test]
    fn a_turned_video_is_measured_as_shown() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.mp4");
        let clip = dir.path().join("turned.mp4");
        let ffmpeg = tool("ffmpeg").unwrap_or_default();
        let made = Command::new(&ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1", "-pix_fmt", "yuv420p"])
            .arg(&plain)
            .status();
        // Copied, so stored 64 × 48 and only marked turned (re-encoding
        // would turn the pixels).
        let tagged = made.is_ok_and(|s| s.success())
            && Command::new(&ffmpeg).args(["-v", "error", "-display_rotation", "90", "-i"]).arg(&plain).args(["-c", "copy"]).arg(&clip).status().is_ok_and(|s| s.success());
        if !tagged {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        let (width, height, _) = probe(&clip).unwrap();
        assert_eq!((width, height), (48, 64));
        let image = decode_loop(&clip, 64).unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (48, 64));
    }

    #[test]
    fn a_run_past_its_deadline_is_stopped() {
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("30");
        let started = std::time::Instant::now();
        let error = output_capped(sleep, 16, 0, Duration::from_millis(200)).err().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "not waited out");
        assert!(error.to_string().contains("stopped after"), "{error}");
    }

    #[test]
    fn a_png_tells_its_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(600u32.to_be_bytes());
        png.extend(1200u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((600, 1200)));
        assert_eq!(png_size(&png[..20]), None, "cut short");
        assert_eq!(png_size(b"GIF89a"), None);
    }

    /// Needs ffmpeg installed. A video with sound is read, though its
    /// sound's codec isn't allowed, and one in a codec no Signal app sends,
    /// inside a container that's allowed, isn't.
    #[test]
    fn codecs_signal_sends_are_decoded_and_others_refused() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, args: &[&str]| {
            let clip = dir.path().join(name);
            let made = Command::new(tool("ffmpeg").unwrap_or_default())
                .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1"])
                .args(args)
                .arg(&clip)
                .status();
            made.is_ok_and(|s| s.success()).then_some(clip)
        };
        let (Some(sound), Some(cinepak)) = (
            make("sound.mp4", &["-f", "lavfi", "-i", "sine", "-t", "1", "-c:a", "aac", "-pix_fmt", "yuv420p"]),
            make("cinepak.mp4", &["-c:v", "cinepak", "-f", "mov"]),
        ) else {
            eprintln!("ffmpeg not available; skipping");
            return;
        };
        assert_eq!(probe(&sound).unwrap().0, 64);
        assert_eq!(decode_loop(&sound, 64).unwrap().frame_count(), 10);
        assert!(poster(&cinepak).is_err());
        assert!(decode_loop(&cinepak, 64).is_err());
    }

    /// Needs ffmpeg installed. Only Signal's containers are opened, however
    /// the file is named.
    #[test]
    fn a_video_in_another_container_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let made = Command::new(tool("ffmpeg").unwrap_or_default())
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1", "-f", "avi"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        assert!(poster(&clip).is_err());
        assert!(decode_loop(&clip, 64).is_err());
        assert!(!dir.path().join("clip.poster.png").exists() && !dir.path().join("clip.poster.partial.png").exists());
    }
}
