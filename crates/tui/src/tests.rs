//! The app on the demo backend, drawn to a test terminal: what the user
//! would see, without a terminal. Pictures and video are half blocks here.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event as TermEvent, KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Msg, Screen};
use crate::graphics::Graphics;

struct Demo {
    app: App,
    rx: mpsc::Receiver<Msg>,
    _dir: tempfile::TempDir,
}

impl Demo {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = signal_backend::Config {
            data_dir: dir.path().to_owned(),
            db_key: [7; 32],
            device_name: "test".into(),
            demo: true,
            former_data_dirs: Vec::new(),
            call_lines: Default::default(),
        };
        let (backend, mut events) = signal_backend::Backend::start(config).unwrap();
        let (tx, rx) = mpsc::channel();
        let forward = tx.clone();
        std::thread::spawn(move || {
            while let Some(event) = futures::executor::block_on(events.next()) {
                if forward.send(Msg::Backend(event)).is_err() {
                    return;
                }
            }
        });
        let app = App::new(backend, tx, Graphics::halfblocks());
        let mut demo = Self { app, rx, _dir: dir };
        demo.until("the chats", |app| app.screen == Screen::Main && !app.conversations.is_empty());
        demo
    }

    /// Handles what comes until `done`, as the main loop does, drawing as
    /// it goes (drawing asks for pictures and older messages).
    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let screen = self.draw();
            if done(&self.app) {
                return screen;
            }
            assert!(Instant::now() < deadline, "waited too long for {what}:\n{screen}");
            if let Ok(msg) = self.rx.recv_timeout(Duration::from_millis(50)) {
                self.app.handle(msg);
            }
            while let Ok(msg) = self.rx.try_recv() {
                self.app.handle(msg);
            }
            self.app.tick();
        }
    }

    /// Draws until the screen shows `text`.
    fn until_shown(&mut self, text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let screen = self.draw();
            if screen.contains(text) {
                return screen;
            }
            assert!(Instant::now() < deadline, "never showed {text:?}:\n{screen}");
            if let Ok(msg) = self.rx.recv_timeout(Duration::from_millis(50)) {
                self.app.handle(msg);
            }
            self.app.tick();
        }
    }

    fn draw(&mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &mut self.app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(&mut self, code: KeyCode) {
        self.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))));
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    fn open(&mut self, title: &str) {
        let index = self.app.conversations.iter().position(|c| c.title == title).unwrap_or_else(|| panic!("no chat {title}"));
        self.app.cursor = index;
        self.app.focus = crate::app::Focus::Chats;
        self.key(KeyCode::Enter);
    }
}

#[test]
fn chats_open_with_their_pictures() {
    let mut demo = Demo::start();
    let screen = demo.draw();
    assert!(screen.contains("Maya Chen") && screen.contains("Saturday hikes"), "{screen}");
    demo.open("Note to Self");
    demo.until_shown("Sunset from the trailhead");
    // The demo's photo, decoded on a worker and drawn in half blocks.
    let screen = demo.until_shown("▀");
    assert!(screen.contains("▀"), "{screen}");
}

#[test]
fn messages_send_and_show() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    demo.type_text("Trailhead at 7?");
    demo.key(KeyCode::Enter);
    assert!(demo.app.input.is_empty());
    let screen = demo.until_shown("Trailhead at 7?");
    assert!(screen.contains("You"), "{screen}");
    // A command isn't sent as a message.
    demo.type_text("/nonsense");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("No command /nonsense");
    assert!(!screen.contains("> /nonsense"), "{screen}");
}

