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
        // And past the catch-up, which holds every key until the demo says
        // it's online: under load that comes after the chats.
        demo.until("the chats", |app| app.screen == Screen::Main && !app.conversations.is_empty() && !app.waiting());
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

/// A file gone from the server that our phone couldn't give us either.
#[test]
fn a_file_the_phone_doesnt_have_says_so() {
    let mut demo = Demo::start();
    demo.app.handle(Msg::Backend(signal_backend::Event::BackfillFailed(signal_backend::BackfillFailure::NotFound)));
    demo.until_shown("Can’t download media. This media is no longer available on your phone");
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
    // The chat list's preview can show the question before the timeline
    // draws the poll, so wait for the poll's own status line.
    let screen = demo.until_shown("Poll · Select one");
    assert!(screen.contains("Next book?"), "{screen}");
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

/// Leo's chat open, with `messages` added after its newest (each a copy of
/// it with `change` made), as if they'd just come.
fn add_to_leo(demo: &mut Demo, changes: Vec<Box<dyn FnOnce(&mut signal_store::Message)>>) {
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    let chat = demo.app.chat.as_mut().unwrap();
    let newest = chat.messages.last().unwrap().clone();
    for (n, change) in changes.into_iter().enumerate() {
        let mut message = newest.clone();
        message.id = 1_000_000 + n as i64;
        // Ten minutes apart: each under a header of its own.
        message.sent_at = newest.sent_at + (n as i64 + 1) * 10 * 60_000;
        message.body.clear();
        message.reactions.clear();
        message.attachments.clear();
        message.quote = None;
        message.link_preview = None;
        change(&mut message);
        chat.messages.push(message);
    }
    chat.version += 1;
}

fn incoming(message: &mut signal_store::Message) {
    message.direction = signal_store::Direction::Incoming;
    message.author = Some("00000000-0000-4000-8000-0000000000f1".into());
    message.author_name = None;
}

fn outgoing(message: &mut signal_store::Message) {
    message.direction = signal_store::Direction::Outgoing;
    message.author = None;
}

/// Each message is striped apart from the next, across the row, ours in a
/// pair of shades of our own.
#[test]
fn messages_take_turns_with_stripes() {
    let mut demo = Demo::start();
    let changes: Vec<Box<dyn FnOnce(&mut signal_store::Message)>> = vec![
        Box::new(|m| {
            incoming(m);
            m.body = "first of theirs".into();
        }),
        Box::new(|m| {
            incoming(m);
            m.body = "second of theirs".into();
        }),
        Box::new(|m| {
            outgoing(m);
            m.body = "first of ours".into();
        }),
        Box::new(|m| {
            outgoing(m);
            m.body = "second of ours".into();
        }),
    ];
    add_to_leo(&mut demo, changes);
    demo.until_shown("second of ours");
    let (_, _, laid) = demo.app.chat.as_ref().unwrap().laid.as_ref().unwrap();
    assert_eq!(laid.backgrounds.len(), laid.rows.len());
    let shade = |n: i64| laid.backgrounds[laid.starts[&(1_000_000 + n)]];
    let (theirs, ours) = ([shade(0), shade(1)], [shade(2), shade(3)]);
    assert_ne!(theirs[0], theirs[1]);
    assert_ne!(ours[0], ours[1]);
    assert!(ours.iter().all(|s| s.is_some() && !theirs.contains(s)), "{theirs:?} {ours:?}");
}

#[test]
fn shared_contacts_and_payments_show_what_they_hold() {
    use signal_store::{ContactMethod, ContactMethodKind, MessageContent, PaymentEvent, PostalAddress, SharedContact};
    let mut demo = Demo::start();
    let contact = SharedContact {
        given_name: "Ada".into(),
        family_name: "Lovelace".into(),
        organization: Some("Analytical Engines".into()),
        numbers: vec![ContactMethod { value: "+15550100111".into(), kind: ContactMethodKind::Mobile, label: None }],
        emails: vec![ContactMethod { value: "ada@example.com".into(), kind: ContactMethodKind::Custom, label: Some("Lab".into()) }],
        addresses: vec![PostalAddress {
            kind: signal_store::AddressKind::Work,
            street: Some("1 Engine Way".into()),
            city: Some("London".into()),
            ..Default::default()
        }],
        note: Some("Met at the fair".into()),
        ..Default::default()
    };
    add_to_leo(
        &mut demo,
        vec![
            Box::new(move |m| {
                incoming(m);
                m.content = Some(MessageContent::Contact(Box::new(contact)));
            }),
            Box::new(|m| {
                incoming(m);
                m.content = Some(MessageContent::Payment(PaymentEvent::Notification { note: Some("For the tickets".into()) }));
            }),
            Box::new(|m| {
                incoming(m);
                m.content = Some(MessageContent::Payment(PaymentEvent::ActivationRequest));
            }),
            Box::new(|m| {
                outgoing(m);
                m.content = Some(MessageContent::Payment(PaymentEvent::Activated));
            }),
        ],
    );
    let screen = demo.until_shown("You activated Payments.");
    for shown in [
        "Ada Lovelace",
        "Analytical Engines",
        "Mobile: +15550100111",
        "Lab: ada@example.com",
        "Work: 1 Engine Way, London",
        "Notes: Met at the fair",
        "Leo Martin started a payment to you",
        "Check your primary device for this payment’s status",
        "For the tickets",
        "Leo Martin wants you to activate Payments.",
    ] {
        assert!(screen.contains(shown), "no {shown:?}:\n{screen}");
    }
}

#[test]
fn gift_badges_show_each_state() {
    use signal_store::{GiftBadge, GiftBadgeState, MessageContent};
    let mut demo = Demo::start();
    let gift = |state| {
        let expiration = chrono::Utc::now().timestamp_millis() + 3 * 24 * 60 * 60_000 + 60_000;
        Some(MessageContent::GiftBadge(GiftBadge { level: 100, expiration, state, badge_id: None }))
    };
    let (a, b, c, d) = (gift(GiftBadgeState::Unopened), gift(GiftBadgeState::Redeemed), gift(GiftBadgeState::Unopened), gift(GiftBadgeState::Opened));
    add_to_leo(
        &mut demo,
        vec![
            Box::new(move |m| {
                incoming(m);
                m.content = a;
            }),
            Box::new(move |m| {
                incoming(m);
                m.content = b;
            }),
            Box::new(move |m| {
                outgoing(m);
                m.content = c;
            }),
            Box::new(move |m| {
                outgoing(m);
                m.content = d;
            }),
        ],
    );
    let screen = demo.until_shown("You've made a donation to Signal on behalf of Leo Martin.");
    for shown in [
        "View this message on mobile to open it",
        "Donation  3 days remaining",
        "✓ Redeemed",
        "Tap this message on mobile to view your donation",
    ] {
        assert!(screen.contains(shown), "no {shown:?}:\n{screen}");
    }
}

/// A downloaded file, kept in `dir`, sent with `name`.
fn file_in(dir: &std::path::Path, name: Option<&str>, bytes: &[u8]) -> signal_store::AttachmentMeta {
    let path = dir.join("kept.txt");
    std::fs::write(&path, bytes).unwrap();
    signal_store::AttachmentMeta {
        content_type: "text/plain".into(),
        file_name: name.map(Into::into),
        size: bytes.len() as u64,
        width: None,
        height: None,
        local_path: path.to_str().map(Into::into),
        sticker: false,
        gif: false,
        voice: false,
        remote: None,
        thumbnail_path: None,
        sticker_pack: None,
        transcode: false,
    }
}

fn notice(demo: &Demo) -> String {
    demo.app.notice.as_ref().map(|(text, _)| text.clone()).unwrap_or_default()
}

#[test]
fn save_copies_the_newest_file_into_the_folder_given() {
    let mut demo = Demo::start();
    let scratch = tempfile::tempdir().unwrap();
    let (kept, to, downloads) = (scratch.path().join("kept"), scratch.path().join("to"), scratch.path().join("downloads"));
    for dir in [&kept, &to, &downloads] {
        std::fs::create_dir(dir).unwrap();
    }
    // Never the user's own Downloads in a test.
    demo.app.downloads = downloads.clone();
    let file = file_in(&kept, Some("../../escape\u{7}.txt"), b"hello");
    add_to_leo(
        &mut demo,
        vec![Box::new(move |m| {
            incoming(m);
            m.body = "the notes".into();
            m.attachments = vec![file];
        })],
    );
    demo.until_shown("the notes");
    demo.type_text(&format!("/save {}", to.display()));
    demo.key(KeyCode::Enter);
    demo.until("the file saved", |app| app.notice.as_ref().is_some_and(|(text, _)| text.starts_with("Saved")));
    // Into the folder, whatever its name said.
    assert_eq!(notice(&demo), format!("Saved {}", to.join("escape.txt").display()));
    assert_eq!(std::fs::read(to.join("escape.txt")).unwrap(), b"hello");
    assert!(!scratch.path().join("escape.txt").exists());
    let mut names: Vec<_> = std::fs::read_dir(scratch.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["downloads", "kept", "to"]);

    // Again: alongside it, not over it.
    demo.app.notice = None;
    demo.type_text(&format!("/save {}", to.display()));
    demo.key(KeyCode::Enter);
    demo.until("the file saved again", |app| app.notice.is_some());
    assert_eq!(notice(&demo), format!("Saved {}", to.join("escape (1).txt").display()));
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 2);

    // Without a path, to Downloads; to a file's path, as that name.
    demo.app.notice = None;
    demo.type_text("/save");
    demo.key(KeyCode::Enter);
    demo.until("the file saved to Downloads", |app| app.notice.is_some());
    assert_eq!(notice(&demo), format!("Saved {}", downloads.join("escape.txt").display()));
    demo.app.notice = None;
    demo.type_text(&format!("/save {}", to.join("renamed.txt").display()));
    demo.key(KeyCode::Enter);
    demo.until("the file saved as named", |app| app.notice.is_some());
    assert_eq!(std::fs::read(to.join("renamed.txt")).unwrap(), b"hello");
    // A folder that isn't there.
    demo.type_text(&format!("/save {}", scratch.path().join("nowhere/x.txt").display()));
    demo.key(KeyCode::Enter);
    demo.until_shown("No folder");
    assert!(!scratch.path().join("nowhere").exists());

    // A newer file that isn't downloaded yet: the downloaded one goes.
    let mut waiting = file_in(&kept, Some("later.pdf"), b"");
    waiting.local_path = None;
    add_to_leo(
        &mut demo,
        vec![Box::new(move |m| {
            incoming(m);
            m.body = "later".into();
            m.attachments = vec![waiting];
        })],
    );
    demo.until_shown("later");
    demo.app.input.take();
    demo.app.notice = None;
    demo.type_text("/save");
    demo.key(KeyCode::Enter);
    demo.until("the older file saved", |app| app.notice.is_some());
    assert_eq!(notice(&demo), format!("Saved {}", downloads.join("escape (1).txt").display()));
}

#[test]
fn save_says_why_it_cant() {
    let mut demo = Demo::start();
    demo.open("Leo Martin");
    demo.until("Leo's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    demo.type_text("/save");
    demo.key(KeyCode::Enter);
    demo.until_shown("No file to save in this chat");
    // What was typed stays, to try again.
    assert_eq!(demo.app.input.text(), "/save");
    demo.app.input.take();
    let mut waiting = file_in(tempfile::tempdir().unwrap().path(), Some("report.pdf"), b"");
    waiting.local_path = None;
    add_to_leo(
        &mut demo,
        vec![Box::new(move |m| {
            incoming(m);
            m.attachments = vec![waiting];
        })],
    );
    demo.type_text("/save");
    demo.key(KeyCode::Enter);
    demo.until_shown("Not downloaded yet: /download it first");
}

/// Adds a message of ours to the chat titled `title`, `ago` milliseconds
/// back, with `status`; its id.
fn add_ours(demo: &Demo, title: &str, body: &str, status: signal_store::DeliveryStatus, ago: i64) -> i64 {
    let chat = demo.app.conversations.iter().find(|c| c.title == title).unwrap_or_else(|| panic!("no chat {title}")).id.clone();
    let db = demo.app.backend().db().clone();
    let at = chrono::Utc::now().timestamp_millis() - ago;
    let body = body.to_owned();
    futures::executor::block_on(demo.app.backend().spawn(async move {
        let message = signal_store::NewMessage {
            conversation_id: chat,
            sent_at: at,
            received_at: at,
            direction: signal_store::Direction::Outgoing,
            author: None,
            author_name: None,
            body,
            status,
            quote: None,
            attachments: Vec::new(),
            link_preview: None,
            expires_in: 0,
        };
        db.insert_message(&message).await.unwrap()
    }))
}

impl Demo {
    fn ctrl(&mut self, c: char) {
        self.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))));
    }

    /// Opens a chat and waits for its messages.
    fn open_loaded(&mut self, title: &str) {
        self.open(title);
        self.until("the chat's messages", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    }

    fn selected(&self) -> Option<signal_store::Message> {
        self.app.selected_message().cloned()
    }

    /// A loaded message of the open chat, by its text.
    fn message(&self, body: &str) -> Option<signal_store::Message> {
        self.app.chat.as_ref()?.messages.iter().find(|m| m.body == body).cloned()
    }

    /// Moves the selection, with the arrows, onto the message saying `body`.
    fn select(&mut self, body: &str) {
        if self.app.focus != crate::app::Focus::Timeline {
            self.app.focus = crate::app::Focus::Composer;
            self.key(KeyCode::Up);
        }
        for _ in 0..40 {
            let messages = &self.app.chat.as_ref().unwrap().messages;
            let at = |id: Option<i64>| messages.iter().position(|m| Some(m.id) == id);
            let (Some(now), Some(target)) = (at(self.selected().map(|m| m.id)), messages.iter().position(|m| m.body == body)) else { break };
            if now == target {
                return;
            }
            self.key(if target < now { KeyCode::Up } else { KeyCode::Down });
        }
        panic!("never selected {body:?}");
    }
}

/// Whether the timeline marks the row saying `text` as selected: its
/// margin, right of the chat list, has the mark.
fn marked(screen: &str, text: &str) -> bool {
    screen.lines().any(|line| {
        let Some(at) = line.find(text) else { return false };
        line[..at].char_indices().any(|(ix, c)| c == '▌' && line[..ix].chars().count() > 30)
    })
}

