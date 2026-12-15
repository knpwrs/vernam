//! The GUI's accounts, as `accounts.json` in its data directory lists
//! them. Each is linked as its own device and has its own data directory
//! (`accounts/<id>/`) and database key. The app runs them all at once (see
//! the app's `accounts`); the terminal app opens one of them with
//! `--shared`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::keys::KeyItem;

/// Where the accounts' directories are, in the app's.
const ACCOUNTS_DIR: &str = "accounts";
/// The list of accounts, in the app's data directory.
const REGISTRY: &str = "accounts.json";
/// The app's own files at the top of its data directory; anything else
/// there, alongside a database, is the one account's, from before there
/// were several.
const APP_FILES: &[&str] = &["logs", "window.json", "window.json.partial", ACCOUNTS_DIR, REGISTRY, ".DS_Store", crate::lock::LOCK_FILE];
/// The one account's databases, which move last (each after its `-wal`
/// and `-shm`): while either is at the top, the move isn't done.
const DATABASES: &[&str] = &["app.db", "signal.db"];

/// In the terminal app's own profiles: databases at the top there are
/// its device's, never an account of the app's from before there were
/// several.
pub const TERMINAL_PROFILE: &str = "terminal-profile";

/// Whether `dir` is the app's data directory (it has the app's account
/// list or accounts' directories).
pub fn is_app_dir(dir: &Path) -> bool {
    dir.join(REGISTRY).exists() || dir.join(ACCOUNTS_DIR).is_dir()
}

/// The accounts, as `accounts.json` keeps them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    /// In the switcher's order.
    pub accounts: Vec<Entry>,
    /// The one shown when the app last ran.
    #[serde(default)]
    pub active: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Random, made here: an account is listed before it's linked, so
    /// before there's an ACI.
    pub id: String,
    /// The account the app had before there were several: its key is in
    /// the Keychain item that was the app's (or a former name's), and its
    /// files' stored paths name the top of the data directory.
    #[serde(default)]
    pub legacy: bool,
    /// It's been linked: only one that never was can be cancelled from its
    /// link screen (one linked before shows that screen when its
    /// registration doesn't load, which is no reason to delete it).
    #[serde(default)]
    pub linked: bool,
}

impl Entry {
    fn new() -> Self {
        use rand::RngCore as _;
        let mut bytes = [0u8; 8];
        rand::rng().fill_bytes(&mut bytes);
        Self { id: hex::encode(bytes), legacy: false, linked: false }
    }

    /// The account's data directory.
    pub fn dir(&self, root: &Path) -> PathBuf {
        root.join(ACCOUNTS_DIR).join(&self.id)
    }

    pub fn key_item(&self) -> KeyItem {
        if self.legacy { KeyItem::legacy() } else { KeyItem::account(&self.id) }
    }
}

