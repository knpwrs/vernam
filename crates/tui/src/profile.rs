//! Whose data the terminal app opens: its own device's (the default),
//! one of the Vernam app's accounts (`--shared`), or a directory given on
//! the command line.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use signal_backend::Config;
use signal_profile::keys::{self, KeyItem, KeyStore};
use signal_profile::{former_name, lock, registry};

use crate::args::Args;

/// The Keychain service of the terminal app's own database key: never one
/// of the app's (`vernam`), so neither can take the other's.
const KEYCHAIN_SERVICE: &str = "vernam-tui";

/// What's been opened, ready for the backend.
pub struct Opened {
    pub config: Config,
    /// Where the terminal app writes its logs: never the app's own `logs`,
    /// whose pruning would count the terminal app's files with its own
    /// (it keeps every file whose name starts `vernam`).
    pub log_dir: PathBuf,
    /// Saying where the data is, for the log.
    pub description: String,
    key_item: KeyItem,
    loaded: keys::Loaded,
    moved_from: bool,
}

impl Opened {
    /// The key opened the data (the backend started): it's kept as the
    /// app's (see `keys::keep`), after which where moved-in data came from
    /// is done with. If keeping it fails, the next start tries again.
    pub fn key_opened(&self) {
        match keys::keep(&self.config.data_dir, &self.key_item, &self.loaded) {
            Ok(()) if self.moved_from => former_name::key_settled(&self.config.data_dir),
            Ok(()) => {}
            Err(error) => tracing::warn!(%error, "couldn't keep the database key"),
        }
    }
}

/// The terminal app's own data directory (`io.github.knpwrs.Vernam-TUI`),
/// apart from the app's (`io.github.knpwrs.Vernam`).
fn own_root() -> Result<PathBuf> {
    directories::ProjectDirs::from("io.github", "knpwrs", "Vernam TUI")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .context("no home directory")
}

/// The Vernam app's data directory.
fn app_root() -> Result<PathBuf> {
    directories::ProjectDirs::from("io.github", "knpwrs", "Vernam")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .context("no home directory")
}

/// The name the phone's "Linked devices" list shows.
fn device_name() -> String {
    format!("{} (terminal)", signal_profile::computer_name().as_deref().unwrap_or("Vernam"))
}