#[test]
fn a_video_call_shows_both_cameras() {
    let mut demo = Demo::start();
    demo.open("Maya Chen");
    demo.type_text("/video");
    demo.key(KeyCode::Enter);
    demo.until("the call to connect", |app| {
        app.call.as_ref().is_some_and(|call| call.remote_video && matches!(call.status, signal_backend::CallStatus::Connected { .. }))
    });
    // The demo's test pattern, in half blocks: the call screen's keys and
    // the video both show.
    let screen = demo.until_shown("▀");
    assert!(screen.contains("Hang up") && screen.contains("Maya Chen"), "{screen}");
    assert!(demo.app.video.active());
    // To the chats and back, the call going on.
    demo.key(KeyCode::Esc);
    let screen = demo.until_shown("F2 to show");
    assert!(!screen.contains("Hang up"), "{screen}");
    demo.key(KeyCode::F(2));
    demo.until_shown("Hang up");
    demo.key(KeyCode::Char('h'));
    demo.until("the call to end", |app| app.call.is_none());
    let screen = demo.until_shown("Call ended");
    assert!(!screen.contains("Hang up"), "{screen}");
    assert!(!demo.app.video.active(), "the tiles went with the call screen");
}

#[test]
fn a_view_once_photo_shows_only_what_it_is() {
    let mut demo = Demo::start();
    demo.open("Maya Chen");
    demo.until("Maya's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    // It's two days back: scroll until it shows.
    let deadline = Instant::now() + Duration::from_secs(20);
    let screen = loop {
        let screen = demo.draw();
        if screen.contains("View Once Photo") {
            break screen;
        }
        assert!(Instant::now() < deadline, "never showed the view-once photo:\n{screen}");
        demo.key(KeyCode::PageUp);
        demo.until("a moment", |_| true);
        if let Ok(msg) = demo.rx.recv_timeout(Duration::from_millis(50)) {
            demo.app.handle(msg);
        }
    };
    let chat = demo.app.chat.as_ref().unwrap();
    let message = chat.messages.iter().find(|m| m.view_once.is_some()).unwrap();
    let (_, _, laid) = chat.laid.as_ref().unwrap();
    assert!(!laid.pictures.iter().any(|p| p.message_id == message.id), "its picture is neither drawn nor fetched:\n{screen}");
    assert!(!chat.fetched.iter().any(|(id, _)| *id == message.id));
}

#[test]
fn chats_that_take_no_messages_say_why() {
    let mut demo = Demo::start();
    // Invited, not yet a member: the composer says so, and nothing sends.
    demo.open("Trail cleanup crew 🧹");
    demo.until_shown("You're invited to this group");
    let before = demo.app.chat.as_ref().unwrap().messages.len();
    demo.type_text("hello");
    demo.key(KeyCode::Enter);
    demo.until_shown("You're invited to this group");
    assert_eq!(demo.app.chat.as_ref().unwrap().messages.len(), before);
    // Signal's own chat: no replies, and no calls.
    demo.app.input.take();
    demo.open("Signal");
    demo.type_text("/call");
    demo.key(KeyCode::Enter);
    demo.until_shown("Signal's own chat takes no replies");
    assert!(demo.app.call.is_none());
}

#[test]
fn quitting_in_a_call_hangs_up_first() {
    let mut demo = Demo::start();
    demo.open("Maya Chen");
    demo.type_text("/call");
    demo.key(KeyCode::Enter);
    demo.until("the call", |app| app.call.is_some());
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL))));
    assert!(!demo.app.quit, "not before the hang-up goes");
    demo.until("the call to end, then quit", |app| app.call.is_none() && app.quit);
}

#[test]
fn help_over_a_call_holds_its_video() {
    let mut demo = Demo::start();
    demo.open("Maya Chen");
    demo.type_text("/video");
    demo.key(KeyCode::Enter);
    demo.until_shown("▀");
    assert!(demo.app.video.active());
    demo.key(KeyCode::F(1));
    let screen = demo.draw();
    assert!(!demo.app.video.active(), "no video under the help:\n{screen}");
    demo.key(KeyCode::Esc);
    demo.until_shown("▀");
    assert!(demo.app.video.active());
}