#[test]
fn up_from_the_composer_selects_messages_and_esc_lets_go() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let newest = demo.app.chat.as_ref().unwrap().messages.last().unwrap().clone();
    assert!(!marked(&demo.draw(), "Yep, this morning"));
    demo.key(KeyCode::Up);
    assert_eq!(demo.app.focus, crate::app::Focus::Timeline);
    assert_eq!(demo.selected().map(|m| m.id), Some(newest.id));
    let screen = demo.draw();
    assert!(marked(&screen, "Yep, this morning"), "{screen}");
    assert!(screen.contains("Enter actions"), "{screen}");
    // Up and down, stopping at the newest.
    demo.key(KeyCode::Char('k'));
    assert_eq!(demo.selected().map(|m| m.body), Some("Did you take the recycling out?".into()));
    let screen = demo.draw();
    assert!(marked(&screen, "Did you take the recycling out?") && !marked(&screen, "Yep, this morning"), "{screen}");
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Down);
    assert_eq!(demo.selected().map(|m| m.id), Some(newest.id));
    // Home: the first loaded.
    demo.key(KeyCode::Home);
    let first = demo.app.chat.as_ref().unwrap().messages.first().unwrap().id;
    assert_eq!(demo.selected().map(|m| m.id), Some(first));
    demo.key(KeyCode::End);
    assert_eq!(demo.selected().map(|m| m.id), Some(newest.id));
    // Esc: back to typing, nothing selected.
    demo.key(KeyCode::Esc);
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
    assert!(demo.selected().is_none());
    assert!(!marked(&demo.draw(), "Yep, this morning"));
    // Up with text in the composer moves nothing.
    demo.type_text("hi");
    demo.key(KeyCode::Up);
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
}

#[test]
fn the_selection_scrolls_into_view() {
    let mut demo = Demo::start();
    add_notes(&demo, 80, "zephyr");
    demo.open_loaded("Note to Self");
    demo.app.focus = crate::app::Focus::Composer;
    demo.key(KeyCode::Up);
    for _ in 0..3 {
        demo.key(KeyCode::PageUp);
        demo.draw();
    }
    let selected = demo.selected().unwrap();
    assert!(selected.body.starts_with("note "), "{selected:?}");
    let screen = demo.draw();
    assert!(marked(&screen, &selected.body), "{screen}");
    assert!(demo.app.chat.as_ref().unwrap().scroll > 0);
}

#[test]
fn the_menu_offers_what_applies_to_the_message() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    // Ours, twelve days old: no edit, and no delete for everyone.
    demo.select("Yep, this morning");
    demo.key(KeyCode::Enter);
    let screen = demo.draw();
    for offered in ["Reply", "React", "Forward", "Pin", "Delete"] {
        assert!(screen.contains(offered), "{offered}:\n{screen}");
    }
    assert!(!screen.contains("Edit") && !screen.contains("Retry"), "{screen}");
    // Esc closes it; a key that doesn't apply says so.
    demo.key(KeyCode::Esc);
    assert!(demo.app.overlay.is_none());
    demo.key(KeyCode::Char('c'));
    demo.until_shown("Edit isn't offered for this message");
    assert!(demo.app.composing().is_none());
    // The menu's keys act: r replies.
    demo.key(KeyCode::Char('m'));
    demo.key(KeyCode::Char('r'));
    assert!(matches!(demo.app.composing(), Some(crate::actions::Composing::Reply(_))));
}

#[test]
fn a_reply_quotes_the_selected_message() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Did you take the recycling out?");
    demo.key(KeyCode::Char('r'));
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
    let screen = demo.draw();
    assert!(screen.contains("Reply to Leo Martin: Did you take the recycling out?"), "{screen}");
    // Esc drops the reply, the text staying.
    demo.type_text("and the glass");
    demo.key(KeyCode::Esc);
    assert!(demo.app.composing().is_none());
    assert_eq!(demo.app.input.text(), "and the glass");
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));
    demo.select("Did you take the recycling out?");
    demo.key(KeyCode::Char('r'));
    demo.type_text("and the glass");
    demo.key(KeyCode::Enter);
    demo.until("the reply", |app| {
        app.chat.as_ref().is_some_and(|chat| {
            chat.messages.iter().any(|m| m.body == "and the glass" && m.quote.as_ref().is_some_and(|q| q.text == "Did you take the recycling out?"))
        })
    });
    assert!(demo.app.composing().is_none());
    let screen = demo.draw();
    assert!(screen.contains("▎ Leo Martin: Did you take the recycling out?"), "{screen}");
}

#[test]
fn reacting_twice_with_the_same_emoji_takes_it_back() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Did you take the recycling out?");
    let id = demo.selected().unwrap().id;
    demo.key(KeyCode::Char('e'));
    let screen = demo.draw();
    assert!(screen.contains(" React ") && screen.contains("👍"), "{screen}");
    let thumbs = demo.app.reactions[1].clone();
    demo.key(KeyCode::Char('2'));
    assert!(demo.app.overlay.is_none());
    let ours = |app: &App, id: i64| {
        app.chat.as_ref().and_then(|chat| chat.messages.iter().find(|m| m.id == id)).and_then(|m| m.reactions.iter().find(|r| r.author.is_none()).map(|r| r.emoji.clone()))
    };
    demo.until("our reaction", |app| ours(app, id).as_deref() == Some(thumbs.as_str()));
    // The picker opens on ours; picking it again removes it.
    demo.key(KeyCode::Char('e'));
    assert!(matches!(demo.app.overlay, Some(crate::actions::Overlay::React { cursor: 1, .. })));
    demo.key(KeyCode::Enter);
    demo.until("our reaction gone", |app| ours(app, id).is_none());
}

#[test]
fn our_recent_message_is_edited_in_the_composer() {
    let mut demo = Demo::start();
    let id = add_ours(&demo, "Leo Martin", "Trailhead at 7?", signal_store::DeliveryStatus::Sent, 60_000);
    // "Trailhead" a spoiler, which the edit must keep hidden.
    let db = demo.app.backend().db().clone();
    let spoiler = signal_store::StyleSpan { start: 0, len: 9, style: signal_store::TextStyle::Spoiler };
    futures::executor::block_on(demo.app.backend().spawn(async move { db.set_styles(id, &[spoiler]).await.unwrap() }));
    demo.open_loaded("Leo Martin");
    demo.type_text("half written");
    demo.ctrl('u');
    demo.select("Trailhead at 7?");
    demo.key(KeyCode::Char('c'));
    assert_eq!(demo.app.input.text(), "Trailhead at 7?");
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
    let screen = demo.draw();
    assert!(screen.contains("Edit message: Trailhead at 7?"), "{screen}");
    demo.ctrl('u');
    demo.type_text("Trailhead at 8?");
    demo.key(KeyCode::Enter);
    demo.until("the edit", |app| app.chat.as_ref().is_some_and(|chat| chat.messages.iter().any(|m| m.body == "Trailhead at 8?" && m.edited)));
    assert!(demo.app.composing().is_none() && demo.app.input.is_empty());
    assert!(demo.message("Trailhead at 7?").is_none(), "edited, not sent again");
    assert_eq!(demo.message("Trailhead at 8?").unwrap().styles, vec![spoiler], "the spoiler stays");
    // Esc ends an edit, its text with it.
    demo.select("Trailhead at 8?");
    demo.key(KeyCode::Char('c'));
    demo.key(KeyCode::Esc);
    assert!(demo.app.composing().is_none() && demo.app.input.is_empty());
}

#[test]
fn deleting_asks_for_whom() {
    let mut demo = Demo::start();
    add_ours(&demo, "Leo Martin", "first to go", signal_store::DeliveryStatus::Sent, 120_000);
    add_ours(&demo, "Leo Martin", "second to go", signal_store::DeliveryStatus::Sent, 60_000);
    demo.open_loaded("Leo Martin");
    demo.select("second to go");
    demo.key(KeyCode::Char('d'));
    let screen = demo.draw();
    assert!(screen.contains("Delete selected message?") && screen.contains("Who would you like to delete this message for?"), "{screen}");
    assert!(screen.contains("Delete for me") && screen.contains("Delete for everyone"), "{screen}");
    // For me: gone, and the one before it selected.
    demo.key(KeyCode::Enter);
    demo.until("the message gone", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.iter().any(|m| m.body == "second to go")));
    assert_eq!(demo.selected().map(|m| m.body), Some("first to go".into()));
    // For everyone: deleted where it was.
    demo.key(KeyCode::Char('d'));
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    let id = demo.selected().unwrap().id;
    demo.until("deleted for everyone", |app| app.chat.as_ref().is_some_and(|chat| chat.messages.iter().any(|m| m.id == id && m.deleted)));
    demo.until_shown("This message was deleted.");
    // Twelve days old: for me only.
    demo.select("Yep, this morning");
    demo.key(KeyCode::Char('d'));
    let screen = demo.draw();
    assert!(screen.contains("Delete for me") && !screen.contains("Delete for everyone"), "{screen}");
    demo.key(KeyCode::Esc);
    assert!(demo.app.overlay.is_none());
    // Note to Self: "Delete", from every device.
    demo.open_loaded("Note to Self");
    demo.app.focus = crate::app::Focus::Composer;
    demo.key(KeyCode::Up);
    demo.key(KeyCode::Char('d'));
    let screen = demo.draw();
    assert!(screen.contains("This message will be deleted from all your devices.") && !screen.contains("Delete for"), "{screen}");
}

#[test]
fn forwarding_goes_to_the_chats_picked() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Yep, this morning");
    demo.key(KeyCode::Char('f'));
    let screen = demo.draw();
    assert!(screen.contains("Forward To") && screen.contains("Maya Chen"), "{screen}");
    // Signal's own chat takes nothing.
    assert!(!demo.app.forward_targets().iter().any(|c| c.id.is_signal()));
    // Two picked by name, with Tab; Enter sends to both.
    demo.type_text("ana");
    demo.until_shown("Ana Souza");
    demo.key(KeyCode::Tab);
    demo.ctrl('u');
    demo.type_text("maya");
    demo.key(KeyCode::Tab);
    assert!(demo.draw().contains("Forward To (2 of 5)"));
    demo.key(KeyCode::Enter);
    assert!(demo.app.overlay.is_none());
    for chat in ["Ana Souza", "Maya Chen"] {
        demo.open(chat);
        demo.until(chat, |app| {
            app.open_conversation().is_some_and(|c| c.title == chat)
                && app.chat.as_ref().is_some_and(|c| c.messages.iter().any(|m| m.body == "Yep, this morning" && m.direction == signal_store::Direction::Outgoing))
        });
    }
}

#[test]
fn pins_last_as_long_as_chosen_and_replace_the_oldest() {
    let mut demo = Demo::start();
    for (n, body) in ["pin one", "pin two", "pin three", "pin four"].iter().enumerate() {
        add_ours(&demo, "Leo Martin", body, signal_store::DeliveryStatus::Sent, 600_000 - n as i64 * 60_000);
    }
    demo.open_loaded("Leo Martin");
    demo.select("pin one");
    let one = demo.selected().unwrap().id;
    demo.key(KeyCode::Char('p'));
    let screen = demo.draw();
    assert!(screen.contains("Pin message for...") && screen.contains("24 hours") && screen.contains("Forever"), "{screen}");
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until("the pin", |app| app.chat.as_ref().is_some_and(|chat| chat.pins.contains(&one)));
    demo.until_shown("📌");
    // Pinned, the key unpins.
    demo.key(KeyCode::Char('p'));
    assert!(demo.app.overlay.is_none());
    demo.until("unpinned", |app| app.chat.as_ref().is_some_and(|chat| chat.pins.is_empty()));
    // Three pinned, a fourth asks to replace the oldest.
    for body in ["pin one", "pin two", "pin three"] {
        demo.select(body);
        demo.key(KeyCode::Char('p'));
        demo.key(KeyCode::Char('4'));
        let id = demo.selected().unwrap().id;
        demo.until("the pin", |app| app.chat.as_ref().is_some_and(|chat| chat.pins.contains(&id)));
    }
    demo.select("pin four");
    let four = demo.selected().unwrap().id;
    demo.key(KeyCode::Char('p'));
    demo.key(KeyCode::Enter);
    let screen = demo.draw();
    assert!(screen.contains("Replace oldest pin?") && screen.contains("Pinning this message will replace the oldest one."), "{screen}");
    demo.key(KeyCode::Enter);
    demo.until("the oldest replaced", |app| app.chat.as_ref().is_some_and(|chat| chat.pins.contains(&four) && chat.pins.len() == 3 && !chat.pins.contains(&one)));
}

#[test]
fn a_failed_send_is_retried() {
    let mut demo = Demo::start();
    add_ours(&demo, "Note to Self", "lost in the mail", signal_store::DeliveryStatus::Failed, 60_000);
    demo.open_loaded("Note to Self");
    demo.until_shown("! Not sent");
    demo.select("lost in the mail");
    demo.key(KeyCode::Enter);
    assert!(demo.draw().contains("Retry Send"));
    demo.key(KeyCode::Char('t'));
    demo.until("the send", |app| app.selected_message().is_some_and(|m| m.status != signal_store::DeliveryStatus::Failed));
    // Sent, there's nothing to retry.
    demo.key(KeyCode::Char('t'));
    demo.until_shown("Retrying isn't offered for this message");
}

#[test]
fn a_failed_delete_for_everyone_is_retried() {
    let mut demo = Demo::start();
    let id = add_ours(&demo, "Leo Martin", "take that back", signal_store::DeliveryStatus::Sent, 60_000);
    let db = demo.app.backend().db().clone();
    futures::executor::block_on(demo.app.backend().spawn(async move {
        db.mark_deleted(id).await.unwrap();
        db.set_delete_status(id, signal_store::DeliveryStatus::Failed).await.unwrap();
    }));
    demo.open_loaded("Leo Martin");
    demo.app.focus = crate::app::Focus::Composer;
    demo.key(KeyCode::Up);
    assert_eq!(demo.selected().map(|m| m.id), Some(id));
    demo.key(KeyCode::Enter);
    let screen = demo.draw();
    assert!(screen.contains("Retry Delete for Everyone") && !screen.contains("Reply"), "{screen}");
    demo.key(KeyCode::Char('t'));
    demo.until("the delete", |app| app.selected_message().is_some_and(|m| m.status == signal_store::DeliveryStatus::Sent));
}

