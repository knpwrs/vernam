//! Several Signal accounts in one app, which Signal Desktop doesn't do.
//! Each account is linked as its own device and has its own data directory
//! (`accounts/<id>/` in the app's), database key and backend, all running
//! at once; `accounts.json` lists them in the switcher's order. The window
//! shows one at a time. What's the app's rather than an account's stays at
//! the top of the data directory: the logs and the window's size and place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use futures::channel::oneshot;
use futures::future::Shared;
use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::{App, AppContext as _, Context, Entity, Global};
use signal_backend::{Backend, CallLines, Config};
// The list of accounts is shared with the terminal app, which can open one.
pub use signal_profile::registry::{Entry, Registry, add, adopt_layout, delete, remove, save, sweep};

use crate::former_name::{self, Former};
use crate::keys::{self, KeyItem, KeyStore};
use crate::state::{AppEvent, AppState};

/// How long removing an account waits for its backend to stop.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// How long removing an account waits for its call to end.
const HANG_UP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What starting an account's backend needs from the app.
#[derive(Clone)]
pub struct Launch {
    /// The app's data directory.
    pub root: PathBuf,
    pub key_store: KeyStore,
    pub device_name: String,
    pub demo: bool,
    pub call_lines: CallLines,
}

/// Opens an account's databases and starts its backend. For the legacy
/// account, `moved_from` is the former name whose data just moved in (its
/// key opens it), and the paths stored under the top of the data directory
/// and the former names' directories are rewritten to name its own.
pub fn start(
    launch: &Launch,
    entry: &Entry,
    moved_from: Option<&'static Former>,
) -> Result<(Backend, futures::channel::mpsc::UnboundedReceiver<signal_backend::Event>)> {
    let data_dir = entry.dir(&launch.root);
    std::fs::create_dir_all(&data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    // Not while the terminal app has it open (`vernam-tui --shared`).
    signal_profile::lock::lock_dir(&data_dir)?;
    let item = entry.key_item();
    // Data that moved in under a former name and hasn't had its key since.
    let moved_from = moved_from.or_else(|| (entry.legacy && launch.key_store == KeyStore::System).then(|| former_name::moved_from(&data_dir)).flatten());
    let loaded = keys::load_or_create(&data_dir, &item, launch.key_store, moved_from)?;
    tracing::info!("data directory: {}", data_dir.display());
    let mut former_data_dirs = Vec::new();
    if entry.legacy {
        // The paths stored under a former name name its directory, even
        // once the data has moved.
        if launch.key_store == KeyStore::System {
            former_data_dirs = former_name::former_data_dirs();
        }
        former_data_dirs.push(launch.root.clone());
    }
    let started = Backend::start(Config {
        data_dir: data_dir.clone(),
        db_key: loaded.key,
        device_name: launch.device_name.clone(),
        demo: launch.demo,
        former_data_dirs,
        call_lines: launch.call_lines.clone(),
    })?;
    // The key opened the data: kept as Vernam's, after which where moved-in
    // data came from is done with. If keeping it fails, the next launch
    // tries again in the same order.
    match keys::keep(&data_dir, &item, &loaded) {
        Ok(()) => former_name::key_settled(&data_dir),
        Err(error) => tracing::warn!(%error, "couldn't keep the database key"),
    }
    Ok(started)
}

/// One of the app's accounts, running.
pub struct Account {
    pub entry: Entry,
    pub state: Entity<AppState>,
    /// Its events and changes, while it's in the app.
    _subscriptions: Vec<gpui_kit::Subscription>,
}

/// The app's accounts and which one the window shows.
pub struct Accounts {
    launch: Launch,
    registry: Registry,
    pub list: Vec<Account>,
    /// Which of `list` the window shows.
    pub active: usize,
    notifier: Option<Rc<crate::notifications::Notifier>>,
    /// Each account's unread count, which the Dock's badge adds up.
    badges: Rc<RefCell<HashMap<String, usize>>>,
    /// The accounts' backends, for what's not on the UI thread.
    running: Running,
    /// What the switcher shows of each account, to redraw only when it changes.
    summaries: HashMap<String, Summary>,
    /// Why accounts couldn't be opened, for the window to say once it's open.
    pub startup_errors: Vec<String>,
    /// Resolves once the window is up (`window_is_up` drops the sender).
    /// The backends' events and what's done in notifications wait for it:
    /// the views act on what they're told as it happens, so anything
    /// before they exist (gpui opens windows asynchronously) would be lost.
    window_up: Shared<oneshot::Receiver<()>>,
    until_window_up: Option<oneshot::Sender<()>>,
}

/// What the window shows of an account it doesn't: its name, photo and
/// unread count in the switcher, and whether a call of its is on top.
#[derive(Clone, PartialEq)]
struct Summary {
    name: String,
    photo: Option<PathBuf>,
    unread: u32,
    call: bool,
    linked: bool,
}

impl Summary {
    fn of(state: &AppState) -> Self {
        Self {
            name: crate::views::nav::account_name(state),
            photo: state.own_profile.as_ref().and_then(|profile| profile.photo.clone()),
            unread: state.unread_chats_badge(),
            call: state.call.is_some() || state.lobby.is_some(),
            linked: state.account.is_some(),
        }
    }
}

/// The accounts' backends (a stopped one ignores what it's sent).
pub type Running = std::sync::Arc<std::sync::Mutex<Vec<Backend>>>;

/// The accounts, once the app is running.
struct AccountsGlobal(Entity<Accounts>);

impl Global for AccountsGlobal {}

/// The app's accounts, once they're running.
pub fn get(cx: &App) -> Option<Entity<Accounts>> {
    cx.try_global::<AccountsGlobal>().map(|global| global.0.clone())
}

/// The account the window shows.
pub fn active_state(cx: &App) -> Option<Entity<AppState>> {
    let accounts = get(cx)?;
    let accounts = accounts.read(cx);
    accounts.list.get(accounts.active).map(|account| account.state.clone())
}

/// The app's data directory (where the logs are), once running.
pub fn app_dir(cx: &App) -> Option<PathBuf> {
    get(cx).map(|accounts| accounts.read(cx).launch.root.clone())
}

impl Accounts {
    /// Starts the backends of the accounts in `registry` (and, when there
    /// are none, of a new one to link) and makes the result the app's. An
    /// account that can't be opened is skipped, unless none can.
    pub fn start(launch: Launch, mut registry: Registry, moved_from: Option<&'static Former>, cx: &mut App) -> Result<Entity<Accounts>> {
        // Removals cut short last time, finished before anything runs.
        for id in sweep(&launch.root, &registry) {
            keys::forget(&KeyItem::account(&id), launch.key_store);
        }
        if registry.accounts.is_empty() {
            let entry = add(&launch.root, &mut registry)?;
            registry.active = Some(entry.id);
            save(&launch.root, &registry)?;
        }
        let (until_window_up, window_up) = oneshot::channel();
        let entity = cx.new(|cx| {
            let mut this = Accounts {
                launch,
                registry: registry.clone(),
                list: Vec::new(),
                active: 0,
                notifier: None,
                badges: Rc::default(),
                running: Running::default(),
                summaries: HashMap::new(),
                startup_errors: Vec::new(),
                window_up: window_up.shared(),
                until_window_up: Some(until_window_up),
            };
            this.start_notifications(cx);
            this
        });
        let mut failures = Vec::new();
        for entry in &registry.accounts {
            let moved = if entry.legacy { moved_from } else { None };
            let result = entity.update(cx, |this, cx| this.open(entry.clone(), moved, cx));
            if let Err(error) = result {
                tracing::error!("couldn't open account {}: {error:#}", entry.id);
                failures.push(error);
            }
        }
        if entity.read(cx).list.is_empty() {
            return Err(failures.pop().unwrap_or_else(|| anyhow::anyhow!("no account to open")));
        }
        entity.update(cx, |this, cx| {
            this.startup_errors = failures.iter().map(|error| format!("Couldn't open an account: {error:#}")).collect();
            let active = this.registry.active.clone();
            match this.list.iter().position(|account| Some(&account.entry.id) == active.as_ref()) {
                Some(index) => this.activate(index, cx),
                // The one shown last didn't open: it stays the one to show
                // once it does.
                None => this.show(0, false, cx),
            }
        });
        cx.set_global(AccountsGlobal(entity.clone()));
        Ok(entity)
    }

    /// Lets in the backends' events and what's done in notifications, now
    /// that the window is there to act on them.
    pub fn window_is_up(&mut self) {
        self.until_window_up = None;
    }

    /// The app's accounts as `backends` (made up, from 0), the first shown.
    #[cfg(test)]
    pub(crate) fn for_test(
        root: PathBuf,
        backends: Vec<(Backend, futures::channel::mpsc::UnboundedReceiver<signal_backend::Event>)>,
        cx: &mut App,
    ) -> Entity<Accounts> {
        let entity = Self::for_test_before_window(root, backends, cx);
        entity.update(cx, |this, _| this.window_is_up());
        entity
    }

    /// `for_test`, until `window_is_up` as while the window is opening.
    #[cfg(test)]
    pub(crate) fn for_test_before_window(
        root: PathBuf,
        backends: Vec<(Backend, futures::channel::mpsc::UnboundedReceiver<signal_backend::Event>)>,
        cx: &mut App,
    ) -> Entity<Accounts> {
        let launch = Launch { root, key_store: KeyStore::File, device_name: "test".into(), demo: true, call_lines: CallLines::default() };
        let (until_window_up, window_up) = oneshot::channel();
        let entity = cx.new(|_| Accounts {
            launch,
            registry: Registry::default(),
            list: Vec::new(),
            active: 0,
            notifier: None,
            badges: Rc::default(),
            running: Running::default(),
            summaries: HashMap::new(),
            startup_errors: Vec::new(),
            window_up: window_up.shared(),
            until_window_up: Some(until_window_up),
        });
        entity.update(cx, |this, cx| {
            for (i, (backend, events)) in backends.into_iter().enumerate() {
                let state = crate::state::new_state(backend, cx);
                this.attach(Entry { id: i.to_string(), legacy: false, linked: true }, state, events, cx);
            }
            this.activate(0, cx);
        });
        cx.set_global(AccountsGlobal(entity.clone()));
        entity
    }

    /// Starts an account's backend and its state, with backend events
    /// pumped into it.
    fn open(&mut self, entry: Entry, moved_from: Option<&'static Former>, cx: &mut Context<Self>) -> Result<()> {
        let (backend, events) = start(&self.launch, &entry, moved_from)?;
        let state = crate::state::new_state(backend, cx);
        self.attach(entry, state, events, cx);
        Ok(())
    }

    /// Takes `state` in as the account `entry`.
    fn attach(
        &mut self,
        entry: Entry,
        state: Entity<AppState>,
        mut events: futures::channel::mpsc::UnboundedReceiver<signal_backend::Event>,
        cx: &mut Context<Self>,
    ) {
        if let Some(notifier) = &self.notifier {
            let notifier = crate::notifications::AccountNotifier::new(notifier.clone(), entry.id.clone(), self.badges.clone());
            state.update(cx, |state, _| state.notifier = Some(Rc::new(notifier)));
        }
        self.running.lock().unwrap_or_else(|e| e.into_inner()).push(state.read(cx).backend.clone());
        let pump_state = state.clone();
        let window_up = self.window_up.clone();
        cx.spawn(async move |_, cx| {
            let _ = window_up.await;
            while let Some(event) = events.next().await {
                pump_state.update(cx, |state, cx| state.handle(event, cx));
            }
        })
        .detach();
        let id = entry.id.clone();
        let unlinked = cx.subscribe(&state, move |this, _, event: &AppEvent, cx| {
            if matches!(event, AppEvent::Unlinked) {
                this.unlinked(&id, cx);
            }
        });
        // The switcher shows each account's name, photo and unread count,
        // and the window a hidden account's call.
        let id = entry.id.clone();
        let summary = cx.observe(&state, move |this, state, cx| {
            let summary = Summary::of(state.read(cx));
            if this.summaries.get(&id) == Some(&summary) {
                return;
            }
            // Linked once: from now on, never cancelled.
            if summary.linked {
                this.mark_linked(&id);
            }
            this.summaries.insert(id.clone(), summary);
            cx.notify();
        });
        self.list.push(Account { entry, state, _subscriptions: vec![unlinked, summary] });
    }

    /// One notification center for the app: what's done in a notification
    /// goes to its account.
    fn start_notifications(&mut self, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        self.notifier = crate::notifications::Notifier::start(tx).map(Rc::new);
        if self.notifier.is_none() {
            return;
        }
        let window_up = self.window_up.clone();
        cx.spawn(async move |this, cx| {
            let _ = window_up.await;
            while let Some(action) = rx.next().await {
                let routed = this.update(cx, |this, cx| {
                    let (account, action) = crate::notifications::route(action);
                    // Before there were several, notifications had no account.
                    let index = match account {
                        Some(id) => this.list.iter().position(|a| a.entry.id == id),
                        None => this.list.iter().position(|a| a.entry.legacy).or(Some(0)),
                    };
                    let Some(index) = index.filter(|&i| i < this.list.len()) else { return };
                    if matches!(action, crate::notifications::NotificationAction::Open(_)) {
                        this.activate(index, cx);
                    }
                    let state = this.list[index].state.clone();
                    state.update(cx, |state, cx| state.on_notification(action, cx));
                });
                if routed.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Notes (once) that the account `id` has been linked.
    fn mark_linked(&mut self, id: &str) {
        let Some(entry) = self.registry.accounts.iter_mut().find(|entry| entry.id == id && !entry.linked) else { return };
        entry.linked = true;
        if let Some(account) = self.list.iter_mut().find(|account| account.entry.id == id) {
            account.entry.linked = true;
        }
        if let Err(error) = save(&self.launch.root, &self.registry) {
            tracing::warn!("couldn't save the accounts: {error:#}");
        }
    }

    /// Shows the account at `index` in the window.
    pub fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        self.show(index, true, cx);
    }

    /// Shows the account at `index`, and with `keep`, keeps it as the one
    /// to show next time.
    fn show(&mut self, index: usize, keep: bool, cx: &mut Context<Self>) {
        if index >= self.list.len() {
            return;
        }
        self.active = index;
        for (i, account) in self.list.iter().enumerate() {
            account.state.update(cx, |state, cx| state.set_shown(i == index, cx));
        }
        let id = self.list[index].entry.id.clone();
        if keep && self.registry.active.as_ref() != Some(&id) {
            self.registry.active = Some(id);
            if let Err(error) = save(&self.launch.root, &self.registry) {
                tracing::warn!("couldn't save the accounts: {error:#}");
            }
        }
        cx.notify();
    }

    /// Adds an account and shows it, to be linked.
    pub fn add_account(&mut self, cx: &mut Context<Self>) {
        let result = add(&self.launch.root, &mut self.registry).and_then(|entry| {
            let opened = self.open(entry.clone(), None, cx);
            if opened.is_err() {
                let _ = remove(&self.launch.root, &mut self.registry, &entry.id);
                let _ = delete(&self.launch.root, &entry);
                // (Its key may have been made before the backend failed.)
                keys::forget(&entry.key_item(), self.launch.key_store);
            }
            opened
        });
        match result {
            Ok(()) => self.activate(self.list.len() - 1, cx),
            Err(error) => {
                tracing::error!("couldn't add an account: {error:#}");
                if let Some(account) = self.list.get(self.active) {
                    account.state.update(cx, |_, cx| cx.emit(AppEvent::Error(format!("Couldn't add an account: {error:#}").into())));
                }
            }
        }
    }

    /// Whether the account at `index` can be removed without unlinking it:
    /// it's never been linked (see [`Entry::linked`]), and isn't the only one.
    pub fn can_cancel(&self, index: usize, cx: &App) -> bool {
        self.list.len() > 1
            && self.list.get(index).is_some_and(|account| {
                !account.entry.legacy && !account.entry.linked && account.state.read(cx).account.is_none()
            })
    }

    /// Takes an account off the app: its backend stops, and its data and
    /// key are deleted. Never the last one.
    pub fn remove_account(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.list.iter().position(|account| account.entry.id == id) else { return };
        if self.list.len() < 2 {
            return;
        }
        let account = self.list.remove(index);
        let in_call = account.state.update(cx, |state, _| {
            state.forget_notifications();
            // Nothing more of it on screen or in the Dock's badge.
            state.notifier = None;
            let in_call = state.call.is_some();
            if in_call {
                state.hang_up();
            }
            in_call
        });
        self.badges.borrow_mut().remove(id);
        self.summaries.remove(id);
        let data_dir = account.entry.dir(&self.launch.root);
        self.running.lock().unwrap_or_else(|e| e.into_inner()).retain(|backend| backend.data_dir() != data_dir);
        if let Err(error) = remove(&self.launch.root, &mut self.registry, id) {
            tracing::warn!("couldn't take the account off the list: {error:#}");
        }
        let active = if self.active > index || self.active >= self.list.len() { self.active.saturating_sub(1) } else { self.active };
        self.activate(active, cx);
        // A call is given a moment to end (Stop would cancel the hang-up
        // with the rest of the backend's work), then the backend stops,
        // and only then do its files go: nothing of it writes there after.
        let (root, key_store, state) = (self.launch.root.clone(), self.launch.key_store, account.state);
        let entry = account.entry;
        cx.spawn(async move |_, cx| {
            let mut waited = std::time::Duration::ZERO;
            while in_call && waited < HANG_UP_WAIT && cx.update(|cx| state.read(cx).call.is_some()) {
                cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                waited += std::time::Duration::from_millis(50);
            }
            let backend = cx.update(|cx| state.read(cx).backend.clone());
            let id = entry.id.clone();
            cx.background_spawn(async move {
                // (Off the UI thread: it may be connecting still.)
                if !backend.stop(STOP_WAIT) {
                    // Still using them: its files stay, unlisted.
                    return tracing::warn!("account {id}'s backend didn't stop; left its data in {}", entry.dir(&root).display());
                }
                if let Err(error) = delete(&root, &entry) {
                    tracing::warn!("couldn't delete the account's data: {error:#}");
                }
                keys::forget(&entry.key_item(), key_store);
                tracing::info!("removed account {id}");
            })
            .await;
        })
        .detach();
    }

    /// An account was unlinked (from its settings or the phone) and its
    /// data wiped: with others in the app, it goes; alone, it's linked again.
    fn unlinked(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.list.len() > 1 {
            self.remove_account(id, cx);
        }
    }

    /// Ends every account's call and closes every database, as the app quits.
    pub fn shut_down(&self, cx: &App) {
        for account in &self.list {
            let state = account.state.read(cx);
            // A call still up (the Dock's Quit doesn't ask) is hung up.
            if state.call.is_some() {
                state.send(signal_backend::Command::HangUp);
            }
            state.backend.shutdown();
        }
    }

    pub fn running(&self) -> Running {
        self.running.clone()
    }

    /// The account in a call (or ringing), if any: one at a time.
    pub fn in_call(&self, cx: &App) -> Option<usize> {
        self.list.iter().position(|account| account.state.read(cx).call.is_some())
    }
}
