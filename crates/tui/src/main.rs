//! Vernam in a terminal: chats, pictures and video calls, on the same
//! backend as the Vernam app. It's a linked device of its own unless told
//! to open one of the app's accounts (`--shared`).

mod account_ui;
mod actions;
mod app;
mod args;
mod complete;
mod graphics;
mod images;
mod input;
mod link;
mod media_ui;
mod panel;
mod poll;
mod profile;
mod save;
mod search;
mod stories_ui;
mod timeline;
mod ui;
mod video;

#[cfg(test)]
mod tests;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;

use crate::app::{App, Msg};
use crate::graphics::Graphics;

/// How long quitting waits for the backend to finish what it's doing.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How many days of logs are kept.
const LOG_DAYS: usize = 3;

fn main() -> ExitCode {
    let args = match args::parse(std::env::args_os().skip(1), |name| std::env::var_os(name)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("vernam-tui: {error}\n\n{}", args::USAGE);
            return ExitCode::from(2);
        }
    };
    if args.help {
        print!("{}", args::USAGE);
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Not `eprintln!`, which panics if the terminal has gone.
            let _ = writeln!(std::io::stderr(), "vernam-tui: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &args::Args) -> Result<()> {
    // Before the terminal is taken: a Keychain prompt, or why it can't
    // open, shows as it would anywhere.
    let opened = profile::open(args)?;
    let _log_guard = init_logging(&opened.log_dir);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting the terminal app");
    tracing::info!("data directory: {} ({})", opened.config.data_dir.display(), opened.description);
    let (backend, events) = signal_backend::Backend::start(opened.config.clone()).context("starting")?;
    opened.key_opened();

    let graphics = Graphics::detect(args.graphics);
    // A panic in the interface still stops the backend, rather than end
    // the process mid-write (the panic hook has put the terminal back).
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_terminal(backend.clone(), events, graphics)))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the terminal app crashed (the log has where)")));
    if !backend.stop(STOP_WAIT) {
        tracing::warn!("the backend didn't stop in time");
    }
    result
}

/// Logs to daily files in the profile's `logs/`; nothing to stderr, which
/// is the screen.
fn init_logging(dir: &std::path::Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    // There first: the appender prunes old logs as it starts, and says so
    // on stderr when there's no folder to look in.
    let _ = std::fs::create_dir_all(dir);
    let files = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("vernam-tui")
        .filename_suffix("log")
        .max_log_files(LOG_DAYS)
        .build(dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(files);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,presage=info,libsignal_service=warn,sqlx=warn".into());
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(writer))
        .with(filter)
        .init();
    Some(guard)
}

/// Puts the terminal back as it was: modes off, our images gone.
fn restore(graphics: &Graphics, keyboard: bool) {
    let mut out = std::io::stdout();
    if keyboard {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture);
    graphics.delete_all_images();
    // The app's status records go with it (`app::status`): a "new
    // messages" left on the tab would outlast the app that could show them.
    // Only ours: a clear without an id would take every record on the
    // terminal, a program's that started this one included.
    let _ = write!(out, "{}", crate::app::status::quitting());
    // Not `restore`, which prints its error to stderr: with the terminal
    // gone (a closed tab), that print panics, and the backend would be
    // left unstopped.
    let _ = ratatui::try_restore();
    let _ = out.flush();
}