#[test]
fn each_chat_keeps_its_own_draft() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.type_text("for Leo only");
    // To another chat with the keys that work from the composer: the text
    // doesn't follow, so Enter there can't send it.
    let leo = demo.app.cursor;
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))));
    assert_ne!(demo.app.cursor, leo);
    assert!(demo.app.input.is_empty());
    demo.key(KeyCode::Enter);
    // And back: it's there again.
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL))));
    assert_eq!(demo.app.cursor, leo);
    assert_eq!(demo.app.input.text(), "for Leo only");
}

#[test]
fn chats_are_read_only_while_someone_is_there() {
    let mut demo = Demo::start();
    // No word from the terminal yet: recent input counts.
    assert!(demo.app.present());
    demo.app.handle(Msg::Term(TermEvent::FocusLost));
    assert!(!demo.app.present(), "the terminal said it's behind another window");
    demo.key(KeyCode::Down);
    assert!(!demo.app.present(), "what the terminal says wins over input");
    demo.app.handle(Msg::Term(TermEvent::FocusGained));
    assert!(demo.app.present());
}

#[test]
fn unlinking_ends_the_call_on_screen() {
    let mut demo = Demo::start();
    demo.open("Maya Chen");
    demo.type_text("/call");
    demo.key(KeyCode::Enter);
    demo.until("the call", |app| app.call.is_some() && app.call_shown);
    demo.app.handle(Msg::Backend(signal_backend::Event::Unlinked));
    assert!(demo.app.call.is_none() && !demo.app.call_shown);
    let screen = demo.draw();
    assert!(screen.contains("This device was unlinked"), "{screen}");
}

#[test]
fn a_message_removed_while_the_chat_opens_stays_removed() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let chat = demo.app.chat.as_ref().unwrap();
    let (leo, newest) = (chat.id.clone(), chat.messages.last().unwrap().id);
    demo.open("Ana Souza");
    demo.until("Ana's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    // Leo's again, and the removal comes before its first page does.
    demo.open("Leo Martin");
    demo.app.handle(Msg::Backend(signal_backend::Event::MessageRemoved { conversation: leo, message_id: newest }));
    demo.until("the page", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    assert!(!demo.app.chat.as_ref().unwrap().messages.iter().any(|m| m.id == newest), "the older read doesn't bring it back");
}

#[test]
fn a_video_is_judged_by_its_length_and_sent_as_a_file() {
    // A made-up test pattern, two seconds long.
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=320x240:rate=15", "-pix_fmt", "yuv420p"])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|status| status.success()) {
        eprintln!("no ffmpeg: skipped");
        return;
    }
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    demo.type_text(&format!("/attach {}", clip.display()));
    demo.key(KeyCode::Enter);
    demo.until("the video in the chat", |app| {
        app.chat.as_ref().is_some_and(|chat| chat.messages.iter().any(|m| m.attachments.iter().any(|a| a.content_type.starts_with("video/"))))
    });
    assert!(demo.app.notice.is_none(), "{:?}", demo.app.notice);
}

#[test]
fn a_changed_safety_number_is_confirmed_before_sending() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let leo = demo.app.chat.as_ref().unwrap().id.as_direct().unwrap().to_owned();
    // His safety number changed since it was verified.
    demo.app.unverified.insert(leo.clone());
    let sent = |app: &App| app.chat.as_ref().is_some_and(|chat| chat.messages.iter().any(|m| m.body == "still there?"));
    demo.type_text("still there?");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Safety number changed for Leo Martin");
    assert_eq!(demo.app.input.text(), "still there?", "the draft stays:\n{screen}");
    // Again: sent anyway, and he's no longer verified.
    demo.key(KeyCode::Enter);
    demo.until("the message", sent);
    assert!(!demo.app.unverified.contains(&leo));
}

#[test]
fn only_the_same_send_again_goes_past_a_changed_safety_number() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let leo = demo.app.chat.as_ref().unwrap().id.as_direct().unwrap().to_owned();
    demo.app.unverified.insert(leo.clone());
    demo.type_text("first try");
    demo.key(KeyCode::Enter);
    demo.until_shown("Safety number changed for Leo Martin");
    // Something else sent instead is stopped again, not taken as the answer.
    demo.app.input.take();
    demo.type_text("something else");
    demo.key(KeyCode::Enter);
    demo.until_shown("Safety number changed for Leo Martin");
    assert_eq!(demo.app.input.text(), "something else");
    assert!(demo.app.unverified.contains(&leo));
}