/// The accounts in `root`, the app's data directory (none yet without an
/// `accounts.json`). One that can't be read stops the launch rather than
/// being written over.
pub fn load(root: &Path) -> Result<Registry> {
    let path = root.join(REGISTRY);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let registry: Registry = serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
            // An id names a directory that removing the account deletes:
            // only the kind made here.
            if let Some(entry) = registry.accounts.iter().find(|e| e.id.is_empty() || e.id.len() > 32 || !e.id.bytes().all(|b| b.is_ascii_hexdigit())) {
                anyhow::bail!("{} lists an account id that isn't one: {:?}", path.display(), entry.id);
            }
            Ok(registry)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Writes the list all at once (a new file, renamed over the old).
pub fn save(root: &Path, registry: &Registry) -> Result<()> {
    let path = root.join(REGISTRY);
    let partial = root.join(format!("{REGISTRY}.partial"));
    std::fs::write(&partial, serde_json::to_vec_pretty(registry)?).with_context(|| format!("writing {}", partial.display()))?;
    std::fs::rename(&partial, &path).with_context(|| format!("writing {}", path.display()))
}

/// The accounts in `root`, after moving the one account's files from the
/// top of it (where the app kept them before there were several) into its
/// own directory. The account is listed before anything moves, each file
/// or directory moves in one rename, and the databases go last, so a
/// launch cut short finishes the move next time. `running`: whether the
/// app is open elsewhere with these databases, when the move is refused.
pub fn adopt_layout(root: &Path, running: impl FnOnce() -> bool) -> Result<Registry> {
    // Databases at the top are also how the terminal app keeps a profile
    // of its own (`--data-dir`): one that has it open holds its lock, and
    // its files stay put. Taken every time and held from here on, so the
    // terminal app can't start one here while the app runs either.
    crate::lock::lock_dir(root)?;
    if root.join(TERMINAL_PROFILE).exists() {
        anyhow::bail!("{} is the terminal app's own profile, not the app's data directory", root.display());
    }
    let mut registry = load(root)?;
    if !move_pending(root, &registry) {
        return Ok(registry);
    }
    if running() {
        anyhow::bail!("Vernam is open already with the data in {}", root.display());
    }
    let mut leftovers: Vec<String> = std::fs::read_dir(root)
        .with_context(|| format!("reading {}", root.display()))?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    leftovers.retain(|name| !APP_FILES.contains(&name.as_str()) && !name.starts_with(REGISTRY));
    // The rest, then the journals, then the databases.
    leftovers.sort_by_key(|name| (DATABASES.contains(&name.as_str()), DATABASES.iter().any(|db| name.starts_with(db))));
    let entry = match registry.accounts.iter().find(|entry| entry.legacy) {
        Some(entry) => entry.clone(),
        None => {
            let entry = Entry { legacy: true, linked: true, ..Entry::new() };
            registry.accounts.insert(0, entry.clone());
            registry.active.get_or_insert_with(|| entry.id.clone());
            save(root, &registry)?;
            entry
        }
    };
    let dir = entry.dir(root);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for name in leftovers {
        let (from, to) = (root.join(&name), dir.join(&name));
        // A database's journals move before it, so with the database moved
        // a journal at the top is another's: never put onto the account's.
        let database = DATABASES.iter().find(|db| name.starts_with(*db));
        if to.exists() || database.is_some_and(|db| *db != name && dir.join(db).exists()) {
            tracing::warn!("left {} where it is: the account has one already", from.display());
            continue;
        }
        std::fs::rename(&from, &to).with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
    }
    tracing::info!("moved the account's data into {}", dir.display());
    Ok(registry)
}

/// Whether the one account's files are still at the top of `root`, to
/// move into its own directory ([`adopt_layout`]). A database at the top
/// that the account has already (one a build from before made after the
/// move) is left, and isn't a move to finish.
pub fn move_pending(root: &Path, registry: &Registry) -> bool {
    let moved = registry.accounts.iter().find(|entry| entry.legacy).map(|entry| entry.dir(root));
    DATABASES.iter().any(|name| root.join(name).exists() && moved.as_ref().is_none_or(|dir| !dir.join(name).exists()))
}

/// Lists a new account (not linked yet) and makes its directory.
pub fn add(root: &Path, registry: &mut Registry) -> Result<Entry> {
    let entry = Entry::new();
    std::fs::create_dir_all(entry.dir(root)).with_context(|| format!("creating {}", entry.dir(root).display()))?;
    registry.accounts.push(entry.clone());
    save(root, registry)?;
    Ok(entry)
}

/// Takes an account off the list; its data is deleted with [`delete`]
/// once nothing uses it. (A launch cut short in between leaves a
/// directory nothing lists.)
pub fn remove(root: &Path, registry: &mut Registry, id: &str) -> Result<Option<Entry>> {
    let Some(index) = registry.accounts.iter().position(|entry| entry.id == id) else { return Ok(None) };
    let entry = registry.accounts.remove(index);
    if registry.active.as_deref() == Some(id) {
        registry.active = registry.accounts.first().map(|entry| entry.id.clone());
    }
    save(root, registry)?;
    Ok(Some(entry))
}

/// Deletes a removed account's data.
pub fn delete(root: &Path, entry: &Entry) -> Result<()> {
    let dir = entry.dir(root);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("deleting {}", dir.display())),
    }
}