#[test]
fn any_poll_on_screen_takes_a_vote() {
    let mut demo = Demo::start();
    demo.open_loaded("Saturday hikes 🥾");
    let chat = demo.app.chat.as_ref().unwrap().id.clone();
    for (question, options) in [("Older poll?", ["Oak", "Pine"]), ("Newer poll?", ["Lake", "Ridge"])] {
        let options = options.map(str::to_owned).to_vec();
        demo.app.send(signal_backend::Command::SendPoll { conversation: chat.clone(), question: question.into(), options, allow_multiple: false });
        demo.until(question, |app| app.chat.as_ref().is_some_and(|c| c.messages.iter().any(|m| m.body == question)));
    }
    demo.select("Older poll?");
    demo.key(KeyCode::Char('v'));
    let screen = demo.draw();
    assert!(screen.contains(" Vote ") && screen.contains("1. ○ Oak") && screen.contains("2. ○ Pine"), "{screen}");
    demo.key(KeyCode::Char('2'));
    let chosen = |app: &App, question: &str| {
        app.chat.as_ref().and_then(|c| c.messages.iter().find(|m| m.body == question)).and_then(|m| m.poll.as_ref()).map(|p| p.tally().chosen().clone())
    };
    demo.until("the vote", |app| chosen(app, "Older poll?").is_some_and(|c| c.contains(&1)));
    // One choice: another replaces it.
    demo.key(KeyCode::Char('1'));
    demo.until("the new vote", |app| chosen(app, "Older poll?").is_some_and(|c| c.len() == 1 && c.contains(&0)));
    demo.key(KeyCode::Esc);
    assert!(demo.app.overlay.is_none());
    assert!(chosen(&demo.app, "Newer poll?").is_some_and(|c| c.is_empty()), "the newest stays as it was");
}

/// The chat commands (`chat_actions`): typed and entered in the open chat.
impl Demo {
    fn command(&mut self, text: &str) {
        self.app.input.take();
        self.app.focus = crate::app::Focus::Composer;
        self.type_text(text);
        self.key(KeyCode::Enter);
    }

    fn notice(&self) -> String {
        self.app.notice.as_ref().map(|(text, _)| text.clone()).unwrap_or_default()
    }

    fn chat(&self, title: &str) -> Option<signal_store::Conversation> {
        self.app.conversations.iter().chain(&self.app.archived).find(|c| c.title == title).cloned()
    }
}

#[test]
fn mute_takes_the_menus_times_and_unmute_ends_it() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    // Without a time, it says which, and stays to finish.
    demo.command("/mute");
    assert_eq!(demo.notice(), "Mute this chat for… /mute 1h, 8h, 1d, 1w or always");
    assert_eq!(demo.app.input.text(), "/mute");
    demo.command("/mute 8h");
    demo.until("muted", |app| app.open_conversation().is_some_and(|c| c.muted));
    let until = demo.chat("Leo Martin").unwrap().muted_until;
    let hours = (until - chrono::Utc::now().timestamp_millis()) as f64 / 3_600_000.;
    assert!((7.9..=8.0).contains(&hours), "{hours}");
    // Muted, the menu offers only Unmute.
    demo.command("/mute always");
    assert_eq!(demo.notice(), "This chat is muted: /unmute unmutes it");
    demo.command("/unmute");
    demo.until("unmuted", |app| app.open_conversation().is_some_and(|c| !c.muted));
    demo.command("/mute always");
    demo.until("muted for good", |app| app.open_conversation().is_some_and(|c| c.muted_until == signal_backend::MUTED_ALWAYS));
}

#[test]
fn pinning_stops_at_the_limit() {
    let mut demo = Demo::start();
    // The demo pins two; the limit is four.
    for title in ["Leo Martin", "Ana Souza"] {
        demo.open_loaded(title);
        demo.command("/pinchat");
        demo.until("pinned", |app| app.open_conversation().is_some_and(|c| c.pinned));
    }
    demo.command("/pinchat");
    assert_eq!(demo.notice(), "This chat is pinned already");
    demo.open_loaded("Jordan Reyes");
    demo.command("/pinchat");
    assert_eq!(demo.notice(), "You can only pin up to 4 chats");
    demo.open_loaded("Leo Martin");
    demo.command("/unpinchat");
    demo.until("unpinned", |app| app.open_conversation().is_some_and(|c| !c.pinned));
    demo.command("/unpinchat");
    assert_eq!(demo.notice(), "This chat isn't pinned");
}

#[test]
fn a_chat_marked_unread_stays_so_while_it_shows() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.until("read", |app| app.open_conversation().is_some_and(|c| !signal_backend::chat_actions::is_unread(c)));
    demo.command("/read");
    assert_eq!(demo.notice(), "Nothing is unread here");
    demo.command("/unread");
    demo.until("marked unread", |app| app.open_conversation().is_some_and(|c| c.marked_unread));
    // Not read again at once by being on screen.
    let until = Instant::now() + Duration::from_millis(600);
    demo.until("a moment", |_| Instant::now() >= until);
    assert!(demo.app.open_conversation().unwrap().marked_unread);
    demo.command("/unread");
    assert_eq!(demo.notice(), "This chat is unread already");
    demo.command("/read");
    demo.until("read again", |app| app.open_conversation().is_some_and(|c| !c.marked_unread));
}

#[test]
fn the_timer_shows_and_takes_the_menus_times_or_a_custom_one() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.command("/timer");
    assert!(demo.notice().starts_with("Disappearing messages: Off. /timer off, 4w"), "{}", demo.notice());
    demo.command("/timer 1w");
    demo.until("a week", |app| app.open_conversation().is_some_and(|c| c.expire_timer == 7 * 24 * 3600));
    demo.command("/timer 3 days");
    demo.until("three days", |app| app.open_conversation().is_some_and(|c| c.expire_timer == 3 * 24 * 3600));
    demo.command("/timer");
    assert!(demo.notice().starts_with("Disappearing messages: 3 days."), "{}", demo.notice());
    // Past the custom picker's range.
    demo.command("/timer 9w");
    assert!(demo.notice().starts_with("/timer off"), "{}", demo.notice());
    assert_eq!(demo.app.input.text(), "/timer 9w");
    // Signal's own chat has none.
    demo.open_loaded("Signal");
    demo.command("/timer 1d");
    assert_eq!(demo.notice(), "Signal's own chat has no timer");
}

#[test]
fn blocking_asks_first_and_unblocking_lets_them_message_again() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.command("/block");
    // The chat menu's question; the command stays for Enter to confirm.
    assert_eq!(demo.notice(), "Block Leo Martin? Blocked people won't be able to call you or send you messages. Enter again to block");
    assert_eq!(demo.app.input.text(), "/block");
    assert!(!demo.app.open_conversation().unwrap().blocked);
    demo.key(KeyCode::Enter);
    demo.until("blocked", |app| app.open_conversation().is_some_and(|c| c.blocked));
    assert!(demo.app.input.text().is_empty());
    assert_eq!(demo.app.cant_send(), Some("You blocked this chat: /unblock to message it"));
    // Blocked, the request bar's Unblock, by first name.
    demo.command("/unblock");
    assert_eq!(demo.notice(), "Unblock Leo? You will be able to message and call each other. Enter again to unblock");
    demo.key(KeyCode::Enter);
    demo.until("unblocked", |app| app.open_conversation().is_some_and(|c| !c.blocked));
    assert_eq!(demo.app.cant_send(), None);
    // Note to Self can't be.
    demo.open_loaded("Note to Self");
    demo.command("/block");
    assert_eq!(demo.notice(), "Note to Self can't be blocked");
}

#[test]
fn deleting_a_chat_asks_first() {
    let mut demo = Demo::start();
    demo.open_loaded("Ana Souza");
    demo.command("/deletechat");
    assert_eq!(demo.notice(), "Delete chat? All messages in this chat will be deleted from all your devices. Enter again to delete");
    assert!(demo.chat("Ana Souza").is_some());
    demo.key(KeyCode::Enter);
    demo.until("deleted", |app| app.chat.is_none() && !app.conversations.iter().any(|c| c.title == "Ana Souza"));
}

#[test]
fn a_message_request_is_reported_then_deleted() {
    let stranger = signal_store::ConversationId("d:00000000-0000-4000-8000-0000000000a5".into());
    let mut demo = Demo::start();
    let index = demo.app.conversations.iter().position(|c| c.id == stranger).unwrap();
    demo.app.open(index);
    demo.until("the request", |app| app.chat.as_ref().is_some_and(|chat| !chat.messages.is_empty()));
    assert_eq!(demo.app.cant_send(), Some("A message request: /accept to reply, or /block, /report or /deletechat"));
    demo.command("/report");
    assert_eq!(
        demo.notice(),
        "Report as spam? Signal will be notified that this person may be sending spam. Signal can’t see the content of any chats. Enter again to report spam, or /report block to report and block"
    );
    demo.key(KeyCode::Enter);
    demo.until("reported", |app| app.open_conversation().is_some_and(|c| c.reported));
    demo.until("the toast", |app| app.notice.as_ref().is_some_and(|(text, _)| text == "Reported as spam."));
    // Reported, the bar offers Delete, and no second report.
    demo.command("/report");
    assert_eq!(demo.notice(), "No message request to report here");
    demo.command("/deletechat");
    assert_eq!(demo.notice(), "Delete chat? This chat will be deleted from all of your devices. Enter again to delete");
    demo.key(KeyCode::Enter);
    demo.until("deleted", |app| app.chat.is_none() && !app.conversations.iter().any(|c| c.id == stranger));
}

#[test]
fn a_group_request_is_blocked_and_left() {
    let mut demo = Demo::start();
    demo.open("Trail cleanup crew 🧹");
    demo.until_shown("You're invited to this group");
    demo.command("/block");
    assert_eq!(
        demo.notice(),
        "Block and Leave Trail cleanup crew 🧹? You will no longer receive messages or updates from this group and members won't be able to add you to this group again. Enter again to block"
    );
    demo.key(KeyCode::Enter);
    demo.until("blocked", |app| app.open_conversation().is_some_and(|c| c.blocked));
    // Blocked: Report and Block isn't offered.
    demo.command("/report block");
    assert_eq!(demo.notice(), "This chat is blocked already: /report reports it as spam");
}

#[test]
fn new_finds_someone_by_number_or_username() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.command("/new hello");
    assert_eq!(demo.notice(), "Enter a phone number or a username like name.12");
    demo.command("/new nobody.99");
    demo.until("not found", |app| app.notice.as_ref().is_some_and(|(text, _)| text == "No one on Signal has the username nobody.99"));
    // Someone without a chat gets one, opened.
    demo.command("/new +1 415 555 0177");
    demo.until("the new chat", |app| app.open_conversation().is_some_and(|c| c.title == "Dana Brooks"));
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
    // Someone with one: it opens.
    demo.command("/new @maya.42");
    demo.until("Maya's chat", |app| {
        app.open_conversation().is_some_and(|c| c.title == "Maya Chen" && c.id.0 != "d:00000000-0000-4000-8000-0000000000a5")
    });
}

/// Moves the selection with the arrows onto the message `id`.
fn select_id(demo: &mut Demo, id: i64) {
    if demo.app.focus != crate::app::Focus::Timeline {
        demo.app.focus = crate::app::Focus::Composer;
        demo.key(KeyCode::Up);
    }
    for _ in 0..80 {
        let messages = &demo.app.chat.as_ref().unwrap().messages;
        let at = |id: Option<i64>| messages.iter().position(|m| Some(m.id) == id);
        let (Some(now), Some(target)) = (at(demo.selected().map(|m| m.id)), at(Some(id))) else { break };
        if now == target {
            return;
        }
        demo.key(if target < now { KeyCode::Up } else { KeyCode::Down });
    }
    panic!("never selected {id}");
}

/// The open chat's voice messages, oldest first.
fn voice_messages(app: &App) -> Vec<i64> {
    let chat = app.chat.as_ref().unwrap();
    chat.messages.iter().filter(|m| m.attachments.iter().any(|a| a.voice)).map(|m| m.id).collect()
}

/// Plays on a silent stand-in (`signal_backend::audio::silent`, what the
/// app opens in tests): nothing is heard.
#[test]
fn voice_messages_play_from_the_chosen_message() {
    let mut demo = Demo::start();
    demo.open_loaded("Maya Chen");
    demo.until("Maya's two voice messages", |app| voice_messages(app).len() == 2);
    let voices = voice_messages(&demo.app);
    // Their waveform decoded (the demo's tones), with its length.
    demo.until("the waveform", |app| !app.voice.waves.is_empty() && app.voice.waves.values().all(Option::is_some));
    select_id(&mut demo, voices[0]);
    let screen = demo.until_shown("Voice message");
    assert!(screen.contains("▶ ") && screen.contains(" 0:0"), "{screen}");
    let menu: Vec<_> = demo.app.actions(demo.selected().as_ref().unwrap());
    assert!(menu.contains(&crate::actions::Action::Play) && !menu.contains(&crate::actions::Action::Speed), "{menu:?}");
    demo.key(KeyCode::Char('l'));
    let playing = demo.app.voice.playing.as_ref().expect("playing");
    assert_eq!((playing.message_id, playing.title.as_str(), playing.rate), (voices[0], "Maya Chen", 1.));
    // Desktop's rate button, here on the message.
    demo.key(KeyCode::Char('s'));
    let screen = demo.until_shown("1.5×");
    assert!(screen.contains("Maya Chen · 0:0"), "the mini player: {screen}");
    assert!(screen.contains("‖ ▂"), "the message's row, playing: {screen}");
    // It ends, and the next one plays at the same rate (Desktop's
    // consecutive playback).
    demo.until("the next one", |app| app.voice.playing.as_ref().is_some_and(|p| p.message_id == voices[1] && p.rate == 1.5));
    // After the last, nothing.
    demo.until("the end", |app| app.voice.playing.is_none());
    // Esc stops it, and then leaves the timeline.
    demo.key(KeyCode::Char('l'));
    assert!(demo.app.voice.playing.is_some());
    demo.key(KeyCode::Esc);
    assert!(demo.app.voice.playing.is_none());
    assert_eq!(demo.app.focus, crate::app::Focus::Timeline);
    demo.key(KeyCode::Esc);
    assert_eq!(demo.app.focus, crate::app::Focus::Composer);
}

thread_local! {
    /// The microphone the next recording in this test starts with.
    static MIC: std::cell::RefCell<signal_backend::recorder::fake::FakeMic> = Default::default();
}

/// A microphone that records nothing: the file gets a few bytes, as a
/// recording would, and time and level are the test's.
fn fake_microphone(path: &std::path::Path) -> anyhow::Result<Box<dyn signal_backend::recorder::Recorder>> {
    std::fs::write(path, b"not really audio")?;
    Ok(Box::new(MIC.with(|mic| mic.borrow().clone())))
}

fn start_recording(demo: &mut Demo) -> (signal_backend::recorder::fake::FakeMic, std::path::PathBuf) {
    let mic = signal_backend::recorder::fake::FakeMic::default();
    MIC.with(|m| *m.borrow_mut() = mic.clone());
    demo.app.voice.start_recorder = fake_microphone;
    demo.app.focus = crate::app::Focus::Composer;
    demo.type_text("/record");
    demo.key(KeyCode::Enter);
    let path = demo.app.voice.recording.as_ref().map(|(_, r)| r.path.clone()).expect("recording");
    (mic, path)
}

