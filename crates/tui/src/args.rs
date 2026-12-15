//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage: vernam-tui [options]

Vernam in a terminal. By default it's a device of its own, linked
separately from the Vernam app, with its data in
~/Library/Application Support/io.github.knpwrs.Vernam-TUI.

Options:
  --shared             Use one of the Vernam app's accounts (its data and its
                       linked device) instead. The app must be closed. With
                       $SIGNAL_GPUI_DATA_DIR, the app's accounts there.
  --account <n|id>     With --shared: which account, by its place in the app's
                       account switcher (1, 2, ...) or its id. Default: the
                       one the app showed last.
  --data-dir <dir>     Keep this device's data in <dir>, with its database key
                       in a file there rather than the Keychain.
  --demo               Sample data, never connecting to Signal. Needs
                       --data-dir, or --shared with $SIGNAL_GPUI_DATA_DIR.
                       Also $SIGNAL_GPUI_DEMO.
  --graphics <kind>    How to draw pictures and video: kitty, sixel, iterm2
                       or halfblocks. Default: what the terminal answers to.
  -h, --help           Show this.

$SIGNAL_GPUI_DATA_DIR is the app's data directory, as the app reads it:
it goes only with --shared.
";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    pub shared: bool,
    pub account: Option<String>,
    pub data_dir: Option<PathBuf>,
    /// The app's data directory, from `$SIGNAL_GPUI_DATA_DIR` (with
    /// `--shared`; else its usual one).
    pub app_dir: Option<PathBuf>,
    pub demo: bool,
    pub graphics: Option<Graphics>,
    pub help: bool,
}

/// A graphics protocol asked for with `--graphics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Graphics {
    Kitty,
    Sixel,
    Iterm2,
    Halfblocks,
}

/// Parses the arguments after the program's name. `env` reads an
/// environment variable (`std::env::var_os`, or a test's).
pub fn parse(args: impl IntoIterator<Item = OsString>, env: impl Fn(&str) -> Option<OsString>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.into_string().map_err(|arg| format!("not an option: {}", arg.to_string_lossy()))?;
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--shared" => parsed.shared = true,
            "--account" => parsed.account = Some(value("--account")?.to_string_lossy().into_owned()),
            "--data-dir" => parsed.data_dir = Some(PathBuf::from(value("--data-dir")?)),
            "--demo" => parsed.demo = true,
            "--graphics" => {
                parsed.graphics = Some(match value("--graphics")?.to_string_lossy().as_ref() {
                    "kitty" => Graphics::Kitty,
                    "sixel" => Graphics::Sixel,
                    "iterm2" => Graphics::Iterm2,
                    "halfblocks" => Graphics::Halfblocks,
                    other => return Err(format!("--graphics: not one of kitty, sixel, iterm2, halfblocks: {other}")),
                })
            }
            "-h" | "--help" => parsed.help = true,
            other => return Err(format!("unknown option: {other}")),
        }
    }
    // The app keeps its accounts in `accounts/<id>/` under this, and moves
    // databases it finds at its top into an account: read as a profile of
    // the terminal app's own, the two would take each other's files.
    parsed.app_dir = env("SIGNAL_GPUI_DATA_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    // Absolute, as the backend stores attachments' paths under it: a
    // relative one (`mise run tui-demo` gives one) would name other files
    // from another directory.
    for dir in [&mut parsed.data_dir, &mut parsed.app_dir].into_iter().flatten() {
        *dir = std::path::absolute(&*dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    parsed.demo |= env("SIGNAL_GPUI_DEMO").is_some();
    if parsed.account.is_some() && !parsed.shared {
        return Err("--account goes with --shared".into());
    }
    if parsed.shared && parsed.data_dir.is_some() {
        return Err("--shared uses the app's data directory: it can't go with --data-dir".into());
    }
    // Not ignored: that would open a real profile for someone who meant a
    // scratch one.
    if parsed.app_dir.is_some() && !parsed.shared && parsed.data_dir.is_none() {
        return Err("$SIGNAL_GPUI_DATA_DIR is the app's data directory: add --shared to open its account, or give the terminal app's own with --data-dir".into());
    }
    // The demo seeds its data into whatever profile it opens: never a real one.
    let scratch = if parsed.shared { parsed.app_dir.is_some() } else { parsed.data_dir.is_some() };
    if parsed.demo && !scratch {
        return Err("--demo needs --data-dir, or --shared with $SIGNAL_GPUI_DATA_DIR: it writes sample data into the profile it opens".into());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(args: &[&str], env: &[(&str, &str)]) -> Result<Args, String> {
        let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        parse(args.iter().map(OsString::from), |name| env.iter().find(|(k, _)| k == name).map(|(_, v)| OsString::from(v)))
    }

    #[test]
    fn its_own_device_by_default() {
        assert_eq!(parse_with(&[], &[]).unwrap(), Args::default());
    }

    #[test]
    fn shared_takes_an_account() {
        let args = parse_with(&["--shared", "--account", "2"], &[]).unwrap();
        assert!(args.shared);
        assert_eq!(args.account.as_deref(), Some("2"));
        assert!(parse_with(&["--account", "2"], &[]).is_err(), "only with --shared");
        assert!(parse_with(&["--shared", "--data-dir", "/tmp/x"], &[]).is_err());
        // The app's own data directory, as the app reads the variable.
        let args = parse_with(&["--shared"], &[("SIGNAL_GPUI_DATA_DIR", "/tmp/x")]).unwrap();
        assert_eq!(args.app_dir, Some(PathBuf::from("/tmp/x")));
        assert_eq!(args.data_dir, None);
    }

    #[test]
    fn the_apps_directory_is_never_the_terminal_apps() {
        // Not a profile of the terminal app's own, and not silently ignored.
        assert!(parse_with(&[], &[("SIGNAL_GPUI_DATA_DIR", "/tmp/x")]).is_err());
        let args = parse_with(&["--data-dir", "/tmp/a"], &[("SIGNAL_GPUI_DATA_DIR", "/tmp/x")]).unwrap();
        assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/a")));
    }

    #[test]
    fn the_demo_never_opens_a_real_profile() {
        assert!(parse_with(&["--demo"], &[]).is_err());
        assert!(parse_with(&[], &[("SIGNAL_GPUI_DEMO", "1")]).is_err());
        assert!(parse_with(&["--demo", "--shared"], &[]).is_err(), "the app's real accounts");
        assert!(parse_with(&["--demo"], &[("SIGNAL_GPUI_DATA_DIR", "/tmp/demo")]).is_err());
        let args = parse_with(&["--demo", "--data-dir", "/tmp/demo"], &[]).unwrap();
        assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/demo")));
        let args = parse_with(&["--shared"], &[("SIGNAL_GPUI_DEMO", "1"), ("SIGNAL_GPUI_DATA_DIR", "/tmp/b")]).unwrap();
        assert!(args.demo && args.shared);
    }

    #[test]
    fn directories_are_absolute() {
        let args = parse_with(&["--data-dir", "target/tui-demo"], &[]).unwrap();
        let dir = args.data_dir.unwrap();
        assert!(dir.is_absolute() && dir.ends_with("target/tui-demo"), "{}", dir.display());
    }

    #[test]
    fn graphics_and_mistakes() {
        assert_eq!(parse_with(&["--graphics", "halfblocks"], &[]).unwrap().graphics, Some(Graphics::Halfblocks));
        assert!(parse_with(&["--graphics", "ascii"], &[]).is_err());
        assert!(parse_with(&["--graphics"], &[]).is_err());
        assert!(parse_with(&["--bogus"], &[]).is_err());
    }
}