/// Deletes account directories nothing lists: a removal cut short (the
/// app quit, or the backend didn't stop) leaves one. Returns their ids, for
/// their keys to go too. Only names an account id could have are touched.
pub fn sweep(root: &Path, registry: &Registry) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join(ACCOUNTS_DIR)) else { return Vec::new() };
    let mut swept = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let id_like = !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_hexdigit());
        if !id_like || registry.accounts.iter().any(|account| account.id == name) {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => {
                tracing::info!("deleted the data of removed account {name}");
                swept.push(name);
            }
            Err(error) => tracing::warn!(%error, "couldn't delete the data of removed account {name}"),
        }
    }
    swept
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_terminal_apps_profile_is_never_adopted() {
        // Closed, so nothing holds its lock: the mark keeps it its own.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for name in ["app.db", "signal.db", "db.key", TERMINAL_PROFILE] {
            std::fs::write(root.join(name), name).unwrap();
        }
        assert!(adopt_layout(root, || false).is_err());
        assert!(root.join("app.db").exists() && !root.join(ACCOUNTS_DIR).exists());
    }

    #[test]
    fn databases_in_use_stay_where_they_are() {
        // The terminal app's own profile, open: databases at the top, and
        // its lock held (another open file, as another process's would be).
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for name in ["app.db", "signal.db", "db.key"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let held = std::fs::File::create(root.join(crate::lock::LOCK_FILE)).unwrap();
        held.try_lock().unwrap();
        assert!(adopt_layout(root, || false).is_err());
        for name in ["app.db", "signal.db", "db.key"] {
            assert!(root.join(name).exists(), "{name} stayed");
        }
        assert!(!root.join(ACCOUNTS_DIR).exists());
    }

    #[test]
    fn the_one_accounts_files_move_into_its_directory_once() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for name in ["logs", "attachments"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        for name in ["app.db", "signal.db", "db.key", "window.json", "moved-from"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let registry = adopt_layout(root, || false).unwrap();
        let [entry] = &registry.accounts[..] else { panic!("{registry:?}") };
        assert!(entry.legacy && entry.linked, "never cancelled from the link screen");
        assert_eq!(registry.active.as_deref(), Some(entry.id.as_str()));
        assert_eq!(entry.key_item(), KeyItem::legacy());
        let dir = entry.dir(root);
        for name in ["app.db", "signal.db", "db.key", "moved-from", "attachments"] {
            assert!(dir.join(name).exists(), "{name} moved");
            assert!(!root.join(name).exists(), "{name} gone from the top");
        }
        // The app's own stay, the lock it took among them.
        assert!(root.join("logs").is_dir() && root.join("window.json").exists());
        assert!(root.join(crate::lock::LOCK_FILE).exists() && !dir.join(crate::lock::LOCK_FILE).exists());
        assert!(!dir.join("logs").exists());
        // Again: nothing to do, the same account.
        assert_eq!(adopt_layout(root, || false).unwrap(), registry);
        assert_eq!(load(root).unwrap(), registry);
    }

    #[test]
    fn a_move_cut_short_finishes_into_the_same_account() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let entry = Entry { id: "0a1b".into(), legacy: true, linked: true };
        let registry = Registry { accounts: vec![entry.clone()], active: Some("0a1b".into()) };
        save(root, &registry).unwrap();
        std::fs::create_dir_all(entry.dir(root)).unwrap();
        std::fs::write(entry.dir(root).join("app.db"), "moved").unwrap();
        std::fs::write(root.join("signal.db"), "not yet").unwrap();
        assert_eq!(adopt_layout(root, || false).unwrap(), registry);
        assert_eq!(std::fs::read_to_string(entry.dir(root).join("signal.db")).unwrap(), "not yet");
        assert!(!root.join("signal.db").exists());
    }

    #[test]
    fn nothing_moves_without_a_database_or_while_the_app_is_open() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        // A save of the window's place cut short is the app's, not an account.
        std::fs::write(root.join("window.json.partial"), "{}").unwrap();
        std::fs::write(root.join("notes.txt"), "someone's").unwrap();
        assert!(adopt_layout(root, || panic!("not asked")).unwrap().accounts.is_empty());
        assert!(root.join("notes.txt").exists());
        // With the account's databases there and the app open elsewhere,
        // nothing moves.
        std::fs::write(root.join("app.db"), "app").unwrap();
        assert!(adopt_layout(root, || true).is_err());
        assert!(root.join("app.db").exists());
        assert!(load(root).unwrap().accounts.is_empty());
        let registry = adopt_layout(root, || false).unwrap();
        assert!(registry.accounts[0].dir(root).join("app.db").exists());
        assert!(root.join("window.json.partial").exists());
        // A build from before made new databases at the top after the move:
        // they stay, and there's nothing to move (or to ask about) again.
        std::fs::write(root.join("app.db"), "new").unwrap();
        assert_eq!(adopt_layout(root, || panic!("not asked")).unwrap(), registry);
        // Its journal stays with it even while another move is to finish.
        std::fs::write(root.join("app.db-wal"), "new's").unwrap();
        std::fs::write(root.join("signal.db"), "signal").unwrap();
        adopt_layout(root, || false).unwrap();
        assert!(root.join("app.db-wal").exists() && !registry.accounts[0].dir(root).join("app.db-wal").exists());
        assert!(registry.accounts[0].dir(root).join("signal.db").exists());
        assert_eq!(std::fs::read_to_string(registry.accounts[0].dir(root).join("app.db")).unwrap(), "app");
    }

    #[test]
    fn a_fresh_directory_has_no_accounts_until_one_is_added_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        let mut registry = adopt_layout(root, || false).unwrap();
        assert!(registry.accounts.is_empty());
        let first = add(root, &mut registry).unwrap();
        let second = add(root, &mut registry).unwrap();
        assert!(!first.legacy && first.id != second.id);
        assert_eq!(second.key_item(), KeyItem::account(&second.id));
        assert!(second.dir(root).is_dir());
        registry.active = Some(second.id.clone());
        // Taken off the list, then the app quit before deleting it: the
        // next launch does.
        assert_eq!(remove(root, &mut registry, &second.id).unwrap(), Some(second.clone()));
        std::fs::write(second.dir(root).join("app.db"), "theirs").unwrap();
        std::fs::create_dir_all(root.join(ACCOUNTS_DIR).join("not-an-account")).unwrap();
        assert_eq!(sweep(root, &registry), [second.id.clone()]);
        assert!(!second.dir(root).exists() && first.dir(root).is_dir());
        assert!(root.join(ACCOUNTS_DIR).join("not-an-account").is_dir());
        delete(root, &second).unwrap();
        assert_eq!(registry.accounts, [first.clone()]);
        assert_eq!(registry.active, Some(first.id.clone()), "the next is shown");
        assert_eq!(load(root).unwrap(), registry);
        // A list that can't be read isn't written over.
        // Nor one naming a directory outside `accounts/`.
        std::fs::write(root.join(REGISTRY), r#"{"accounts":[{"id":"../.."}]}"#).unwrap();
        assert!(load(root).is_err());
        std::fs::write(root.join(REGISTRY), "{").unwrap();
        assert!(adopt_layout(root, || false).is_err());
    }
}
