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

/// `ffmpeg`/`ffprobe`, also where Homebrew puts them (an app started from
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

/// `name` (ffmpeg or ffprobe), confined to reading `input`, and told to
/// open local files only, in the containers Signal's videos come in (MP4
/// and QuickTime, Matroska and WebM, Ogg, and GIF for GIFs sent as such),
/// not whatever its probing guesses.
fn confined(name: &str, input: &Path) -> anyhow::Result<Command> {
    let program = tool(name).with_context(|| format!("{name} isn't installed (brew install ffmpeg)"))?;
    let mut command = signal_sandbox::command(&program, &[input]).with_context(|| format!("couldn't confine {name}, so it didn't run"))?;
    command.args(["-v", "error", "-protocol_whitelist", "file", "-format_whitelist", "mov,matroska,ogg,gif"]);
    Ok(command)
}

/// How long a run may take: a crafted file can make it wait without using
/// the CPU time `signal_sandbox` caps.
const DEADLINE: Duration = Duration::from_secs(60);

/// Runs `command` for its output, at most `max_bytes` of it (what it sends
/// past that is cut off and the run stopped) and for at most `deadline` (a
/// run past it is stopped and fails). Whether it was cut off, too.
fn output_capped(mut command: Command, max_bytes: u64, deadline: Duration) -> anyhow::Result<(Vec<u8>, std::process::ExitStatus, bool)> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let stdout = child.stdout.take().context("no output")?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(max_bytes).read_to_end(&mut out);
        let _ = send.send((out, read));
    });
    let (result, late) = match receive.recv_timeout(deadline) {
        Ok(result) => (result, false),
        Err(_) => {
            // It can't start other processes, so its pipe closes with it.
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
    if late {
        bail!("stopped after {} seconds", deadline.as_secs_f32());
    }
    read?;
    Ok((out, status, capped))
}

/// Width, height and frame rate of the first video stream.
fn probe(path: &Path) -> anyhow::Result<(u32, u32, f32)> {
    let mut command = confined("ffprobe", path)?;
    command.args(["-select_streams", "v:0", "-show_entries", "stream=width,height,avg_frame_rate", "-of", "csv=p=0"]).arg(path);
    // One line of three numbers.
    let (out, status, _) = output_capped(command, 4096, DEADLINE).context("running ffprobe")?;
    if !status.success() {
        bail!("ffprobe failed: {status}");
    }
    parse_probe(&String::from_utf8_lossy(&out))
}

fn parse_probe(text: &str) -> anyhow::Result<(u32, u32, f32)> {
    let mut parts = text.trim().split(',');
    let width: u32 = parts.next().context("no width")?.trim().parse()?;
    let height: u32 = parts.next().context("no height")?.trim().parse()?;
    let rate = parts.next().unwrap_or("25/1").trim();
    let fps = match rate.split_once('/') {
        Some((n, d)) => n.parse::<f32>().unwrap_or(25.) / d.parse::<f32>().unwrap_or(1.).max(1.),
        None => rate.parse().unwrap_or(25.),
    };
    if width == 0 || height == 0 {
        bail!("video has no size");
    }
    Ok((width, height, if fps.is_finite() && fps > 0. { fps } else { 25. }))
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
        .args(["-t", &MAX_SECONDS.to_string(), "-an"])
        .args(["-vf", &format!("fps={fps},scale={w}:{h}")])
        // gpui's images are BGRA, so ask for that directly.
        .args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
    // No more than the frames we asked for, whatever ffmpeg sends.
    let max_bytes = (w * h * 4) as u64 * (MAX_SECONDS as f32 * fps).ceil() as u64;
    let (raw, status, capped) = output_capped(command, max_bytes, DEADLINE).context("running ffmpeg")?;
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
        // At most MAX_POSTER_WIDTH wide and MAX_HEIGHT tall, its shape
        // kept, and even sides of at least 2 (a 2 × 4000 video is 2 wide
        // and as tall as it is).
        .args(["-frames:v", "1", "-vf", &format!("scale=w='max(2,trunc(min({MAX_POSTER_WIDTH},min(iw,{MAX_HEIGHT}*iw/ih))/2)*2)':h='max(2,round(ow*ih/iw/2)*2)'")])
        .args(["-c:v", "png", "-f", "image2pipe", "-"]);
    let (png, made, capped) = output_capped(command, MAX_POSTER_BYTES, DEADLINE).context("running ffmpeg")?;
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
        assert_eq!(parse_probe("480,270,30000/1001\n").unwrap().0, 480);
        assert!((parse_probe("480,270,30000/1001").unwrap().2 - 29.97).abs() < 0.01);
        assert_eq!(parse_probe("100,50,0/0").unwrap().2, 25.);
        assert!(parse_probe("").is_err());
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

    #[test]
    fn a_run_past_its_deadline_is_stopped() {
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("30");
        let started = std::time::Instant::now();
        let error = output_capped(sleep, 16, Duration::from_millis(200)).unwrap_err();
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