#[test]
fn voice_messages_record_and_send() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let (mic, path) = start_recording(&mut demo);
    assert!(demo.app.voice.recording_live(), "no call starts meanwhile");
    mic.seconds.set(5.);
    mic.level.set(1.);
    // The level, as the next reading draws it.
    let screen = demo.until_shown("█");
    assert!(screen.contains("● 0:05 ") && screen.contains("Recording · Enter send · Esc cancel"), "{screen}");
    // Nothing types meanwhile.
    demo.type_text("hi");
    assert!(demo.app.input.is_empty());
    demo.key(KeyCode::Enter);
    assert!(demo.app.voice.recording.is_none() && mic.stopped.get());
    assert!(!path.exists(), "the file goes once it's read");
    demo.until("the voice message", |app| {
        app.chat.as_ref().unwrap().messages.iter().any(|m| m.direction == signal_store::Direction::Outgoing && m.attachments.iter().any(|a| a.voice))
    });

    // Esc throws one away.
    let (mic, path) = start_recording(&mut demo);
    demo.key(KeyCode::Esc);
    assert!(demo.app.voice.recording.is_none() && mic.stopped.get() && !path.exists());

    // Leaving its chat stops it, kept there to send or not.
    let (mic, path) = start_recording(&mut demo);
    demo.open_loaded("Maya Chen");
    demo.until("it stopped", |_| mic.stopped.get());
    assert!(!demo.app.voice.recording_live() && path.exists());
    demo.type_text("still typing here");
    assert_eq!(demo.app.input.text(), "still typing here");
    demo.open_loaded("Leo Martin");
    demo.app.focus = crate::app::Focus::Composer;
    let screen = demo.until_shown("■ Voice message 0:00");
    assert!(screen.contains("Enter send · Esc discard"), "{screen}");
    demo.key(KeyCode::Esc);
    assert!(demo.app.voice.recording.is_none() && !path.exists());
}

#[test]
fn answering_a_call_keeps_the_recording_to_send() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let (mic, path) = start_recording(&mut demo);
    demo.app.voice.keep_recording();
    assert!(mic.stopped.get() && path.exists() && !demo.app.voice.recording_live());
    demo.until_shown("■ Voice message 0:00");
}

#[test]
fn a_quote_says_its_message_is_gone() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let messages = &mut demo.app.chat.as_mut().unwrap().messages;
    let message = messages.iter_mut().rev().find(|m| m.notice.is_none() && m.content.is_none() && !m.body.is_empty()).unwrap();
    message.quote = Some(signal_store::Quote {
        author: None,
        author_name: "You".into(),
        sent_at: 1,
        text: "what was it".into(),
        thumbnail: None,
        attachment: None,
        story: false,
        private_reply: None,
        not_found: true,
    });
    demo.app.chat.as_mut().unwrap().version += 1;
    let screen = demo.draw();
    assert!(screen.contains("▎ You: what was it") && screen.contains("▎ Original message not found"), "{screen}");
    // Its message comes after all; one from someone else doesn't count.
    let messages = &mut demo.app.chat.as_mut().unwrap().messages;
    let mut came = messages.iter().find(|m| m.body == "Yep, this morning").unwrap().clone();
    (came.sent_at, came.quote) = (1, None);
    let theirs = signal_store::Message { direction: signal_store::Direction::Incoming, author: Some("leo".into()), ..came.clone() };
    assert!(!signal_backend::message_actions::original_came(messages, &theirs));
    assert!(signal_backend::message_actions::original_came(messages, &came));
    demo.app.chat.as_mut().unwrap().version += 1;
    let screen = demo.draw();
    assert!(screen.contains("▎ You: what was it") && !screen.contains("not found"), "{screen}");
}

#[test]
fn an_hour_stops_the_recording() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let (mic, _) = start_recording(&mut demo);
    mic.seconds.set(signal_backend::recorder::MAX_SECONDS);
    let screen = demo.until_shown("maximum time limit was reached");
    assert!(mic.stopped.get() && screen.contains("Enter send anyway · Esc discard"), "{screen}");
}

#[test]
fn stickers_send_from_the_picker() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.type_text("/sticker");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Demo shapes");
    assert!(screen.contains(" Stickers ") && screen.contains("😀"), "{screen}");
    demo.key(KeyCode::Right);
    demo.key(KeyCode::Enter);
    assert!(demo.app.sticker_picker.is_none());
    demo.until("the sticker", |app| {
        app.chat.as_ref().unwrap().messages.iter().any(|m| m.direction == signal_store::Direction::Outgoing && m.attachments.iter().any(|a| a.sticker))
    });
    // It's recent now, first (the GUI's "Recently used").
    demo.type_text("/sticker");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Recently used");
    assert!(screen.contains("😎"), "{screen}");
    let picker = demo.app.sticker_picker.as_ref().unwrap();
    let sections = picker.sections();
    let recent = sections.iter().find(|(title, _)| title == "Recently used").unwrap();
    assert_eq!(recent.1.iter().map(|(_, s)| s.emoji.clone().unwrap_or_default()).collect::<Vec<_>>(), ["😎"]);
    demo.key(KeyCode::Esc);
    assert!(demo.app.sticker_picker.is_none());
}

/// The demo backend fetches real pages, so tests never ask it: the answer
/// is handed in as the backend would send it.
#[test]
fn links_in_the_draft_get_previews() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.app.focus = crate::app::Focus::Composer;
    let url = "https://signal.org/blog";
    demo.type_text(&format!("see {url}"));
    let screen = demo.until_shown("Loading preview…");
    assert!(screen.contains("Esc removes"), "{screen}");
    demo.until("it's asked for", |app| !app.preview.due());
    let draft = signal_backend::LinkPreviewDraft { url: url.into(), title: "Signal Blog".into(), description: None, date: None, image: None };
    demo.app.handle(Msg::Backend(signal_backend::Event::LinkPreview { url: url.into(), preview: Some(draft) }));
    let screen = demo.until_shown("Signal Blog · signal.org");
    assert!(!screen.contains("Loading preview…"), "{screen}");
    demo.key(KeyCode::Enter);
    demo.until("the message with its preview", |app| {
        app.chat.as_ref().unwrap().messages.iter().any(|m| m.link_preview.as_ref().is_some_and(|p| p.title.as_deref() == Some("Signal Blog")))
    });
    assert!(demo.app.preview_shown().is_none(), "the next draft starts afresh");

    // Esc removes it, for that link in this draft.
    demo.type_text("https://signal.org/download");
    demo.until_shown("Loading preview…");
    demo.key(KeyCode::Esc);
    assert!(demo.app.preview_shown().is_none() && demo.app.focus == crate::app::Focus::Composer);
    demo.type_text(" today");
    demo.app.tick();
    assert!(demo.app.preview_shown().is_none(), "it stays gone");
    demo.key(KeyCode::Enter);
    demo.until("sent", |app| app.input.is_empty());

    // No preview for a link with tracking (fetching it would send it), a
    // command, or a link that isn't https.
    for text in ["https://signal.org/blog?utm_source=newsletter", "/attach https://signal.org/blog", "http://signal.org/blog"] {
        demo.type_text(text);
        demo.app.tick();
        assert!(demo.app.preview.staged.is_none(), "{text}");
        demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));
    }
}

impl Demo {
    /// Chooses the open box's row for `target`.
    fn choose(&mut self, target: crate::panel::Target) {
        self.draw();
        let view = self.app.panel_view(80).expect("a box");
        let index = view.rows.iter().filter_map(|row| row.target.clone()).position(|t| t == target).unwrap_or_else(|| panic!("no row {target:?}"));
        self.app.panel.as_mut().unwrap().cursor = index;
    }

    /// What the open box asks, if anything.
    fn asking(&self) -> String {
        self.app.panel.as_ref().and_then(|p| p.asked.as_ref()).map(|(_, _, text, _)| text.clone()).unwrap_or_default()
    }
}

#[test]
fn group_settings_show_members_and_admins_manage_them() {
    use crate::panel::Target;
    let mut demo = Demo::start();
    demo.open_loaded("Maple St house 🏠");
    demo.command("/group");
    let screen = demo.until_shown("Sam Okafor");
    for shown in ["Group link", "On · require admin approval", "Who can send messages: All members", "Members (2)", "Ana Souza", "Requests (1)", "Priya Natarajan", "Invites (1)", "Invited by you"] {
        assert!(screen.contains(shown), "{shown}:\n{screen}");
    }
    // Make Ana an admin: asked first, in the box.
    let ana = demo.chat("Ana Souza").unwrap().id.as_direct().unwrap().to_owned();
    demo.choose(Target::Member(ana.clone()));
    assert!(demo.draw().contains("a make admin · r remove"));
    demo.key(KeyCode::Char('a'));
    assert_eq!(demo.asking(), "Ana Souza will be able to edit this group and its members. Press a again to make admin.");
    demo.until_shown("Press a again to make admin.");
    demo.key(KeyCode::Char('a'));
    demo.until("Ana an admin", |app| app.open_conversation().is_some_and(|c| c.admins.contains(&ana)));
    // Remove her, asked first too; a link's on, so she can't come back by it.
    demo.key(KeyCode::Char('r'));
    assert_eq!(
        demo.asking(),
        "Remove “Ana Souza” from the group? They will be notified that you removed them from the group. They will not be able to rejoin via the group link. Press r again to remove."
    );
    demo.key(KeyCode::Char('r'));
    demo.until("Ana removed", |app| app.open_conversation().is_some_and(|c| !c.members.contains(&ana)));
    // Priya's request, approved.
    let priya = demo.chat("Priya Natarajan").unwrap().id.as_direct().unwrap().to_owned();
    demo.choose(Target::Request(priya.clone()));
    demo.key(KeyCode::Char('y'));
    assert_eq!(demo.asking(), "Approve request from \"Priya Natarajan\"? Press y again to approve request.");
    demo.key(KeyCode::Char('y'));
    demo.until("Priya in", |app| app.open_conversation().is_some_and(|c| c.members.contains(&priya)));
    // Sam's invitation, revoked.
    let sam = demo.chat("Sam Okafor").unwrap().id.as_direct().unwrap().to_owned();
    demo.choose(Target::Invite(vec![sam]));
    demo.key(KeyCode::Char('r'));
    assert_eq!(demo.asking(), "Revoke group invite for \"Sam Okafor\"? Press r again to revoke.");
    demo.key(KeyCode::Char('r'));
    demo.until("no invites", |app| app.open_conversation().is_some_and(|c| c.group_state.invites.is_empty()));
    // A permission, changed with Enter.
    demo.choose(Target::Permission(signal_backend::group_actions::PermissionKind::SendMessages));
    demo.key(KeyCode::Enter);
    demo.until("admins only", |app| app.open_conversation().is_some_and(|c| c.group_state.announcements_only));
    // Enter on a member opens your chat with them.
    let leo = demo.chat("Leo Martin").unwrap().id;
    demo.choose(Target::Member(leo.as_direct().unwrap().to_owned()));
    demo.key(KeyCode::Enter);
    demo.until("Leo's chat", |app| app.panel.is_none() && app.chat.as_ref().is_some_and(|c| c.id == leo));
}

#[test]
fn group_commands_rename_link_add_and_leave() {
    let mut demo = Demo::start();
    demo.open_loaded("Maple St house 🏠");
    demo.command("/rename Elm St house");
    demo.until("renamed", |app| app.open_conversation().is_some_and(|c| c.title == "Elm St house"));
    demo.command("/link approval off");
    demo.until("no approval", |app| app.open_conversation().is_some_and(|c| c.group_state.link.as_ref().is_some_and(|l| !l.approval)));
    let url = demo.app.open_conversation().unwrap().group_state.link.clone().unwrap().url;
    demo.command("/link reset");
    assert_eq!(
        demo.notice(),
        "Are you sure you want to reset the group link? People will no longer be able to join the group using the current link. Enter again to reset it"
    );
    demo.key(KeyCode::Enter);
    demo.until("a new link", |app| app.open_conversation().is_some_and(|c| c.group_state.link.as_ref().is_some_and(|l| l.url != url)));
    demo.command("/link off");
    demo.until("no link", |app| app.open_conversation().is_some_and(|c| c.group_state.link.is_none()));
    demo.command("/permissions edit admins");
    demo.until("admins edit", |app| app.open_conversation().is_some_and(|c| c.group_state.info_admins_only));
    demo.command("/leave");
    assert_eq!(demo.notice(), "Do you really want to leave? You will no longer be able to send or receive messages in this group. Enter again to leave");
    demo.key(KeyCode::Enter);
    demo.until("left", |app| app.open_conversation().is_some_and(|c| c.left));
    demo.command("/rename Again");
    assert_eq!(demo.notice(), "You're no longer in this group");
}

#[test]
fn only_admins_hear_whose_messages_were_deleted() {
    use signal_store::{GroupNotice, Notice};
    let mut demo = Demo::start();
    demo.open_loaded("Maple St house 🏠");
    let gone = GroupNotice::Removed { member: Some("bob".into()), delete_data: true };
    let notice = Notice::Group { by: Some("alice".into()), change: gone };
    let chat = demo.app.chat.as_mut().unwrap();
    chat.messages.last_mut().unwrap().notice = Some(notice);
    chat.version += 1;
    assert!(demo.draw().contains("deleted the group messages on their device"));
    let id = demo.app.open_conversation().unwrap().id.clone();
    let chat = demo.app.conversations.iter_mut().find(|c| c.id == id).unwrap();
    chat.admins.clear();
    demo.app.chat.as_mut().unwrap().version += 1;
    let screen = demo.draw();
    assert!(screen.contains(" removed ") && !screen.contains("deleted the group messages"), "{screen}");
}

#[test]
fn removing_and_ending_can_delete_messages() {
    use crate::panel::Target;
    let mut demo = Demo::start();
    demo.open_loaded("Maple St house 🏠");
    demo.command("/group");
    // Leo's devices can't: nothing changes.
    let leo = demo.chat("Leo Martin").unwrap().id.as_direct().unwrap().to_owned();
    demo.choose(Target::Member(leo.clone()));
    demo.until("the flag", |app| app.backend().remote_config().group_super_remove_send());
    assert!(demo.draw().contains("d remove and delete messages"));
    demo.key(KeyCode::Char('d'));
    assert!(demo.asking().starts_with("Remove “Leo Martin” and delete group messages from their device?"), "{}", demo.asking());
    demo.key(KeyCode::Char('d'));
    demo.until("who can't", |app| app.notice.as_ref().is_some_and(|(text, _)| text == signal_backend::group_actions::DELETE_UNAVAILABLE));
    assert!(demo.app.open_conversation().unwrap().members.contains(&leo));
    // Ending it names him, then goes ahead for everyone else.
    demo.key(KeyCode::Esc);
    demo.command("/endgroup delete");
    assert!(demo.notice().starts_with("End “Maple St house 🏠” and delete the group messages for everybody?"), "{}", demo.notice());
    demo.key(KeyCode::Enter);
    demo.until("some can't", |app| app.notice.as_ref().is_some_and(|(text, _)| text.starts_with("Some members cannot delete messages: ") && text.contains("Leo Martin. Delete messages is")));
    assert!(!demo.app.open_conversation().unwrap().ended);
    demo.key(KeyCode::Enter);
    demo.until("ended and deleted", |app| app.open_conversation().is_some_and(|c| c.data_deleted()));
    assert_eq!(demo.app.cant_send(), Some("This group has ended"));
}

