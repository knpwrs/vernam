//! Saving a received file where the user chose, for the app's Save and the
//! terminal app's `/save`: the name it's saved under, made safe, and a copy
//! that never overwrites a file already there.

use std::path::{Path, PathBuf};

/// The name to save a file under: the name it was sent with, made safe,
/// else Desktop's `signal-<time>.<ext>` (`getSuggestedFilename`), the
/// extension taken from the file kept here.
pub fn download_name(file_name: Option<&str>, path: &Path, at: chrono::DateTime<chrono::Local>) -> String {
    if let Some(name) = file_name.map(sanitize).filter(|n| !n.is_empty()) {
        return name;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "jpg".into());
    format!("signal-{}.{}", at.format("%Y-%m-%d-%H%M%S"), sanitize(&ext))
}

/// A file name from someone else can't carry a path out of the folder it's
/// saved in: no separators, no control characters, no leading dots (so no
/// `..` and nothing hidden). Nor can it hide its extension: bidirectional
/// controls go too, so "invoice\u{202E}fdp.command" isn't shown as
/// "invoicednammoc.pdf".
pub fn sanitize(name: &str) -> String {
    let bidi = |c: &char| matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    let kept: String = name.chars().filter(|c| !matches!(c, '/' | '\\' | ':') && !c.is_control() && !bidi(c)).collect();
    // Dots and spaces together: ". .command" isn't left hidden.
    kept.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).trim_end().to_owned()
}

/// Copies `source` into `dir` as `name` (made safe; or `name (1)`, …),
/// claiming the name atomically so a file that appears meanwhile is never
/// overwritten. Returns where it went.
pub fn save_copy(source: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let name = sanitize(name);
    let name = if name.is_empty() { "file".to_owned() } else { name };
    let mut input = std::fs::File::open(source)?;
    for _ in 0..1000 {
        let target = unique_path(dir, &name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut output) => {
                if let Err(error) = std::io::copy(&mut input, &mut output) {
                    // No truncated file left behind.
                    drop(output);
                    let _ = std::fs::remove_file(&target);
                    return Err(error);
                }
                return Ok(target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no free file name"))
}

/// `name`, or `name (1)`, `name (2)`… if taken.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("some name is free")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_are_safe_and_unique() {
        let dir = tempfile::tempdir().unwrap();
        let path = Path::new("/x/123-0.png");
        let now = chrono::Local::now();
        assert_eq!(download_name(Some("../../etc/passwd"), path, now), "etcpasswd");
        assert_eq!(download_name(Some("..\\a\u{7}\u{0}b:c.txt"), path, now), "abc.txt");
        assert_eq!(download_name(Some(".."), path, now).len(), "signal-2026-01-01-000000.png".len());
        let unnamed = download_name(None, path, now);
        assert!(unnamed.starts_with("signal-") && unnamed.ends_with(".png"), "{unnamed}");

        std::fs::write(dir.path().join("cat.png"), b"").unwrap();
        std::fs::write(dir.path().join("cat (1).png"), b"").unwrap();
        assert_eq!(unique_path(dir.path(), "cat.png"), dir.path().join("cat (2).png"));
        assert_eq!(unique_path(dir.path(), "dog.png"), dir.path().join("dog.png"));
    }

    #[test]
    fn names_cant_hide_their_extension() {
        assert_eq!(sanitize("invoice\u{202E}fdp.command"), "invoicefdp.command");
        assert_eq!(sanitize("a\u{2067}b\u{2069}.txt"), "ab.txt");
        // No dot left leading behind a space.
        assert_eq!(sanitize(". .command"), "command");
        assert_eq!(sanitize(". .."), "");
        assert_eq!(sanitize(" . . notes.txt "), "notes.txt");
        // Right-to-left text itself stays.
        assert_eq!(sanitize("שלום.txt"), "שלום.txt");
    }

    #[test]
    fn copies_stay_in_their_folder_and_overwrite_nothing() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("saved");
        std::fs::create_dir(&dir).unwrap();
        let source = root.path().join("source");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(dir.join("a.txt"), b"old").unwrap();
        let saved = save_copy(&source, &dir, "a.txt").unwrap();
        assert_eq!(saved, dir.join("a (1).txt"));
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"old");
        let saved = save_copy(&source, &dir, "../escaped").unwrap();
        assert_eq!(saved, dir.join("escaped"));
        assert!(!root.path().join("escaped").exists());
        assert_eq!(save_copy(&source, &dir, "/../..").unwrap(), dir.join("file"));
    }
}
