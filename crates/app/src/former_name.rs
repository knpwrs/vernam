//! The app was called Signal GPUI, then Ziggy, before it was Vernam (see
//! `signal_profile::former_name`). What's the GUI's own here: telling the
//! user, in an alert, when a former name's data can't move yet.

use std::path::Path;

use anyhow::{Result, bail};
pub use signal_profile::former_name::*;

/// Moves the newest former data directory there is to `data_dir` (see
/// `signal_profile::former_name::move_data`), with an alert when the app
/// runs under that name: moving its databases from under it would split
/// the data.
pub fn move_data(data_dir: &Path) -> Result<Moved> {
    let moved = signal_profile::former_name::move_data(data_dir)?;
    if let Moved::StillRunning(former) = moved {
        let name = former.name;
        alert(
            &format!("Quit {name} to open Vernam"),
            &format!(
                "{name} is now Vernam. Vernam moves your chats over the first time it opens, \
                 which it can't do while {name} is running. Quit {name}, then open Vernam again."
            ),
        );
        bail!("{name} is still running; quit it before opening Vernam");
    }
    Ok(moved)
}

#[cfg(target_os = "macos")]
pub fn alert(message: &str, detail: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSApplication};
    use objc2_foundation::NSString;

    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    // In front, as nothing else of ours is open yet. (`activate` needs
    // macOS 14; the app runs on 13.)
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.runModal();
}

#[cfg(not(target_os = "macos"))]
pub fn alert(message: &str, detail: &str) {
    eprintln!("{message}: {detail}");
}