#[test]
fn people_are_added_to_a_group_by_name() {
    let mut demo = Demo::start();
    // Any member may add people to the hikes group.
    demo.open_loaded("Saturday hikes 🥾");
    // A name no one has is put back to fix.
    demo.command("/add nobody here");
    demo.until("not found", |app| app.notice.as_ref().is_some_and(|(text, _)| text == "No one called nobody here to add"));
    assert_eq!(demo.app.input.text(), "/add nobody here");
    demo.command("/add jordan reyes");
    demo.until("already in", |app| app.notice.as_ref().is_some_and(|(text, _)| text == "Jordan Reyes is in the group already"));
    // Two of the same name: their numbers tell them apart.
    demo.command("/add maya chen");
    demo.until("which", |app| app.notice.as_ref().is_some_and(|(text, _)| text.starts_with("Which maya chen? Maya Chen") && text.contains("Maya Chen (+1 555 0100)")));
    let ana = demo.chat("Ana Souza").unwrap().id.as_direct().unwrap().to_owned();
    demo.command("/add ana souza");
    demo.until("Ana added", |app| app.open_conversation().is_some_and(|c| c.members.contains(&ana)));
}

#[test]
fn members_cant_run_a_group_and_a_call_in_it_shows() {
    let mut demo = Demo::start();
    // Maya's in the hikes group's call (the demo's peek).
    demo.open_loaded("Saturday hikes 🥾");
    demo.until_shown("Maya Chen is in this call · /call to join");
    demo.command("/link on");
    assert_eq!(demo.notice(), "Only admins can change the group link");
    demo.command("/permissions");
    assert_eq!(demo.notice(), "Only admins can change this group's permissions");
    demo.command("/group");
    let screen = demo.until_shown("Members (4)");
    assert!(!screen.contains("Permissions") && !screen.contains("Group link"), "{screen}");
    // Another member: their chat and safety number, nothing more.
    let maya = demo.chat("Maya Chen").unwrap().id.as_direct().unwrap().to_owned();
    demo.choose(crate::panel::Target::Member(maya));
    let screen = demo.draw();
    assert!(screen.contains("Enter message · s safety number · Esc close"), "{screen}");
    demo.key(KeyCode::Char('r'));
    assert_eq!(demo.asking(), "");
}

#[test]
fn a_group_link_is_joined() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let url = signal_backend::group_admin::link_url([9; 32], &[2; 16]);
    demo.command(&format!("/join {url}"));
    demo.until("the preview", |app| app.notice.as_ref().is_some_and(|(text, _)| text.starts_with("Community garden 🌱 · Group · 12 members.")));
    assert!(demo.notice().ends_with("Enter again to join"), "{}", demo.notice());
    demo.key(KeyCode::Enter);
    demo.until("the group", |app| app.open_conversation().is_some_and(|c| c.title == "Community garden 🌱"));
}

#[test]
fn the_call_history_calls_back_and_shows_links() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.command("/history");
    let screen = demo.until_shown("Book club");
    assert!(screen.contains("Sam Okafor") && screen.contains("Missed voice call") && screen.contains("Outgoing video call"), "{screen}");
    // A link's details under the list.
    let room = demo.app.panel_view(80).unwrap().rows.iter().find_map(|row| match &row.target {
        Some(crate::panel::Target::CallLink(room)) => Some(room.clone()),
        _ => None,
    });
    demo.choose(crate::panel::Target::CallLink(room.unwrap()));
    let screen = demo.draw();
    assert!(screen.contains("https://signal.link/call/") && screen.contains("Enter join") && screen.contains("x delete link"), "{screen}");
    // A new link opens with it chosen.
    demo.key(KeyCode::Esc);
    demo.command("/createlink");
    demo.until_shown("Signal Call");
    let screen = demo.until_shown("Require admin approval: On");
    assert!(screen.contains("x delete link"), "{screen}");
    // Calling back Sam: his chat, and the call.
    let sam = demo.chat("Sam Okafor").unwrap().id;
    demo.choose(crate::panel::Target::ChatCall(sam.clone(), false));
    demo.key(KeyCode::Enter);
    demo.until("the call", |app| app.call.as_ref().is_some_and(|call| call.conversation == sam));
    demo.key(KeyCode::Char('h'));
    demo.until("the call to end", |app| app.call.is_none());
}

#[test]
fn devices_are_chosen_from_a_box() {
    let mut demo = Demo::start();
    demo.command("/devices");
    let screen = demo.until_shown("USB Microphone");
    assert!(screen.contains("● MacBook Pro Microphone") && screen.contains("Speakers"), "{screen}");
    demo.choose(crate::panel::Target::Device(signal_backend::DeviceKind::Microphone, "mic-2".into()));
    demo.key(KeyCode::Enter);
    demo.until_shown("● USB Microphone");
}

#[test]
fn a_safety_number_is_compared_and_verified() {
    let mut demo = Demo::start();
    demo.open_loaded("Maya Chen");
    demo.command("/safety");
    let screen = demo.until_shown("To verify end-to-end encryption with Maya Chen");
    assert!(screen.contains("v mark as verified"), "{screen}");
    let digits = match &demo.app.panel.as_ref().unwrap().kind {
        crate::panel::Kind::Safety { number: Some(Ok(number)), .. } => number.digits.clone(),
        _ => panic!("no number"),
    };
    // Four blocks of five to a row.
    assert!(screen.contains(&format!("{}  {}", &digits[..5], &digits[5..10])), "{screen}");
    demo.key(KeyCode::Char('v'));
    demo.until_shown("✓ Maya Chen is verified");
    demo.key(KeyCode::Char('v'));
    let screen = demo.until_shown("v mark as verified");
    assert!(!screen.contains("is verified"), "{screen}");
    demo.key(KeyCode::Esc);
    assert!(demo.app.panel.is_none());
    // Not in a group.
    demo.open_loaded("Saturday hikes 🥾");
    demo.command("/safety");
    assert_eq!(demo.notice(), "In a group, /group then s on a member shows theirs");
}

/// A setting as the database has it.
fn stored(demo: &Demo, key: &'static str) -> Option<String> {
    let db = demo.app.backend().db().clone();
    futures::executor::block_on(demo.app.backend().spawn(async move { db.setting(key).await.unwrap() }))
}

/// Handles what comes in the next moment.
/// Changes a notification setting as `/settings` would: a read of the
/// settings from before it (the app's own, at the start) can't undo it.
fn set_prefs(demo: &mut Demo, change: impl FnOnce(&mut crate::app::settings::Prefs)) {
    demo.app.prefs_changes += 1;
    change(&mut demo.app.prefs);
}

fn settle(demo: &mut Demo) {
    std::thread::sleep(Duration::from_millis(300));
    while let Ok(msg) = demo.rx.try_recv() {
        demo.app.handle(msg);
    }
}

/// Runs `/command` from the composer of the chat open.
fn run(demo: &mut Demo, command: &str) {
    demo.app.focus = crate::app::Focus::Composer;
    demo.type_text(command);
    demo.key(KeyCode::Enter);
}

/// Moves the settings list to `item`.
fn settings_to(demo: &mut Demo, item: crate::app::settings::Item) {
    for _ in 0..crate::app::settings::ROWS.len() {
        if demo.app.settings.as_ref().unwrap().item() == item {
            return;
        }
        demo.key(KeyCode::Down);
    }
    panic!("no row {item:?}");
}

#[test]
fn settings_change_what_the_gui_changes() {
    use crate::app::settings::Item;
    use signal_backend::AccountSetting;
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    run(&mut demo, "/settings");
    let screen = demo.until_shown("Settings");
    assert!(screen.contains("Enable notifications") && screen.contains("Read receipts") && screen.contains("Who can see my number"), "{screen}");

    // An account setting goes through the backend, which saves it.
    settings_to(&mut demo, Item::ReadReceipts);
    let before = demo.app.prefs.flag(AccountSetting::ReadReceipts);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.flag(AccountSetting::ReadReceipts), !before);
    let want = (!before).to_string();
    demo.until("read receipts saved", |app| app.prefs.flag(AccountSetting::ReadReceipts) == !before);
    let deadline = Instant::now() + Duration::from_secs(10);
    while stored(&demo, signal_backend::SETTING_READ_RECEIPTS).as_deref() != Some(want.as_str()) {
        assert!(Instant::now() < deadline, "read receipts never saved");
        std::thread::sleep(Duration::from_millis(50));
    }

    // This device's are saved under the GUI's keys; "Show" goes grey once
    // notifications are off.
    settings_to(&mut demo, Item::Content);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.content, signal_backend::notifications::NotificationSetting::NameOnly);
    settings_to(&mut demo, Item::Notifications);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.content, signal_backend::notifications::NotificationSetting::Off);
    settings_to(&mut demo, Item::Content);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.content, signal_backend::notifications::NotificationSetting::Off, "disabled while off");
    let deadline = Instant::now() + Duration::from_secs(10);
    while stored(&demo, signal_backend::notifications::NotificationSetting::KEY).as_deref() != Some("off") {
        assert!(Instant::now() < deadline, "the notification setting never saved");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Who can find me: not while everybody can see the number, and asked
    // before nobody can.
    settings_to(&mut demo, Item::SeeNumber);
    demo.key(KeyCode::Enter);
    assert!(demo.app.prefs.number_shared && demo.app.prefs.number_discoverable);
    settings_to(&mut demo, Item::FindNumber);
    demo.key(KeyCode::Enter);
    demo.until_shown("set “Who can see my number” to “Nobody”");
    assert!(demo.app.prefs.number_discoverable);
    settings_to(&mut demo, Item::SeeNumber);
    demo.key(KeyCode::Enter);
    settings_to(&mut demo, Item::FindNumber);
    demo.key(KeyCode::Enter);
    demo.until_shown("Are you sure?");
    assert!(demo.app.prefs.number_discoverable);
    demo.key(KeyCode::Enter);
    assert!(!demo.app.prefs.number_discoverable);
    demo.until("not findable", |app| !app.prefs.number_discoverable);

    // The default timer steps through the GUI's choices.
    settings_to(&mut demo, Item::Timer);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.universal_timer, signal_backend::chat_actions::TIMER_CHOICES[1]);
    demo.until_shown("4 weeks");
    demo.key(KeyCode::Esc);
    assert!(demo.app.settings.is_none());
}

/// Ana's newest message (unread in the demo) and the house group's.
fn newest_in(demo: &Demo, title: &str) -> (signal_store::ConversationId, i64) {
    let id = demo.app.conversations.iter().find(|c| c.title == title).unwrap().id.clone();
    let db = demo.app.backend().db().clone();
    let chat = id.clone();
    let newest = futures::executor::block_on(demo.app.backend().spawn(async move { db.messages(&chat, None, 1).await.unwrap() }));
    (id, newest[0].id)
}

fn arrive(demo: &mut Demo, (conversation, message_id): &(signal_store::ConversationId, i64), mentions_me: bool) {
    let event = signal_backend::Event::Incoming { conversation: conversation.clone(), message_id: *message_id, mentions_me, replies_to_me: false };
    demo.app.handle(Msg::Backend(event));
}

#[test]
fn notifications_follow_the_guis_rules() {
    use crate::app::notify::{Posted, Protocol};
    use signal_backend::notifications::NotificationSetting;
    let mut demo = Demo::start();
    // Tests post nothing: the notifications only queue.
    demo.app.notify.protocol = Some(Protocol::Osc9);
    let ana = newest_in(&demo, "Ana Souza");
    let house_title = demo.app.conversations.iter().find(|c| c.muted && c.kind == signal_store::ConversationKind::Group).unwrap().title.clone();
    let house = newest_in(&demo, &house_title);

    arrive(&mut demo, &ana, false);
    demo.until("Ana's notification", |app| !app.notify.posted.is_empty());
    let posted = std::mem::take(&mut demo.app.notify.posted);
    assert_eq!(posted[0].title, "Ana Souza");
    assert!(posted[0].body.contains("Thursday"), "{:?}", posted[0]);
    assert!(!demo.app.bell, "no sound until it's on");

    // A muted group notifies only for a mention.
    arrive(&mut demo, &house, false);
    arrive(&mut demo, &house, true);
    demo.until("the mention's notification", |app| !app.notify.posted.is_empty());
    settle(&mut demo);
    let posted = std::mem::take(&mut demo.app.notify.posted);
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].title.ends_with(&format!(" in {house_title}")), "{posted:?}");

    // What they show follows the setting; sound rings the bell with them.
    set_prefs(&mut demo, |p| p.content = NotificationSetting::NoNameOrMessage);
    set_prefs(&mut demo, |p| p.sound = true);
    arrive(&mut demo, &ana, false);
    demo.until("the plain notification", |app| !app.notify.posted.is_empty());
    assert_eq!(std::mem::take(&mut demo.app.notify.posted), [Posted { title: "Signal".into(), body: "New Message".into() }]);
    assert!(std::mem::take(&mut demo.app.bell));

    // Where the terminal can't show them, or they're off, the bell rings.
    set_prefs(&mut demo, |p| p.content = NotificationSetting::Off);
    arrive(&mut demo, &ana, false);
    demo.until("the bell", |app| app.bell);
    assert!(demo.app.notify.posted.is_empty());
    demo.app.bell = false;
    set_prefs(&mut demo, |p| p.bell = false);
    arrive(&mut demo, &ana, false);
    settle(&mut demo);
    assert!(!demo.app.bell, "the bell is off");

    // During the catch-up the last one waits for its end.
    set_prefs(&mut demo, |p| p.content = NotificationSetting::NameAndMessage);
    let aci = demo.app.our_aci.clone().unwrap();
    demo.app.handle(Msg::Backend(signal_backend::Event::Ready { aci, phone: None }));
    arrive(&mut demo, &ana, false);
    settle(&mut demo);
    assert!(demo.app.notify.posted.is_empty(), "held");
    demo.app.handle(Msg::Backend(signal_backend::Event::Connection(signal_backend::ConnectionState::Online)));
    demo.until("the held notification", |app| !app.notify.posted.is_empty());
    assert_eq!(demo.app.notify.posted[0].title, "Ana Souza");
}