#[test]
fn a_command_that_fails_keeps_what_was_typed() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    demo.type_text("/Users/me/notes are here");
    demo.key(KeyCode::Enter);
    demo.until_shown("No command /Users/me/notes");
    assert_eq!(demo.app.input.text(), "/Users/me/notes are here");
    demo.app.input.take();
    demo.type_text("/attach /no/such/file.pdf");
    demo.key(KeyCode::Enter);
    demo.until_shown("Can't read /no/such/file.pdf");
    assert_eq!(demo.app.input.text(), "/attach /no/such/file.pdf");
}

#[test]
fn a_long_message_says_when_only_its_start_is_here() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let chat = demo.app.chat.as_mut().unwrap();
    let newest = chat.messages.iter_mut().rev().find(|m| !m.body.is_empty()).unwrap();
    // Its whole text failed to download.
    newest.long_text = Some(
        serde_json::from_value(serde_json::json!({ "remote": { "cdn": 2, "key": "" }, "size": 4000, "state": "failed" })).unwrap(),
    );
    chat.version += 1;
    demo.until_shown("… Download Full Message (/download)");
}

#[test]
fn a_chat_archived_while_open_is_still_checked_before_sending() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let id = demo.app.chat.as_ref().unwrap().id.clone();
    demo.app.unverified.insert(id.as_direct().unwrap().to_owned());
    // Archived on another device: out of the list, still checked.
    let at = demo.app.conversations.iter().position(|c| c.id == id).unwrap();
    let leo = demo.app.conversations.remove(at);
    demo.app.archived.push(leo);
    assert!(demo.app.cant_send().is_none());
    demo.type_text("hello?");
    demo.key(KeyCode::Enter);
    demo.until_shown("Safety number changed for");
    // Gone altogether: nothing goes.
    demo.app.archived.clear();
    assert_eq!(demo.app.cant_send(), Some("This chat is gone"));
}

#[test]
fn archived_chats_open_from_the_end_of_the_list() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    demo.type_text("/archive");
    demo.key(KeyCode::Enter);
    let archived = |app: &App| app.archived.iter().any(|c| c.title == "Leo Martin") && !app.conversations.iter().any(|c| c.title == "Leo Martin");
    demo.until("Leo archived", archived);
    // The button, at the end of the list, opens the archive.
    demo.app.focus = crate::app::Focus::Chats;
    demo.key(KeyCode::End);
    assert_eq!(demo.app.cursor, demo.app.conversations.len());
    demo.until_shown(&format!("Archived chats ({})", demo.app.archived.len()));
    demo.key(KeyCode::Enter);
    assert!(demo.app.archive_open);
    let screen = demo.until_shown("Archived chats");
    assert!(screen.contains("Leo Martin"), "{screen}");
    // Back to the inbox, the highlight on the button.
    demo.key(KeyCode::Esc);
    assert!(!demo.app.archive_open);
    assert_eq!(demo.app.cursor, demo.app.conversations.len());
    // Unarchived, it's back in the inbox.
    demo.app.focus = crate::app::Focus::Composer;
    demo.type_text("/unarchive");
    demo.key(KeyCode::Enter);
    demo.until("Leo back", |app| app.conversations.iter().any(|c| c.title == "Leo Martin") && !app.archived.iter().any(|c| c.title == "Leo Martin"));
}