fn run_terminal(
    backend: signal_backend::Backend,
    mut events: futures::channel::mpsc::UnboundedReceiver<signal_backend::Event>,
    graphics: Graphics,
) -> Result<()> {
    // The hook from before ratatui's: ratatui's own restores the terminal
    // for a panic on any thread, which ours below does only for this one.
    let earlier = std::panic::take_hook();
    // An error, not a panic, with no terminal to take (no tty).
    let mut terminal = ratatui::try_init().context("taking the terminal")?;
    // Shift-Enter told apart from Enter, where the terminal can.
    let keyboard = ratatui::crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    let mut out = std::io::stdout();
    let _ = execute!(out, EnableMouseCapture, EnableFocusChange, EnableBracketedPaste);
    if keyboard {
        let _ = execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
    }
    // A crash leaves the terminal usable, and goes in the log. Only this
    // thread's ends the app: a panic elsewhere (a picture's decoder, a
    // backend task) is caught or ends only that thread, and restoring the
    // terminal then would leave the app drawing over the shell.
    let panic_graphics = graphics.clone();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
        // The default hook prints to stderr, which is the screen: only once
        // the terminal is back, so another thread's (logged above) doesn't
        // scribble over the chats.
        if std::thread::current().id() == ui_thread {
            restore(&panic_graphics, keyboard);
            earlier(info);
        }
    }));

    let (tx, rx) = mpsc::channel::<Msg>();
    // The terminal is the app's from here: put back if what follows fails.
    let started = (|| -> Result<()> {
    let input = tx.clone();
    std::thread::Builder::new().name("terminal-input".into()).spawn(move || {
        while let Ok(event) = ratatui::crossterm::event::read() {
            if input.send(Msg::Term(event)).is_err() {
                return;
            }
        }
    })?;
    // A closed tab or a shutdown ends the app as Ctrl-Q does: a call hung
    // up, the backend stopped rather than killed mid-write.
    let signals = tx.clone();
    let mut caught = signal_hook::iterator::Signals::new([signal_hook::consts::SIGHUP, signal_hook::consts::SIGTERM])?;
    std::thread::Builder::new().name("signals".into()).spawn(move || {
        for signal in caught.forever() {
            tracing::info!(signal, "quitting on a signal");
            if signals.send(Msg::Quit).is_err() {
                return;
            }
        }
    })?;
    let backend_events = tx.clone();
    std::thread::Builder::new().name("backend-events".into()).spawn(move || {
        while let Some(event) = futures::executor::block_on(events.next()) {
            if backend_events.send(Msg::Backend(event)).is_err() {
                return;
            }
        }
        let _ = backend_events.send(Msg::BackendGone);
    })?;
    Ok(())
    })();
    if let Err(error) = started {
        restore(&graphics, keyboard);
        return Err(error);
    }

    let mut app = App::new(backend, tx, graphics.clone());
    app.notify.protocol = crate::app::notify::Protocol::detect(|name| std::env::var(name).ok());
    let mut notifications_shown = 0;
    let mut status = crate::app::status::Sent::default();
    // Once drawing fails (the terminal is gone), the app quits without
    // the screen, still hanging up first.
    let mut drawing = true;
    let result = (|| -> Result<()> {
        loop {
            if drawing && let Err(error) = terminal.draw(|frame| ui::draw(frame, &mut app)) {
                tracing::warn!(%error, "the terminal went: quitting");
                drawing = false;
                app.handle(Msg::Quit);
            }
            // Notifications through the terminal (see `app::notify`).
            if drawing && let Some(protocol) = app.notify.protocol {
                for posted in std::mem::take(&mut app.notify.posted) {
                    notifications_shown += 1;
                    let _ = write!(out, "{}", protocol.escape(notifications_shown, &posted.title, &posted.body));
                }
                let _ = out.flush();
            }
            // What the app is doing, for the terminal's tab (`app::status`).
            if drawing {
                let reports = status.update(app.status(), app.messages_status());
                if !reports.is_empty() {
                    let _ = write!(out, "{reports}");
                    let _ = out.flush();
                }
            }
            if drawing && std::mem::take(&mut app.bell) {
                let _ = write!(out, "\x07");
                let _ = out.flush();
            }
            if app.quit {
                return Ok(());
            }
            match rx.recv_timeout(app.next_wake()) {
                Ok(msg) => app.handle(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
            // Everything waiting, before drawing again.
            while let Ok(msg) = rx.try_recv() {
                app.handle(msg);
            }
            app.tick();
        }
    })();
    if drawing {
        restore(&graphics, keyboard);
    } else {
        // Nothing to restore, and dropping it would show the cursor and
        // print the failure to stderr, which panics with no terminal there.
        std::mem::forget(terminal);
    }
    result
}