#[test]
fn the_profile_is_edited_as_the_gui_edits_it() {
    let mut demo = Demo::start();
    let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    demo.open_loaded("Leo Martin");
    run(&mut demo, "/profile");
    let screen = demo.until_shown("Riley Park");
    assert!(screen.contains("Making trail maps") && screen.contains("riley.07"), "{screen}");
    let own = |demo: &Demo| demo.app.profile_view.as_ref().unwrap().profile.clone().unwrap();

    // The name: a first name is needed.
    demo.key(KeyCode::Enter);
    demo.until_shown("Your Name");
    demo.app.handle(Msg::Term(TermEvent::Key(ctrl_u)));
    demo.key(KeyCode::Enter);
    demo.until_shown("First Name (Required)");
    demo.type_text("Rae");
    demo.key(KeyCode::Enter);
    demo.until("the new name", |app| app.profile_view.as_ref().unwrap().profile.as_ref().is_some_and(|p| p.given_name == "Rae"));
    demo.until("the main page", |app| app.profile_view.as_ref().unwrap().page == crate::app::own_profile::Page::Main);

    // The about, with an emoji by its shortcode.
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("Speak Freely");
    demo.app.handle(Msg::Term(TermEvent::Key(ctrl_u)));
    demo.type_text(":coffee:");
    demo.key(KeyCode::Down);
    demo.app.handle(Msg::Term(TermEvent::Key(ctrl_u)));
    demo.type_text("Brewing");
    demo.key(KeyCode::Enter);
    demo.until("the new about", |app| app.profile_view.as_ref().unwrap().profile.as_ref().is_some_and(|p| p.about == "Brewing"));
    assert_eq!(own(&demo).about_emoji, "☕\u{fe0f}");

    // A username: reserved after the pause, and replacing ours asks first.
    demo.until("the main page", |app| app.profile_view.as_ref().unwrap().page == crate::app::own_profile::Page::Main);
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("Usernames are always paired");
    demo.app.handle(Msg::Term(TermEvent::Key(ctrl_u)));
    demo.type_text("taken");
    demo.until_shown("This username is not available");
    demo.app.handle(Msg::Term(TermEvent::Key(ctrl_u)));
    demo.type_text("trail_mix");
    demo.until("a reservation", |app| app.profile_view.as_ref().unwrap().username.reservation.is_some());
    assert_eq!(demo.app.profile_view.as_ref().unwrap().digits.text(), "42");
    demo.key(KeyCode::Enter);
    demo.until_shown("reset your existing QR code and link");
    demo.key(KeyCode::Enter);
    demo.until("the new username", |app| {
        app.profile_view.as_ref().unwrap().profile.as_ref().is_some_and(|p| p.username.as_deref() == Some("trail_mix.42"))
    });

    // Its link, then deleting it, after the question.
    demo.until("the main page", |app| app.profile_view.as_ref().unwrap().page == crate::app::own_profile::Page::Main);
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("https://signal.me/#eu/");
    demo.key(KeyCode::Esc);
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("will be available for others to claim");
    demo.key(KeyCode::Enter);
    demo.until("no username", |app| app.profile_view.as_ref().unwrap().profile.as_ref().is_some_and(|p| p.username.is_none()));
    demo.key(KeyCode::Esc);
    assert!(demo.app.profile_view.is_none());
}

/// `/stories` (`app::stories`): the list, the viewer, ours, and posting.
impl Demo {
    fn open_stories(&mut self) -> String {
        self.open_loaded("Leo Martin");
        self.command("/stories");
        self.until("the stories", |app| app.stories.as_ref().is_some_and(|s| s.all.is_some() && s.settings_loaded));
        self.until_shown("My Stories")
    }

    fn story_text(app: &App, text: &str) -> Option<signal_store::Story> {
        app.stories.as_ref()?.all.as_ref()?.iter().find(|s| match &s.content {
            signal_store::StoryContent::Text(t) => t.text == text,
            signal_store::StoryContent::Media { caption, .. } => caption == text,
        }).cloned()
    }
}

/// The screen from the line where `marker` shows, each line from its
/// column on: what's drawn in a box, without the chats beside it.
fn from_marker(screen: &str, marker: &str) -> String {
    let lines: Vec<&str> = screen.lines().collect();
    let Some(row) = lines.iter().position(|l| l.contains(marker)) else { return String::new() };
    let column = lines[row][..lines[row].find(marker).unwrap()].chars().count();
    lines[row..].iter().map(|l| l.chars().skip(column).collect::<String>()).collect::<Vec<_>>().join("\n")
}

fn shown_text(story: &signal_store::Story) -> String {
    match &story.content {
        signal_store::StoryContent::Text(text) => text.text.clone(),
        signal_store::StoryContent::Media { caption, .. } => caption.clone(),
    }
}

#[test]
fn stories_list_unviewed_first_and_view_one_after_another() {
    let mut demo = Demo::start();
    let screen = demo.open_stories();
    // Unviewed first, newest first: Maya's (2h), the group's (3h), Jordan's (5h).
    let maya = screen.find("Maya Chen").expect(&screen);
    let group = screen.find("Saturday hikes").expect(&screen);
    let jordan = screen.find("Jordan Reyes").expect(&screen);
    assert!(maya < group && group < jordan, "{screen}");
    assert!(screen.contains("● "), "unviewed are marked:\n{screen}");
    // Maya's text story, on its gradient, viewed as it shows.
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Trail's clear all the way");
    assert!(screen.contains("r Reply to Maya") && screen.contains("1 ❤️"), "{screen}");
    demo.until("Maya's story to be viewed", |app| {
        App::story_shown_read(app, "Trail's clear all the way to the lake 🏞️")
    });
    // Paused, it waits; → goes on to the next person's.
    demo.key(KeyCode::Char(' '));
    demo.until_shown("Paused");
    demo.key(KeyCode::Right);
    let screen = demo.until_shown("Who's in for Saturday?");
    assert!(screen.contains("Priya Natarajan to Saturday hikes"), "{screen}");
    assert!(screen.contains("Reply to Group · 1 reply"), "{screen}");
    // Then Jordan's photo, drawn as a picture with its caption.
    demo.key(KeyCode::Right);
    let screen = demo.until_shown("Golden hour");
    assert!(screen.contains("Jordan Reyes"), "{screen}");
    demo.until_shown("▀");
    // ← goes back; past the last, the viewer closes onto the list.
    demo.key(KeyCode::Left);
    demo.until_shown("Who's in for Saturday?");
    demo.key(KeyCode::Right);
    demo.key(KeyCode::Right);
    demo.until("the viewer to close", |app| app.stories.as_ref().is_some_and(|s| s.viewer.is_none()));
    demo.until_shown("My Stories");
}

impl App {
    fn story_shown_read(app: &App, text: &str) -> bool {
        Demo::story_text(app, text).is_some_and(|s| s.read)
    }
}

#[test]
fn a_story_runs_out_and_the_next_one_shows() {
    let mut demo = Demo::start();
    demo.open_stories();
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("Trail's clear all the way");
    // Desktop's time for its 40 characters: 7 seconds, then the group's.
    let started = Instant::now();
    demo.until("the next story", |app| {
        app.stories.as_ref().and_then(|s| s.viewer.as_ref()).and_then(|v| v.current()).is_some_and(|s| shown_text(s) == "Who's in for Saturday?")
    });
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(6) && waited < Duration::from_secs(12), "{waited:?}");
}

#[test]
fn stories_take_replies_and_reactions() {
    let mut demo = Demo::start();
    demo.open_stories();
    // Maya's: a reply goes to her chat, a reaction too.
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Enter);
    demo.until_shown("Trail's clear all the way");
    demo.key(KeyCode::Char('r'));
    let screen = demo.until_shown("Enter sends");
    assert!(screen.contains("Reply to Maya"), "{screen}");
    assert!(demo.app.stories.as_ref().unwrap().viewer.as_ref().unwrap().paused, "it waits while the reply is typed");
    demo.type_text("Looks great");
    demo.key(KeyCode::Enter);
    assert_eq!(demo.notice(), "Reply sent");
    demo.key(KeyCode::Char('2'));
    assert_eq!(demo.notice(), "Reaction sent");
    // The group's: the reply goes among its replies, shown with it.
    demo.key(KeyCode::Right);
    demo.until_shown("Who's in for Saturday?");
    demo.key(KeyCode::Char('r'));
    let screen = demo.until_shown("Me!");
    assert!(screen.contains("Sam Okafor") && screen.contains("Reply to Group"), "{screen}");
    demo.type_text("Count me in");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Count me in");
    assert!(screen.contains("You"), "{screen}");
    demo.key(KeyCode::Char('3'));
    demo.until_shown("Reacted to the story 👎");
    // Esc closes the replies, then the viewer.
    demo.key(KeyCode::Esc);
    demo.until_shown("Reply to Group · 3 replies");
    demo.key(KeyCode::Esc);
    demo.until_shown("My Stories");
}

#[test]
fn our_stories_show_who_viewed_and_delete_after_asking() {
    let mut demo = Demo::start();
    demo.open_stories();
    demo.until_shown("2 views");
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("Packing for the weekend");
    assert!(screen.contains("2 views 2 replies") && screen.contains("You"), "{screen}");
    // Who viewed, newest first, then the replies.
    demo.key(KeyCode::Char('v'));
    let screen = from_marker(&demo.until_shown("Tab switches"), " Views ");
    let (jordan, maya) = (screen.find("Jordan Reyes").expect(&screen), screen.find("Maya Chen").expect(&screen));
    assert!(jordan < maya, "newest first:\n{screen}");
    demo.key(KeyCode::Tab);
    let screen = demo.until_shown("Where to?");
    assert!(screen.contains("Reacted to the story 😮"), "{screen}");
    demo.key(KeyCode::Esc);
    // With view receipts off, "Views off" gives way to the replies, which
    // open first.
    demo.app.send(signal_backend::Command::SetStoryViewReceipts(false));
    let screen = demo.until("view receipts off", |app| app.stories.as_ref().is_some_and(|s| !s.settings.view_receipts_on()));
    assert!(screen.contains("2 replies") && !screen.contains("2 views"), "{screen}");
    demo.key(KeyCode::Char('v'));
    demo.until_shown("Where to?");
    demo.key(KeyCode::Tab);
    demo.until_shown("Enable view receipts");
    demo.key(KeyCode::Esc);
    // Delete asks first, as the GUI does.
    demo.key(KeyCode::Char('d'));
    demo.until_shown("Delete this story?");
    assert!(Demo::story_text(&demo.app, "Packing for the weekend").is_some());
    demo.key(KeyCode::Char('d'));
    demo.until("the story to go", |app| Demo::story_text(app, "Packing for the weekend").is_none());
    let screen = demo.until_shown("My Story ");
    assert!(screen.contains("Add a story"), "{screen}");
}

#[test]
fn stories_hide_and_unhide() {
    let mut demo = Demo::start();
    demo.open_stories();
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Char('x'));
    assert_eq!(demo.notice(), "Story hidden");
    let screen = demo.until_shown("Hidden stories");
    let hidden = screen.find("Hidden stories").unwrap();
    assert!(!screen[..hidden].contains("Maya Chen"), "{screen}");
    let maya = signal_store::ConversationId::direct(&demo.app.stories.as_ref().unwrap().all.as_ref().unwrap().iter().find(|s| s.author_name.as_deref() == Some("Maya Chen")).unwrap().author.clone().unwrap());
    demo.until("the setting to be kept", |app| app.stories.as_ref().is_some_and(|s| s.settings.hidden.contains(&maya)));
    // Shown under "Hidden stories", and unhidden from there.
    demo.key(KeyCode::End);
    demo.key(KeyCode::Enter);
    let screen = demo.until_shown("▾ Hidden stories");
    assert!(screen[screen.find("Hidden stories").unwrap()..].contains("Maya Chen"), "{screen}");
    demo.key(KeyCode::End);
    demo.key(KeyCode::Char('x'));
    assert_eq!(demo.notice(), "Story unhidden");
    demo.until("the setting to be kept", |app| app.stories.as_ref().is_some_and(|s| !s.settings.hidden.contains(&maya)));
    let screen = demo.until_shown("Maya Chen");
    assert!(!screen.contains("Hidden stories"), "{screen}");
}

#[test]
fn a_text_story_posts_to_my_story_after_choosing_who_sees_it() {
    let mut demo = Demo::start();
    demo.open_stories();
    demo.key(KeyCode::Char('t'));
    demo.until_shown("Text story");
    // Nothing chosen yet: Send says so.
    demo.type_text("Fresh snow on the ridge");
    demo.key(KeyCode::End);
    let rows = demo.app.creator_rows();
    let send_at = rows.len() - 1;
    for _ in 0..send_at {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    demo.until_shown("Choose where it goes");
    // The background and style, then My Story, which asks the first time.
    demo.key(KeyCode::Tab);
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Right);
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Right);
    let screen = demo.until_shown("Bold");
    assert!(screen.contains("2 of 8"), "{screen}");
    demo.key(KeyCode::Down);
    demo.key(KeyCode::Char(' '));
    demo.until_shown("Press Space again to share with them");
    demo.key(KeyCode::Char(' '));
    let screen = demo.until_shown("[x] My Story");
    assert!(screen.contains("All Signal connections"), "{screen}");
    while demo.app.stories.as_ref().unwrap().creator.as_ref().unwrap().row != crate::app::stories::FormRow::Send {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    assert_eq!(demo.notice(), "Story sent");
    demo.until("the story to post", |app| Demo::story_text(app, "Fresh snow on the ridge").is_some_and(|s| s.author.is_none()));
    let story = Demo::story_text(&demo.app, "Fresh snow on the ridge").unwrap();
    let signal_store::StoryContent::Text(text) = &story.content else { panic!("not text") };
    assert_eq!(text.font, signal_store::StoryFont::Bold);
    assert_eq!(text.background, signal_backend::story_feed::text_backgrounds()[1]);
    demo.until("My Story's privacy to be kept", |app| app.stories.as_ref().is_some_and(|s| s.settings.my_story_privacy_set));
}