#[test]
fn the_archive_keeps_its_highlight_as_it_reorders() {
    let mut demo = Demo::start();
    demo.until("chats", |app| !app.conversations.is_empty());
    // Two chats archived.
    for name in ["Leo Martin", "Ana Souza"] {
        let id = demo.app.conversations.iter().find(|c| c.title == name).unwrap().id.clone();
        demo.app.send(signal_backend::Command::SetChat { conversation: id, change: signal_backend::ChatChange::Archived(true) });
    }
    demo.until("both archived", |app| ["Leo Martin", "Ana Souza"].iter().all(|n| app.archived.iter().any(|c| c.title == *n)));
    demo.app.focus = crate::app::Focus::Chats;
    demo.key(KeyCode::End);
    demo.key(KeyCode::Enter);
    assert!(demo.app.archive_open);
    let on = demo.app.listed()[demo.app.cursor].id.clone();
    // The list read again in another order: the highlight follows its chat.
    let (mut inbox, mut archived) = (demo.app.conversations.clone(), demo.app.archived.clone());
    archived.reverse();
    inbox.reverse();
    let unverified = demo.app.unverified.clone();
    demo.app.handle(Msg::Conversations(Ok((inbox, archived, unverified))));
    assert_eq!(demo.app.listed()[demo.app.cursor].id, on);
}

/// Adds `count` notes to yourself, a minute apart from ten days ago, the
/// tenth holding `word`: a chat longer than a page.
fn add_notes(demo: &Demo, count: i64, word: &str) -> signal_store::ConversationId {
    let chat = demo.app.conversations.iter().find(|c| c.title == "Note to Self").expect("Note to Self").id.clone();
    let db = demo.app.backend().db().clone();
    let start = chrono::Utc::now().timestamp_millis() - 10 * 24 * 60 * 60 * 1000;
    let (id, word) = (chat.clone(), word.to_owned());
    futures::executor::block_on(demo.app.backend().spawn(async move {
        for n in 0..count {
            let body = if n == 10 { format!("note {n} about the {word}") } else { format!("note {n}") };
            let at = start + n * 60_000;
            let message = signal_store::NewMessage {
                conversation_id: id.clone(),
                sent_at: at,
                received_at: at,
                direction: signal_store::Direction::Outgoing,
                author: None,
                author_name: None,
                body,
                status: signal_store::DeliveryStatus::Sent,
                quote: None,
                attachments: Vec::new(),
                link_preview: None,
                expires_in: 0,
            };
            db.insert_message(&message).await.unwrap();
        }
    }));
    chat
}

