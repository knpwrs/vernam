//! Where an account's data is and how its database key is had, shared by
//! the GUI (`vernam`) and the terminal app (`vernam-tui`): the Keychain
//! items, the data directories of the app's former names, the GUI's list
//! of accounts, and the lock that keeps two processes off one account.

pub mod former_name;
pub mod keys;
pub mod lock;
pub mod registry;

/// The Mac's name (System Settings' "Computer Name"), for the device name
/// the phone's "Linked devices" list shows.
pub fn computer_name() -> Option<String> {
    let output = std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok()?;
    let name = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Whether a process named `name` is running, other than this one.
pub fn other_process_running(name: &str) -> bool {
    let Ok(output) = std::process::Command::new("pgrep").args(["-x", name]).output() else { return false };
    let me = std::process::id().to_string();
    String::from_utf8_lossy(&output.stdout).lines().any(|pid| pid.trim() != me)
}