/// A story goes only to destinations still listed: a custom story deleted
/// after it was chosen isn't sent to (Desktop commit 5f84b7cf).
#[test]
fn a_story_goes_only_to_destinations_still_listed() {
    use crate::app::stories::{FormRow, Target};
    let mut demo = Demo::start();
    demo.open_stories();
    demo.key(KeyCode::Char('t'));
    demo.until_shown("Text story");
    demo.type_text("Trail closed");
    let group = demo.app.story_group_targets().first().expect("the demo's group story").id.clone();
    let creator = demo.app.stories.as_mut().unwrap().creator.as_mut().unwrap();
    creator.targets.insert(Target::List("deleted-list".into()));
    creator.targets.insert(Target::Group(group.clone()));
    assert_eq!(demo.app.shown_story_targets(), [Target::Group(group.clone())]);
    // Only the deleted one: nothing to send to.
    demo.app.stories.as_mut().unwrap().creator.as_mut().unwrap().targets.remove(&Target::Group(group));
    while demo.app.stories.as_ref().unwrap().creator.as_ref().unwrap().row != FormRow::Send {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    demo.until_shown("Choose where it goes");
    assert!(Demo::story_text(&demo.app, "Trail closed").is_none());
}

#[test]
fn a_photo_story_posts_from_a_file_to_a_group() {
    let mut demo = Demo::start();
    let scratch = tempfile::tempdir().unwrap();
    let photo = scratch.path().join("ridge.png");
    image::RgbaImage::from_pixel(90, 160, image::Rgba([30, 90, 160, 255])).save(&photo).unwrap();
    let text = scratch.path().join("notes.txt");
    std::fs::write(&text, "not a picture").unwrap();
    demo.open_stories();
    demo.key(KeyCode::Char('p'));
    demo.until_shown("Photo or video story");
    // The group with a story up is offered (Desktop's `getGroupStories`).
    let screen = demo.until_shown("Saturday hikes");
    assert!(screen.contains("Group story ·"), "{screen}");
    let pick_group = |demo: &mut Demo| {
        while !matches!(demo.app.stories.as_ref().unwrap().creator.as_ref().unwrap().row, crate::app::stories::FormRow::Target(crate::app::stories::Target::Group(_))) {
            demo.key(KeyCode::Down);
        }
        demo.key(KeyCode::Char(' '));
        while demo.app.stories.as_ref().unwrap().creator.as_ref().unwrap().row != crate::app::stories::FormRow::Send {
            demo.key(KeyCode::Down);
        }
    };
    // A file that's no photo or video is refused in Desktop's words.
    demo.type_text(text.to_str().unwrap());
    pick_group(&mut demo);
    demo.key(KeyCode::Enter);
    demo.until_shown("A story can be a photo or a video.");
    // Back to the file's row, for the photo.
    demo.key(KeyCode::Tab);
    demo.app.handle(Msg::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));
    demo.type_text(photo.to_str().unwrap());
    demo.key(KeyCode::Down);
    demo.type_text("Ridge at noon");
    while demo.app.stories.as_ref().unwrap().creator.as_ref().unwrap().row != crate::app::stories::FormRow::Send {
        demo.key(KeyCode::Down);
    }
    demo.key(KeyCode::Enter);
    demo.until("the story to post", |app| Demo::story_text(app, "Ridge at noon").is_some_and(|s| s.author.is_none()));
    assert_eq!(demo.notice(), "Story sent");
    let story = Demo::story_text(&demo.app, "Ridge at noon").unwrap();
    assert!(story.group.is_some(), "to the group");
    let signal_store::StoryContent::Media { attachment, .. } = &story.content else { panic!("not a photo") };
    assert_eq!(attachment.content_type, "image/png");
}

#[test]
fn typing_in_a_box_doesnt_answer_a_ringing_call() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Yep, this morning");
    demo.key(KeyCode::Char('f'));
    demo.until_shown("Forward To");
    let leo = demo.app.open_conversation().unwrap().id.clone();
    let ringing = signal_backend::CallUpdate {
        conversation: leo,
        status: signal_backend::CallStatus::Ringing,
        video: false,
        incoming: true,
        remote_video: false,
        remote_audio: true,
        sharing: false,
        remote_sharing: false,
        group: false,
        participants: Vec::new(),
        ringer: None,
        raised_hands: Vec::new(),
        local_demux_id: None,
        link: None,
    };
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(Some(ringing.clone()))));
    assert!(demo.app.ringing());
    // "ava" in the forward search: neither answers nor declines.
    demo.type_text("ava");
    assert!(demo.app.ringing(), "still ringing");
    assert!(matches!(&demo.app.overlay, Some(crate::actions::Overlay::Forward { search, .. }) if search.query() == "ava"));
    // Nor a message action's letter in the timeline (d deletes there).
    demo.key(KeyCode::Esc);
    assert_eq!(demo.app.focus, crate::app::Focus::Timeline);
    demo.key(KeyCode::Char('d'));
    assert!(demo.app.ringing(), "still ringing");
    // Nor in the chat list's search, open as it comes in.
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(None)));
    demo.key(KeyCode::Esc);
    demo.app.focus = crate::app::Focus::Chats;
    demo.key(KeyCode::Char('/'));
    assert!(demo.app.search.is_some());
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(Some(ringing))));
    demo.type_text("dave");
    assert!(demo.app.ringing(), "still ringing");
    assert_eq!(demo.app.search.as_ref().unwrap().query(), "dave");
}

#[test]
fn a_settings_read_from_before_a_change_doesnt_undo_it() {
    use crate::app::settings::Item;
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let before = demo.app.prefs.bell;
    // Opening reads them; the change comes before that read is handled.
    run(&mut demo, "/settings");
    settings_to(&mut demo, Item::Bell);
    demo.key(KeyCode::Enter);
    assert_eq!(demo.app.prefs.bell, !before);
    settle(&mut demo);
    settle(&mut demo);
    assert_eq!(demo.app.prefs.bell, !before, "the older read is dropped");
    // And a read begun after it, behind its write, agrees.
    demo.key(KeyCode::Esc);
    run(&mut demo, "/settings");
    settle(&mut demo);
    assert_eq!(demo.app.prefs.bell, !before);
}

#[test]
fn the_time_format_follows_the_guis_setting() {
    use crate::app::settings::Item;
    use chrono::TimeZone as _;
    use signal_backend::time_format::{HourCycle, SETTING_TIME_FORMAT, TimeFormat};
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    let sent: Vec<i64> = demo.app.chat.as_ref().unwrap().messages.iter().map(|m| m.sent_at).collect();
    let times = |cycle: HourCycle| -> Vec<String> {
        sent.iter().map(|at| format!("{} ", cycle.format(&chrono::Local.timestamp_millis_opt(*at).single().unwrap()))).collect()
    };
    // System, then the GUI's next choices: 12-hour, then 24-hour.
    let step = |demo: &mut Demo, want: TimeFormat| {
        run(demo, "/settings");
        settings_to(demo, Item::TimeFormat);
        demo.key(KeyCode::Enter);
        assert_eq!(demo.app.prefs.time_format, want);
        demo.until_shown(want.label());
        demo.key(KeyCode::Esc);
    };
    step(&mut demo, TimeFormat::Hour12);
    let screen = demo.draw();
    let shown = times(HourCycle::H12).iter().position(|t| screen.contains(t.as_str()));
    let Some(ix) = shown else { panic!("no 12-hour time: {screen}") };
    step(&mut demo, TimeFormat::Hour24);
    let screen = demo.draw();
    assert!(screen.contains(times(HourCycle::H24)[ix].as_str()) && !screen.contains(times(HourCycle::H12)[ix].as_str()), "{screen}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while stored(&demo, SETTING_TIME_FORMAT).as_deref() != Some("Prefer24") {
        assert!(Instant::now() < deadline, "the time format never saved");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_custom_default_timer_steps_to_its_neighbours() {
    use crate::app::settings::Item;
    const DAY: u32 = 24 * 60 * 60;
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    run(&mut demo, "/settings");
    settle(&mut demo);
    settings_to(&mut demo, Item::Timer);
    // Three days, set in the app's Custom time: forward is a day, back a week.
    demo.app.prefs.universal_timer = 3 * DAY;
    demo.key(KeyCode::Right);
    assert_eq!(demo.app.prefs.universal_timer, DAY);
    demo.app.prefs.universal_timer = 3 * DAY;
    demo.key(KeyCode::Char('-'));
    assert_eq!(demo.app.prefs.universal_timer, 7 * DAY);
    // Longer than every choice: back is Off, forward four weeks.
    demo.app.prefs.universal_timer = 60 * DAY;
    demo.key(KeyCode::Char('-'));
    assert_eq!(demo.app.prefs.universal_timer, 0);
    demo.app.prefs.universal_timer = 60 * DAY;
    demo.key(KeyCode::Right);
    assert_eq!(demo.app.prefs.universal_timer, 28 * DAY);
    // Shorter than every choice: forward wraps to Off, back is 30 seconds.
    demo.app.prefs.universal_timer = 10;
    demo.key(KeyCode::Right);
    assert_eq!(demo.app.prefs.universal_timer, 0);
    demo.app.prefs.universal_timer = 10;
    demo.key(KeyCode::Char('-'));
    assert_eq!(demo.app.prefs.universal_timer, 30);
}

#[test]
fn a_box_takes_ctrl_c_and_pastes_rather_than_the_composer_behind_it() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    run(&mut demo, "/sticker");
    assert!(demo.app.sticker_picker.is_some());
    // A paste goes nowhere, not into the hidden composer.
    demo.app.handle(Msg::Term(TermEvent::Paste("my password".into())));
    assert!(demo.app.input.is_empty());
    // Ctrl-C closes the box, as Esc does, rather than quitting.
    demo.ctrl('c');
    assert!(demo.app.sticker_picker.is_none());
    assert!(!demo.app.quit);
}

/// The screen's rows, and which have the list's highlight under `x`.
fn rows_and_highlight(demo: &mut Demo, x: u16) -> (Vec<String>, Vec<usize>) {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, &mut demo.app)).unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..buffer.area.height).map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>()).collect();
    let lit = (0..buffer.area.height)
        .filter(|&y| matches!(buffer[(x, y)].bg, c if c == crate::ui::HIGHLIGHT || c == crate::ui::HIGHLIGHT_UNFOCUSED))
        .map(usize::from)
        .collect();
    (rows, lit)
}

#[test]
fn pinned_chats_sit_under_their_own_header() {
    let mut demo = Demo::start();
    let pinned: Vec<String> = demo.app.conversations.iter().take_while(|c| c.pinned).map(|c| c.title.clone()).collect();
    assert_eq!(pinned.len(), 2, "the demo pins two");
    let first_unpinned = demo.app.conversations[pinned.len()].title.clone();
    let (rows, _) = rows_and_highlight(&mut demo, 14);
    // Below the list's border, which has its own " Chats " title.
    let find = |text: &str| rows.iter().skip(1).position(|row| row.contains(text)).unwrap_or_else(|| panic!("no {text:?}:\n{}", rows.join("\n")));
    let (header, chats) = (find(" Pinned "), find("│ Chats "));
    assert!(header < find(&pinned[0]) && find(&pinned[1]) < chats && chats < find(&first_unpinned), "{}", rows.join("\n"));
    // The highlight stays on the cursor's chat, past both headers.
    demo.app.focus = crate::app::Focus::Chats;
    for _ in 0..pinned.len() {
        demo.key(KeyCode::Down);
    }
    assert_eq!(demo.app.listed()[demo.app.cursor].title, first_unpinned);
    let (rows, lit) = rows_and_highlight(&mut demo, 14);
    assert!(lit.iter().any(|&y| rows[y].contains(&first_unpinned)), "{lit:?}\n{}", rows.join("\n"));
}

fn click(demo: &mut Demo, tab: crate::app::RailTab) {
    demo.draw();
    let (area, _) = *demo.app.rail_hits.iter().find(|(_, t)| *t == tab).unwrap_or_else(|| panic!("no {tab:?} on the rail"));
    let mouse = ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::Down(ratatui::crossterm::event::MouseButton::Left),
        column: area.x + 1,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    };
    demo.app.handle(Msg::Term(TermEvent::Mouse(mouse)));
}

#[test]
fn the_rail_switches_between_chats_calls_stories_and_settings() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    // Its badge counts as the GUI's does.
    if let Some(chat) = demo.app.conversations.iter_mut().find(|c| !c.muted && !c.blocked && !c.left) {
        chat.unread_count = 7;
    }
    // The inbox's only, as the GUI's tab counts.
    if let Some(chat) = demo.app.archived.first_mut() {
        chat.unread_count = 40;
        chat.muted = false;
    }
    let unread: u32 = demo.app.conversations.iter().map(signal_backend::chat_actions::badge_count).sum();
    let screen = demo.draw();
    let rail: Vec<String> = screen.lines().map(|row| row.chars().take(10).collect()).collect();
    assert!(rail.iter().any(|cells| cells.split_whitespace().eq(["Chats", unread.to_string().as_str()])), "{unread}: {rail:?}");
    assert_eq!(demo.app.rail_tab(), RailTab::Chats);

    click(&mut demo, RailTab::Calls);
    assert_eq!(demo.app.rail_tab(), RailTab::Calls);
    click(&mut demo, RailTab::Settings);
    assert_eq!(demo.app.rail_tab(), RailTab::Settings);
    assert!(demo.app.panel.is_none(), "the calls closed");
    click(&mut demo, RailTab::Stories);
    assert_eq!(demo.app.rail_tab(), RailTab::Stories);
    assert!(demo.app.settings.is_none());
    click(&mut demo, RailTab::Chats);
    assert!(demo.app.stories.is_none() && demo.app.settings.is_none() && demo.app.panel.is_none());
    assert_eq!(demo.app.focus, crate::app::Focus::Chats);

    // Not from under a dialog.
    demo.open_loaded("Leo Martin");
    demo.select("Yep, this morning");
    demo.key(KeyCode::Char('f'));
    demo.until_shown("Forward To");
    click(&mut demo, RailTab::Settings);
    assert!(demo.app.settings.is_none() && demo.app.overlay.is_some());
}

#[test]
fn the_terminal_hears_of_calls_and_new_messages() {
    use crate::app::status::State;
    use signal_backend::notifications::NotificationSetting;
    let mut demo = Demo::start();
    assert_eq!(demo.app.status().state, State::Idle);
    assert!(demo.app.messages_status().is_none());

    // A ringing call waits on us, named as notifications name people.
    let leo = demo.app.conversations.iter().find(|c| c.title == "Leo Martin").unwrap().id.clone();
    let ringing = signal_backend::CallUpdate {
        conversation: leo,
        status: signal_backend::CallStatus::Ringing,
        video: true,
        incoming: true,
        remote_video: false,
        remote_audio: true,
        sharing: false,
        remote_sharing: false,
        group: false,
        participants: Vec::new(),
        ringer: None,
        raised_hands: Vec::new(),
        local_demux_id: None,
        link: None,
    };
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(Some(ringing))));
    let status = demo.app.status();
    assert_eq!((status.state, status.msg.as_deref()), (State::Blocked, Some("Incoming video call from Leo Martin")));
    set_prefs(&mut demo, |p| p.content = NotificationSetting::NoNameOrMessage);
    assert_eq!(demo.app.status().msg.as_deref(), Some("Incoming video call"));
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(None)));
    assert_eq!(demo.app.status().state, State::Idle);

    // New messages are done work, until a key says we're back; the text
    // is the notification's.
    let ana = newest_in(&demo, "Ana Souza");
    arrive(&mut demo, &ana, false);
    arrive(&mut demo, &ana, false);
    demo.until("two unseen", |app| app.notify.unseen.as_ref().is_some_and(|u| u.count == 2));
    let report = demo.app.messages_status().unwrap();
    assert_eq!((report.state, report.msg.as_deref()), (State::Done, Some("2 new messages. Newest: Signal: New Message")));
    demo.key(KeyCode::F(1));
    demo.key(KeyCode::F(1));
    assert!(demo.app.messages_status().is_none());

    // Not with notifications off.
    set_prefs(&mut demo, |p| p.content = NotificationSetting::Off);
    arrive(&mut demo, &ana, false);
    settle(&mut demo);
    assert!(demo.app.messages_status().is_none());
}