#[test]
fn slash_in_the_chats_searches_chats_and_messages() {
    let mut demo = Demo::start();
    demo.key(KeyCode::Char('/'));
    demo.type_text("maya");
    let screen = demo.until_shown("Chats");
    assert!(screen.contains("Maya Chen") && !screen.contains("Saturday hikes"), "{screen}");
    // A new query: messages, the match in its words.
    for _ in 0.."maya".len() {
        demo.key(KeyCode::Backspace);
    }
    demo.type_text("trailhead");
    let screen = demo.until_shown("Messages");
    assert!(screen.contains("Sunset from the trailhead"), "{screen}");
    let ix = {
        let search = demo.app.search.as_ref().unwrap();
        search
            .results(demo.app.listed())
            .iter()
            .position(|found| matches!(found, crate::search::Found::Message(hit) if hit.snippet.contains("Sunset")))
            .expect("the photo's caption")
    };
    for _ in 0..ix {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    let screen = demo.until("the chat at the message", |app| app.chat.as_ref().is_some_and(|chat| chat.highlight.is_some()));
    assert!(screen.contains("Sunset from the trailhead"), "{screen}");
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
    // The results stay until the search ends, as in the app.
    assert!(demo.app.search.is_some());
    demo.key(KeyCode::Esc);
    demo.key(KeyCode::Esc);
    assert!(demo.app.search.is_none());
    let screen = demo.draw();
    assert!(screen.contains("Saturday hikes"), "{screen}");
}

#[test]
fn a_message_found_far_back_opens_there_and_scrolls_on_to_the_newest() {
    let mut demo = Demo::start();
    let chat = add_notes(&demo, 150, "zephyr");
    demo.key(KeyCode::Char('/'));
    demo.type_text("zephyr");
    demo.until("the message found", |app| app.search.as_ref().is_some_and(|search| !search.hits.is_empty()));
    demo.key(KeyCode::Enter);
    let screen = demo.until("the chat at the message", |app| app.chat.as_ref().is_some_and(|chat| chat.highlight.is_some()));
    assert!(screen.contains("note 10 about the zephyr"), "{screen}");
    let open = demo.app.chat.as_ref().unwrap();
    assert_eq!(open.id, chat);
    assert!(!open.at_end, "only the messages around it");
    // Down to the newest, a page at a time.
    for _ in 0..100 {
        if demo.app.chat.as_ref().unwrap().at_end && demo.app.chat.as_ref().unwrap().scroll == 0 {
            break;
        }
        demo.key(KeyCode::PageDown);
        // Drawn, which asks for a newer page, then what it asks done.
        demo.draw();
        demo.app.tick();
        demo.until("a page", |app| app.chat.as_ref().is_some_and(|chat| !chat.loading_newer));
    }
    let open = demo.app.chat.as_ref().unwrap();
    assert!(open.at_end, "never reached the newest");
    let newest = futures::executor::block_on({
        let db = demo.app.backend().db().clone();
        let id = chat.clone();
        demo.app.backend().spawn(async move { db.messages(&id, None, 1).await.unwrap() })
    });
    assert_eq!(open.messages.last().map(|m| m.id), newest.last().map(|m| m.id));
    // Every one of them, in order, once.
    let ids: Vec<i64> = open.messages.iter().map(|m| m.id).collect();
    let mut unique = ids.clone();
    unique.dedup();
    assert_eq!(ids.len(), unique.len());
    assert!(open.messages.windows(2).all(|w| (w[0].sent_at, w[0].id) < (w[1].sent_at, w[1].id)));
    assert!(open.messages.iter().filter(|m| m.body.starts_with("note ")).count() >= 140);
}

#[test]
fn sending_from_a_message_found_goes_back_to_the_newest() {
    let mut demo = Demo::start();
    add_notes(&demo, 150, "zephyr");
    demo.key(KeyCode::Char('/'));
    demo.type_text("zephyr");
    demo.until("the message found", |app| app.search.as_ref().is_some_and(|search| !search.hits.is_empty()));
    demo.key(KeyCode::Enter);
    demo.until("the chat at the message", |app| app.chat.as_ref().is_some_and(|chat| chat.highlight.is_some()));
    demo.type_text("back to now");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("back to now");
    let open = demo.app.chat.as_ref().unwrap();
    assert!(open.at_end && open.scroll == 0, "{screen}");
    // The newest page, not the one around the message found.
    assert!(!open.messages.iter().any(|m| m.body.contains("zephyr")), "{screen}");
}

#[test]
fn a_contact_found_without_a_chat_gets_one() {
    let mut demo = Demo::start();
    demo.key(KeyCode::Char('/'));
    demo.type_text("dana");
    let screen = demo.until_shown("Contacts");
    assert!(screen.contains("Dana Brooks") && screen.contains("+14155550177"), "{screen}");
    assert!(!demo.app.conversations.iter().any(|c| c.title == "Dana Brooks"));
    demo.key(KeyCode::Enter);
    // As in the app, starting a chat ends the search.
    assert!(demo.app.search.is_none());
    demo.until("the new chat", |app| app.open_conversation().is_some_and(|c| c.title == "Dana Brooks"));
    demo.until_shown("No messages yet");
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
}

#[test]
fn the_history_transfer_holds_the_app_until_it_ends() {
    use signal_backend::{Event, HistoryProgress};
    let mut demo = Demo::start();
    let history = |demo: &mut Demo, progress| demo.app.handle(Msg::Backend(Event::History(progress)));
    let chat = demo.app.conversations[0].title.clone();
    assert!(demo.draw().contains(&chat));

    history(&mut demo, HistoryProgress::Downloading { done: 512 * 1024, total: Some(2 * 1024 * 1024) });
    let screen = demo.draw();
    assert!(screen.contains("Syncing messages"), "{screen}");
    assert!(screen.contains("Downloading 512 KB of 2.0 MB (25%)…"), "{screen}");
    assert!(screen.contains("Press s to continue without your messages."), "{screen}");
    assert!(!screen.contains(&chat), "the chats are hidden: {screen}");
    // Keys don't reach the chats meanwhile.
    demo.key(KeyCode::Char('/'));
    assert!(demo.app.search.is_none());

    // Mid-import it can't be skipped: that would leave a partial history.
    history(&mut demo, HistoryProgress::Importing { done: 1, total: 4 });
    let screen = demo.draw();
    assert!(screen.contains("Finalizing message transfer…"), "{screen}");
    assert!(!screen.contains("Press s"), "{screen}");
    demo.key(KeyCode::Char('s'));
    demo.until("nothing to happen", |_| true);
    assert!(demo.app.syncing_history().is_some());

    history(&mut demo, HistoryProgress::Done { chats: 2, messages: 40 });
    let screen = demo.until_shown("Synced 40 messages from your phone");
    assert!(screen.contains(&chat), "back to the chats: {screen}");

    // Skipped while waiting on the phone: the demo answers as the backend does.
    history(&mut demo, HistoryProgress::Waiting);
    assert!(demo.draw().contains("Waiting for your phone to send your messages…"));
    demo.key(KeyCode::Char('s'));
    demo.until("the skip", |app| app.syncing_history().is_none());

    history(&mut demo, HistoryProgress::Waiting);
    history(&mut demo, HistoryProgress::Failed("the phone went away".into()));
    demo.until_shown("Couldn't transfer your messages from your phone: the phone went away");
}

#[test]
fn the_catch_up_holds_the_app_until_the_queue_is_read() {
    use signal_backend::{ConnectionState, Event};
    let mut demo = Demo::start();
    let chat = demo.app.conversations[0].title.clone();
    // Started again, as after opening: connecting, with messages queued.
    demo.app.handle(Msg::Backend(Event::Ready { phone: None, aci: "me".into() }));
    demo.app.handle(Msg::Backend(Event::Connection(ConnectionState::Syncing)));
    let screen = demo.draw();
    assert!(screen.contains("Loading messages…"), "{screen}");
    assert!(!screen.contains(&chat), "the chats are hidden: {screen}");
    demo.key(KeyCode::Char('/'));
    assert!(demo.app.search.is_none(), "keys don't reach the chats");

    let now = chrono::Utc::now().timestamp_millis();
    const DAY: i64 = 24 * 60 * 60 * 1000;
    demo.app.handle(Msg::Backend(Event::CatchingUp { first: now - 3 * DAY, latest: now - 2 * DAY }));
    let screen = demo.draw();
    assert!(screen.contains("Loading messages from 2 days ago…"), "{screen}");
    assert!(screen.contains("━"), "a bar: {screen}");

    demo.app.handle(Msg::Backend(Event::Connection(ConnectionState::Online)));
    assert!(demo.app.catching_up.is_none());
    assert!(demo.draw().contains(&chat));
}

#[test]
fn the_catch_up_says_how_far_back_it_is() {
    use chrono::TimeZone as _;
    let now = chrono::Local.with_ymd_and_hms(2026, 10, 14, 15, 0, 0).unwrap();
    let at = |d: u32, h: u32| chrono::Local.with_ymd_and_hms(2026, 10, d, h, 0, 0).unwrap().timestamp_millis();
    assert_eq!(crate::ui::loading_message(at(14, 9), now), "Loading messages from today…");
    assert_eq!(crate::ui::loading_message(at(13, 23), now), "Loading messages from yesterday…");
    assert_eq!(crate::ui::loading_message(at(12, 20), now), "Loading messages from 2 days ago…");
    assert_eq!(crate::ui::loading_message(at(4, 12), now), "Loading messages from 10 days ago…");
}

#[test]
fn the_composer_suggests_commands_emoji_and_members() {
    let mut demo = Demo::start();
    demo.open("Saturday hikes 🥾");
    demo.until("the members' names", |app| app.chat.as_ref().is_some_and(|chat| !chat.names.is_empty()));
    demo.app.focus = crate::app::Focus::Composer;

    // Commands: Tab picks.
    demo.type_text("/ca");
    assert!(demo.draw().contains("/call  Voice call"));
    demo.key(KeyCode::Tab);
    assert_eq!(demo.app.input.text(), "/call ");
    assert!(demo.app.typeahead.is_none());
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));

    // Emoji: Enter picks rather than sends.
    demo.type_text("great :thumbsu");
    assert!(demo.draw().contains(":+1:") || demo.draw().contains(":thumbsup:"));
    demo.key(KeyCode::Enter);
    assert!(demo.app.input.text().starts_with("great 👍"), "{}", demo.app.input.text());

    // Esc puts them away till the text changes.
    demo.type_text(" :smil");
    assert!(demo.app.typeahead.is_some());
    demo.key(KeyCode::Esc);
    assert!(demo.app.typeahead.is_none());
    assert_eq!(demo.app.focus, crate::app::Focus::Composer, "Esc closed the suggestions only");
    demo.type_text("e");
    assert!(demo.app.typeahead.is_some());
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));

    // A member, sent as a mention.
    demo.type_text("thanks @");
    let typeahead = demo.app.typeahead.clone().expect("the members");
    let crate::complete::Item::Person { aci, name } = typeahead.items[0].clone() else { panic!("{typeahead:?}") };
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.input.text(), format!("thanks @{name} "));
    demo.type_text("!");
    demo.key(KeyCode::Enter);
    let sent = |app: &App| app.chat.as_ref().and_then(|chat| chat.messages.iter().find(|m| m.body.starts_with("thanks ")).cloned());
    demo.until("the message", |app| sent(app).is_some());
    let message = sent(&demo.app).unwrap();
    assert_eq!(message.mentions.iter().map(|m| m.aci.clone()).collect::<Vec<_>>(), [aci]);
}

