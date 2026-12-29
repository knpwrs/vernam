//! Helpers for headless UI tests against the demo backend.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, Task, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use signal_backend::{Backend, Config};

use crate::state::AppState;

/// The window (and its view) that `open` starts opening, once it's open:
/// gpui opens windows asynchronously.
pub fn opened<V: 'static>(
    cx: &mut TestAppContext,
    open: impl FnOnce(&mut App) -> Task<anyhow::Result<(AnyWindowHandle, Entity<V>)>>,
) -> (AnyWindowHandle, Entity<V>) {
    let opening = cx.update(open);
    cx.foreground_executor().block_test(opening).unwrap()
}

/// Polls `done` (redrawing between tries) for up to a few seconds.
pub fn wait(cx: &mut VisualTestContext, what: &str, done: &mut dyn FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..400 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// Clicks a button by its id, once it's drawn.
pub fn press(cx: &mut VisualTestContext, id: &'static str) {
    for _ in 0..300 {
        let found = cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        });
        if found {
            cx.update(|window, cx| window.click(id, cx));
            cx.run_until_parked();
            return;
        }
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("no button {id}");
}

/// Presses and releases a key: a focused button or switch acts on the
/// release, which `simulate_keystrokes` doesn't send.
pub fn tap(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui_kit::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui_kit::KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
    cx.simulate_event(gpui_kit::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// Whether an element marked with `debug_selector` is drawn.
pub fn shows(cx: &mut VisualTestContext, what: &'static str) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(what).is_some()
}

/// Whether what's `popup` wide is painted over the dialog that's `dialog`
/// wide: bounds and clicks don't tell what covers what.
pub fn painted_over_dialog(cx: &mut VisualTestContext, popup: f32, dialog: f32) -> bool {
    let mut over = None;
    wait(cx, "the popup and the dialog to be painted", &mut |cx| {
        // The dialog fades in, and the test clock only moves when told.
        cx.executor().advance_clock(std::time::Duration::from_millis(100));
        over = cx.update(|window, _| {
            let (quads, scale) = (window.painted_quads(), window.scale_factor());
            let wide = |width: f32| move |q: &gpui_kit::Quad| (q.bounds.size.width.as_f32() - width * scale).abs() < 1.;
            Some(quads.iter().position(wide(popup))? > quads.iter().rposition(wide(dialog))?)
        });
        over.is_some()
    });
    over.unwrap()
}

/// Clicks the middle of an element marked with `debug_selector`.
pub fn click_at(cx: &mut VisualTestContext, what: &'static str) {
    wait(cx, what, &mut |cx| cx.debug_bounds(what).is_some());
    let at = cx.debug_bounds(what).unwrap().center();
    cx.simulate_click(at, gpui_kit::Modifiers::none());
    cx.run_until_parked();
}

/// [`demo`] with the whole app's window (the root view, which shows the
/// viewers).
pub fn demo_root(cx: &mut TestAppContext) -> (Backend, Entity<AppState>, VisualTestContext, tempfile::TempDir) {
    let (backend, state, dir) = demo_state(cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds { origin: Default::default(), size: size(px(1000.), px(800.)) })),
        ..Default::default()
    };
    let (window, _root) = opened(cx, |cx| {
        let state = state.clone();
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| crate::views::root::RootView::new(state, window, cx)))
    });
    let cx = VisualTestContext::from_window(window, cx);
    (backend, state, cx, dir)
}

/// The demo backend with its events pumped into the app state.
fn demo_state(cx: &mut TestAppContext) -> (Backend, Entity<AppState>, tempfile::TempDir) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let config = Config { data_dir: dir.path().to_owned(), db_key: [7; 32], device_name: "test".into(), demo: true, former_data_dirs: Vec::new(), call_lines: Default::default() };
    let (backend, mut events) = Backend::start(config).unwrap();
    let state = cx.update(|cx| crate::state::new_state(backend.clone(), cx));
    cx.update(|cx| {
        use futures::StreamExt as _;
        let state = state.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = events.next().await {
                state.update(cx, |state, cx| state.handle(event, cx));
            }
        })
        .detach();
    });
    (backend, state, dir)
}

/// The demo backend with its events pumped into the app state as
/// `main.rs` does, and a window (the chat list) to open dialogs in.
pub fn demo(cx: &mut TestAppContext) -> (Backend, Entity<AppState>, VisualTestContext, tempfile::TempDir) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let config = Config { data_dir: dir.path().to_owned(), db_key: [7; 32], device_name: "test".into(), demo: true, former_data_dirs: Vec::new(), call_lines: Default::default() };
    let (backend, mut events) = Backend::start(config).unwrap();
    let state = cx.update(|cx| crate::state::new_state(backend.clone(), cx));
    cx.update(|cx| {
        use futures::StreamExt as _;
        let state = state.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = events.next().await {
                state.update(cx, |state, cx| state.handle(event, cx));
            }
        })
        .detach();
    });
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds { origin: Default::default(), size: size(px(800.), px(900.)) })),
        ..Default::default()
    };
    let (window, _sidebar) = opened(cx, |cx| {
        let state = state.clone();
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| crate::views::sidebar::Sidebar::new(state, window, cx)))
    });
    let cx = VisualTestContext::from_window(window, cx);
    (backend, state, cx, dir)
}

/// Replaces an input's text as typing does (so it sends its change events).
pub fn type_into(cx: &mut VisualTestContext, input: &Entity<gpui_kit::component::input::InputState>, text: &str) {
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-a backspace");
    if !text.is_empty() {
        cx.simulate_input(text);
    }
    cx.run_until_parked();
    // Past any pause after typing (the test clock only moves when told).
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
}