#[test]
fn the_pointer_passing_over_doesnt_see_new_messages() {
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};
    let mut demo = Demo::start();
    let ana = newest_in(&demo, "Ana Souza");
    arrive(&mut demo, &ana, false);
    demo.until("unseen", |app| app.notify.unseen.is_some());
    let moved = MouseEvent { kind: MouseEventKind::Moved, column: 50, row: 10, modifiers: KeyModifiers::NONE };
    demo.app.handle(Msg::Term(TermEvent::Mouse(moved)));
    assert!(demo.app.messages_status().is_some());
    demo.app.handle(Msg::Term(TermEvent::Mouse(MouseEvent { kind: MouseEventKind::ScrollDown, ..moved })));
    assert!(demo.app.messages_status().is_none());
}

#[test]
fn the_rails_boxes_leave_it_in_view_on_a_narrow_screen() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    for tab in [RailTab::Calls, RailTab::Stories, RailTab::Later, RailTab::Settings] {
        demo.app.show_tab(tab);
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &mut demo.app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        // Every tab still drawn where a click finds it.
        for (area, hit) in demo.app.rail_hits.clone() {
            let label: String = (area.x..area.x + area.width).map(|x| buffer[(x, area.y)].symbol().to_owned()).collect();
            assert!(label.trim_start().starts_with(hit.label()), "{tab:?} covers {hit:?}: {label:?}");
        }
        assert_eq!(demo.app.rail_hits.len(), 5);
        demo.app.show_tab(RailTab::Chats);
    }
}

#[test]
fn the_keys_reach_the_rail_and_come_back() {
    use crate::app::{Focus, RailTab};
    let mut demo = Demo::start();
    demo.draw();
    demo.app.focus = Focus::Chats;
    demo.key(KeyCode::Char('h'));
    assert_eq!(demo.app.focus, Focus::Rail);
    // Down the rail, each tab shown as it's reached, the keys staying.
    for tab in [RailTab::Calls, RailTab::Stories, RailTab::Later, RailTab::Settings] {
        demo.key(KeyCode::Char('j'));
        demo.draw();
        assert_eq!((demo.app.rail_tab(), demo.app.focus), (tab, Focus::Rail));
    }
    demo.key(KeyCode::Down);
    assert_eq!(demo.app.rail_tab(), RailTab::Settings, "the last stays");
    // Into Stories' list, and back out with ←.
    demo.key(KeyCode::Up);
    demo.key(KeyCode::Up);
    demo.key(KeyCode::Char('l'));
    assert_eq!((demo.app.rail_tab(), demo.app.focus), (RailTab::Stories, Focus::Chats));
    demo.draw();
    demo.key(KeyCode::Left);
    assert_eq!(demo.app.focus, Focus::Rail);
    // From the calls too, then up to the chats.
    demo.key(KeyCode::Up);
    demo.key(KeyCode::Enter);
    assert_eq!((demo.app.rail_tab(), demo.app.focus), (RailTab::Calls, Focus::Chats));
    demo.draw();
    demo.key(KeyCode::Char('h'));
    demo.key(KeyCode::Char('k'));
    demo.key(KeyCode::Right);
    assert_eq!((demo.app.rail_tab(), demo.app.focus), (RailTab::Chats, Focus::Chats));
    assert!(demo.app.panel.is_none() && demo.app.stories.is_none());

    // Without the rail, ← stays in the list.
    let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, &mut demo.app)).unwrap();
    assert!(demo.app.rail_hits.is_empty());
    demo.key(KeyCode::Char('h'));
    assert_eq!(demo.app.focus, Focus::Chats);
}

#[test]
fn calls_and_stories_take_the_chat_lists_place() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    // Where the list's title sits: right of the rail.
    let list_title = |screen: &str| screen.lines().next().unwrap_or_default().chars().skip(11).take(12).collect::<String>();
    demo.app.show_tab(RailTab::Stories);
    let screen = demo.until_shown("Choose a story to view it");
    assert!(list_title(&screen).contains("Stories"), "{screen}");
    assert!(!screen.contains("Leo Martin"), "the chat isn't beside it: {screen}");
    demo.app.show_tab(RailTab::Calls);
    let screen = demo.until_shown("Missed voice call");
    assert!(list_title(&screen).contains("Calls"), "{screen}");
    assert!(screen.contains("c clear history"), "the keys beside it: {screen}");
}

#[test]
fn messages_saved_for_later_open_in_their_chat_and_can_be_done_and_removed() {
    use crate::app::{Focus, RailTab};
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Yep, this morning");
    let id = demo.selected().unwrap().id;
    demo.key(KeyCode::Char('b'));
    demo.until("saved", |app| app.is_saved(id));
    assert_eq!(demo.app.later_in_progress(), 1);
    // The menu offers taking it off again.
    let message = demo.selected().unwrap().clone();
    assert!(demo.app.actions(&message).contains(&crate::actions::Action::RemoveFromLater));
    // The rail's badge.
    let screen = demo.draw();
    assert!(screen.lines().any(|row| row.chars().take(10).collect::<String>().split_whitespace().eq(["Later", "1"])), "{screen}");

    // In the list, it opens in its chat, at the message.
    demo.open_loaded("Ana Souza");
    demo.command("/later");
    assert_eq!((demo.app.rail_tab(), demo.app.focus), (RailTab::Later, Focus::Chats));
    let screen = demo.until_shown("Later · In progress (1)");
    assert!(screen.contains("Leo Martin") && screen.contains("Yep, this morning"), "{screen}");
    demo.key(KeyCode::Enter);
    demo.until("its chat", |app| app.chat.as_ref().is_some_and(|c| c.found == Some(id)));
    assert_eq!((demo.app.rail_tab(), demo.app.focus), (RailTab::Later, Focus::Composer));

    // Done, it moves to Completed; cleared, it's gone.
    demo.key(KeyCode::Tab);
    assert_eq!(demo.app.focus, Focus::Chats);
    demo.key(KeyCode::Char('d'));
    demo.until("done", |app| app.saved.list.iter().any(|s| s.message.id == id && s.done()));
    assert_eq!(demo.app.later_in_progress(), 0);
    demo.until_shown("Nothing saved for later");
    demo.key(KeyCode::Char('c'));
    demo.until_shown("Later · Completed (1)");
    demo.key(KeyCode::Char('X'));
    demo.until("cleared", |app| app.saved.list.is_empty());
    demo.key(KeyCode::Esc);
    assert_eq!(demo.app.rail_tab(), RailTab::Chats);
}

#[test]
fn a_call_link_made_under_another_tab_shows_the_calls() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    demo.app.show_tab(RailTab::Stories);
    // The link comes back while Stories shows: the Calls tab takes over.
    demo.app.handle(Msg::Backend(signal_backend::Event::CallLinkCreated("room".into())));
    assert_eq!(demo.app.rail_tab(), RailTab::Calls);
    assert!(demo.app.stories.is_none());
    demo.app.show_tab(RailTab::Later);
    assert_eq!(demo.app.rail_tab(), RailTab::Later);
    assert!(demo.app.panel.is_none());
    // q leaves Later as it leaves Calls and Stories, rather than quitting.
    demo.app.focus = crate::app::Focus::Chats;
    demo.key(KeyCode::Char('q'));
    assert_eq!(demo.app.rail_tab(), RailTab::Chats);
    assert!(!demo.app.quit);
}

#[test]
fn a_chat_behind_calls_or_stories_isnt_in_front() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    demo.open_loaded("Ana Souza");
    assert!(demo.app.chat_on_screen());
    demo.app.show_tab(RailTab::Calls);
    assert!(!demo.app.chat_on_screen());
    // A message to it notifies, as one to a chat not shown does.
    let ana = newest_in(&demo, "Ana Souza");
    arrive(&mut demo, &ana, false);
    demo.until("unseen", |app| app.notify.unseen.is_some());
    demo.app.show_tab(RailTab::Stories);
    assert!(!demo.app.chat_on_screen());
    demo.app.show_tab(RailTab::Later);
    assert!(demo.app.chat_on_screen(), "Later shows it beside the list");
}

#[test]
fn a_ringing_call_leaves_the_later_lists_letters_alone() {
    use crate::app::{Focus, RailTab};
    let mut demo = Demo::start();
    demo.app.show_tab(RailTab::Later);
    assert_eq!(demo.app.focus, Focus::Chats);
    let leo = demo.chat("Leo Martin").unwrap().id;
    let ringing = signal_backend::CallUpdate {
        conversation: leo,
        status: signal_backend::CallStatus::Ringing,
        video: false,
        incoming: true,
        remote_video: false,
        remote_audio: true,
        sharing: false,
        remote_sharing: false,
        group: false,
        participants: Vec::new(),
        ringer: None,
        raised_hands: Vec::new(),
        local_demux_id: None,
        link: None,
    };
    demo.app.handle(Msg::Backend(signal_backend::Event::Call(Some(ringing))));
    demo.key(KeyCode::Char('d'));
    settle(&mut demo);
    assert!(demo.app.ringing(), "d is the list's, not a decline");
    demo.key(KeyCode::Char('c'));
    assert!(demo.app.later.as_ref().is_some_and(|l| l.completed));
    // And the ringing box says so.
    let screen = demo.draw();
    assert!(screen.contains(" ^A  Answer") && screen.contains(" ^D  Decline"), "{screen}");
}

#[test]
fn settings_go_back_to_the_rail_as_every_tab_does() {
    use crate::app::{Focus, RailTab};
    let mut demo = Demo::start();
    demo.app.show_tab(RailTab::Settings);
    demo.draw();
    let before = demo.app.prefs.clone();
    demo.key(KeyCode::Char('h'));
    assert_eq!(demo.app.focus, Focus::Rail);
    assert_eq!(format!("{:?}", demo.app.prefs), format!("{before:?}"), "nothing changed");
    demo.key(KeyCode::Char('k'));
    assert_eq!(demo.app.rail_tab(), RailTab::Later);
}

#[test]
fn a_tab_shown_mid_search_ends_the_search() {
    let mut demo = Demo::start();
    demo.app.focus = crate::app::Focus::Chats;
    demo.key(KeyCode::Char('/'));
    assert!(demo.app.search.is_some());
    demo.app.show_tab(crate::app::RailTab::Later);
    assert!(demo.app.search.is_none());
}

#[test]
fn a_deleted_message_leaves_the_later_list() {
    let mut demo = Demo::start();
    demo.open_loaded("Leo Martin");
    demo.select("Yep, this morning");
    let id = demo.selected().unwrap().id;
    demo.key(KeyCode::Char('b'));
    demo.until("saved", |app| app.is_saved(id));
    demo.app.backend().send(signal_backend::Command::DeleteForMe { message_ids: vec![id] });
    demo.until("gone", |app| !app.is_saved(id));
}

#[test]
fn new_messages_read_elsewhere_leave_the_terminals_status() {
    let mut demo = Demo::start();
    let ana = newest_in(&demo, "Ana Souza");
    arrive(&mut demo, &ana, false);
    demo.until("unseen", |app| app.notify.unseen.is_some());
    // Another chat's reload keeps it: Ana's is still unread.
    settle(&mut demo);
    assert!(demo.app.messages_status().is_some());
    // Read on the phone: the read sync's reload drops it, no key needed.
    demo.app.backend().send(signal_backend::Command::MarkRead { conversation: ana.0.clone() });
    demo.until("forgotten", |app| app.notify.unseen.is_none());
}

#[test]
fn a_groups_end_stays_in_the_status_until_a_key() {
    use signal_store::{GroupNotice, Notice};
    let mut demo = Demo::start();
    let (group, _) = newest_in(&demo, "Saturday hikes 🥾");
    let db = demo.app.backend().db().clone();
    let chat = group.clone();
    let notice = Notice::Group { by: Some("someone".into()), change: GroupNotice::Ended { delete_data: false } };
    let at = chrono::Utc::now().timestamp_millis();
    let insert = demo.app.backend().spawn(async move { db.insert_notice(&chat, at, &notice).await.unwrap().unwrap() });
    let message_id = futures::executor::block_on(insert);
    demo.app.backend().send(signal_backend::Command::MarkRead { conversation: group.clone() });
    settle(&mut demo);
    demo.app.handle(Msg::Backend(signal_backend::Event::GroupGone { conversation: group, message_id }));
    demo.until("the notification", |app| app.notify.unseen.as_ref().is_some_and(|u| u.newest.contains("ended the group")));
    // The chat's read already, and a reload doesn't take it as seen.
    demo.app.handle(Msg::Backend(signal_backend::Event::ConversationsChanged));
    settle(&mut demo);
    settle(&mut demo);
    assert!(demo.app.messages_status().is_some());
    demo.key(KeyCode::Down);
    assert!(demo.app.notify.unseen.is_none());
}

#[test]
fn a_question_gone_from_view_doesnt_hold_the_rail() {
    use crate::app::RailTab;
    let mut demo = Demo::start();
    demo.app.show_tab(RailTab::Settings);
    let item = demo.app.settings.as_ref().unwrap().item();
    demo.app.settings.as_mut().unwrap().asked = Some((item, "Sure?", Instant::now()));
    click(&mut demo, RailTab::Chats);
    assert_eq!(demo.app.rail_tab(), RailTab::Settings, "held while the question shows");
    demo.app.settings.as_mut().unwrap().asked = Some((item, "Sure?", Instant::now() - Duration::from_secs(7)));
    click(&mut demo, RailTab::Chats);
    assert_eq!(demo.app.rail_tab(), RailTab::Chats);
}

#[test]
fn a_chat_list_read_from_before_a_message_doesnt_unsee_it() {
    let mut demo = Demo::start();
    let ana = newest_in(&demo, "Ana Souza");
    // A read started before the message, with Ana's chat read in it.
    let mut inbox = demo.app.conversations.clone();
    for chat in &mut inbox {
        chat.unread_count = 0;
        chat.marked_unread = false;
    }
    demo.app.last_load = Some(Instant::now());
    arrive(&mut demo, &ana, false);
    demo.until("unseen", |app| app.notify.unseen.is_some());
    let (archived, unverified) = (demo.app.archived.clone(), demo.app.unverified.clone());
    demo.app.handle(Msg::Conversations(Ok((inbox, archived, unverified))));
    assert!(demo.app.messages_status().is_some());
}