/// Opens the profile `args` ask for: its directory locked for this
/// process, and its database key loaded (or made, for a new one).
pub fn open(args: &Args) -> Result<Opened> {
    let own = own_root()?;
    // Beside the data, for a directory given: for the app's, in a folder
    // of their own within its `logs`.
    let log_dir = match (&args.data_dir, &args.app_dir) {
        (Some(dir), _) => dir.join("logs"),
        (None, Some(app_dir)) if args.shared => app_dir.join("logs").join("terminal"),
        _ => own.join("logs"),
    };
    let (data_dir, key_item, key_store, legacy_root, description) = if args.shared {
        // As the app keeps keys: in files with `SIGNAL_GPUI_DATA_DIR`, else
        // in the Keychain.
        let (root, key_store) = match &args.app_dir {
            Some(dir) => (dir.clone(), KeyStore::File),
            None => (app_root()?, KeyStore::System),
        };
        let (dir, entry) = shared_account(&root, args.account.as_deref(), key_store)?;
        let legacy_root = entry.legacy.then(|| root.clone());
        let description = format!("the Vernam app's account {} in {}", entry.id, dir.display());
        (dir, entry.key_item(), key_store, legacy_root, description)
    } else if let Some(dir) = &args.data_dir {
        // The app would move this one's databases into an account of its own.
        if registry::is_app_dir(dir) {
            bail!("{} is the Vernam app's data directory: open its account with --shared", dir.display());
        }
        // Databases with no mark: the app's, from before it had accounts
        // (a profile of the terminal app's own is marked when it's made).
        let unmarked = !dir.join(registry::TERMINAL_PROFILE).exists();
        if unmarked && ["app.db", "signal.db"].iter().any(|db| dir.join(db).exists()) {
            bail!("{} holds the Vernam app's data: open it in the app first, then here with --shared", dir.display());
        }
        // A profile of its own, its key in a file there, never touching
        // the Keychain.
        (dir.clone(), KeyItem::of_service(KEYCHAIN_SERVICE), KeyStore::File, None, dir.display().to_string())
    } else {
        (own.clone(), KeyItem::of_service(KEYCHAIN_SERVICE), KeyStore::System, None, own.display().to_string())
    };
    std::fs::create_dir_all(&data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    lock::lock_dir(&data_dir)?;
    // Data that moved in under a former name and hasn't had its key since
    // (the app's first account only).
    let moved_from = legacy_root.as_ref().filter(|_| key_store == KeyStore::System).and_then(|_| former_name::moved_from(&data_dir));
    let loaded = keys::load_or_create(&data_dir, &key_item, key_store, moved_from)?;
    // Its own profile says so, so the app, pointed here, leaves it alone:
    // once its key has opened, so a directory refused above stays unmarked.
    if !args.shared {
        let mark = data_dir.join(registry::TERMINAL_PROFILE);
        if !mark.exists() {
            std::fs::write(&mark, "Vernam's terminal app keeps this profile.\n").with_context(|| format!("writing {}", mark.display()))?;
        }
    }
    // As the app does for its first account: the paths stored under a
    // former name, or at the top of its data directory, name this one.
    let mut former_data_dirs = Vec::new();
    if let Some(root) = legacy_root {
        if key_store == KeyStore::System {
            former_data_dirs = former_name::former_data_dirs();
        }
        former_data_dirs.push(root);
    }
    Ok(Opened {
        config: Config {
            data_dir,
            db_key: loaded.key,
            device_name: device_name(),
            demo: args.demo,
            former_data_dirs,
            call_lines: Default::default(),
        },
        log_dir,
        description,
        key_item,
        loaded,
        moved_from: moved_from.is_some(),
    })
}

/// One of the app's accounts in `root`: by its place in the switcher
/// (from 1) or its id, else the one shown last. Returns its directory and
/// its entry.
fn shared_account(root: &Path, which: Option<&str>, key_store: KeyStore) -> Result<(PathBuf, registry::Entry)> {
    // Its databases are open in the app while it runs. (A build of the app
    // from before the lock wouldn't see ours.) Only for its usual
    // directory, as the app checks: the running app may have another.
    if key_store == KeyStore::System && signal_profile::other_process_running("vernam") {
        bail!("the Vernam app is running: quit it to open its account here");
    }
    let registry = registry::load(root)?;
    // The app moves its first account into a directory of its own when it
    // opens; that's for it to do.
    if registry::move_pending(root, &registry) {
        bail!("open the Vernam app once first: it has data in {} to move into place", root.display());
    }
    let entry = pick(&registry, which)?;
    if !entry.linked {
        bail!("that account of the app's isn't linked yet: link it in the app first");
    }
    Ok((entry.dir(root), entry.clone()))
}

/// The account `which` names in `registry`.
fn pick<'a>(registry: &'a registry::Registry, which: Option<&str>) -> Result<&'a registry::Entry> {
    if registry.accounts.is_empty() {
        bail!("the Vernam app has no accounts yet");
    }
    let found = match which {
        Some(which) => match which.parse::<usize>() {
            Ok(n) if (1..=registry.accounts.len()).contains(&n) => registry.accounts.get(n - 1),
            _ => registry.accounts.iter().find(|entry| entry.id == which),
        },
        None => registry
            .active
            .as_deref()
            .and_then(|id| registry.accounts.iter().find(|entry| entry.id == id))
            .or(registry.accounts.first()),
    };
    found.with_context(|| {
        let ids: Vec<String> = registry.accounts.iter().enumerate().map(|(n, entry)| format!("{} ({})", n + 1, entry.id)).collect();
        format!("no account {:?}: the app has {}", which.unwrap_or_default(), ids.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use registry::{Entry, Registry};

    fn entry(id: &str) -> Entry {
        Entry { id: id.into(), legacy: false, linked: true }
    }

    #[test]
    fn accounts_by_place_or_id_else_the_one_shown_last() {
        let registry = Registry { accounts: vec![entry("aa"), entry("bb"), entry("cc")], active: Some("bb".into()) };
        assert_eq!(pick(&registry, None).unwrap().id, "bb");
        assert_eq!(pick(&registry, Some("1")).unwrap().id, "aa");
        assert_eq!(pick(&registry, Some("cc")).unwrap().id, "cc");
        assert!(pick(&registry, Some("4")).is_err());
        assert!(pick(&registry, Some("dd")).is_err());
        let gone = Registry { accounts: vec![entry("aa")], active: Some("zz".into()) };
        assert_eq!(pick(&gone, None).unwrap().id, "aa");
        assert!(pick(&Registry::default(), None).is_err());
    }

    #[test]
    fn a_directory_of_its_own_keeps_its_key_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let args = Args { data_dir: Some(dir.path().join("profile")), ..Args::default() };
        let opened = open(&args).unwrap();
        assert_eq!(opened.config.data_dir, dir.path().join("profile"));
        assert!(dir.path().join("profile/db.key").exists());
        assert!(dir.path().join("profile").join(registry::TERMINAL_PROFILE).exists(), "marked as the terminal app's");
        assert_eq!(opened.log_dir, dir.path().join("profile/logs"));
        assert!(opened.config.former_data_dirs.is_empty());
        // The same key next time (this process holds the lock already).
        assert_eq!(open(&args).unwrap().config.db_key, opened.config.db_key);
    }

    #[test]
    fn the_apps_scratch_directory_opens_shared_and_only_shared() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(&root).unwrap();
        let registry = Registry { accounts: vec![entry("aa"), entry("bb")], active: Some("aa".into()) };
        registry::save(&root, &registry).unwrap();
        // Not as a profile of the terminal app's own: the app would move
        // its databases into an account.
        let own = Args { data_dir: Some(root.clone()), ..Args::default() };
        assert!(open(&own).is_err());
        // Nor the app's data from before it had accounts, which isn't marked
        // as the terminal app's for having been tried.
        let old = dir.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("app.db"), "").unwrap();
        assert!(open(&Args { data_dir: Some(old.clone()), ..Args::default() }).is_err());
        assert!(!old.join(registry::TERMINAL_PROFILE).exists());
        let shared = Args { shared: true, app_dir: Some(root.clone()), account: Some("2".into()), ..Args::default() };
        let opened = open(&shared).unwrap();
        assert_eq!(opened.config.data_dir, root.join("accounts/bb"));
        assert!(root.join("accounts/bb/db.key").exists(), "a file key, as the app keeps with the variable");
        assert_eq!(opened.log_dir, root.join("logs/terminal"));
    }
}