#[test]
fn a_poll_is_sent_voted_in_and_ended() {
    let mut demo = Demo::start();
    demo.open("Saturday hikes 🥾");
    demo.app.focus = crate::app::Focus::Composer;
    demo.type_text("/poll");
    demo.key(KeyCode::Enter);
    assert!(demo.app.poll_form.is_some());
    let screen = demo.draw();
    assert!(screen.contains("New poll") && screen.contains("Ask a question") && screen.contains("Option 2"), "{screen}");

    // Send says what's missing.
    for _ in 0..4 {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    assert!(demo.draw().contains("Poll question is required"));

    demo.key(KeyCode::Tab);
    demo.type_text("Next book?");
    demo.key(KeyCode::Enter);
    demo.type_text("Dune");
    demo.key(KeyCode::Enter);
    demo.type_text("Emma");
    demo.key(KeyCode::Enter);
    // A third option appeared after the last was filled; past it, turn
    // off multiple votes, then Send.
    demo.key(KeyCode::Enter);
    demo.key(KeyCode::Char(' '));
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    assert!(demo.app.poll_form.is_none(), "sent");
    let screen = demo.until_shown("Next book?");
    assert!(screen.contains("Poll · Select one"), "{screen}");
    assert!(screen.contains("1. ○ Dune") && screen.contains("2. ○ Emma"), "{screen}");

    // One choice only, then a vote.
    demo.type_text("/vote 1 2");
    demo.key(KeyCode::Enter);
    assert!(demo.draw().contains("This poll takes one choice"));
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));
    demo.type_text("/vote 2");
    demo.key(KeyCode::Enter);
    demo.until_shown("2. ◉ Emma");

    demo.type_text("/endpoll");
    demo.key(KeyCode::Enter);
    demo.until_shown("Poll · Final results");
}
