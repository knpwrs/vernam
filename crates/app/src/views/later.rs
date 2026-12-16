//! The Later tab: messages saved for later, as Slack's "Later" keeps them
//! (Signal Desktop has nothing like it). Any message can be saved from its
//! menu ("Save for Later"); the list shows what's in progress or what's
//! been marked done, and a click opens the message in its chat beside the
//! list. The list stays in this account's database (`signal_store::saved`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, FontWeight, Render, SharedString, Subscription, Window, div, px};
use signal_store::{ConversationId, Direction, SavedMessage};

use crate::state::{AppEvent, AppState};
use crate::theme::Palette;
use crate::views::common::{conversation_avatar, short_timestamp};

/// Which saved messages the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    InProgress,
    Completed,
}

pub struct LaterPane {
    state: Entity<AppState>,
    pub filter: Filter,
    /// The message last opened from the list.
    selected: Option<i64>,
    /// The row under the pointer, which shows its buttons.
    hovered: Option<i64>,
    _subscriptions: Vec<Subscription>,
}

impl LaterPane {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&state, |_, _, event: &AppEvent, cx| {
            if matches!(event, AppEvent::SavedChanged | AppEvent::ConversationsChanged) {
                cx.notify();
            }
        })];
        Self { state, filter: Filter::default(), selected: None, hovered: None, _subscriptions: subscriptions }
    }

    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    /// The saved messages the filter shows, most recently saved first (done
    /// ones most recently done first).
    pub fn rows<'a>(&self, state: &'a AppState) -> Vec<&'a SavedMessage> {
        let mut rows: Vec<&SavedMessage> =
            state.saved.iter().filter(|s| s.done() == (self.filter == Filter::Completed)).collect();
        if self.filter == Filter::Completed {
            rows.sort_by_key(|s| std::cmp::Reverse(s.completed_at));
        }
        rows
    }

    fn open(&mut self, chat: ConversationId, message_id: i64, cx: &mut Context<Self>) {
        self.selected = Some(message_id);
        self.state.update(cx, |state, cx| state.jump_to(chat, message_id, cx));
        cx.notify();
    }
}

/// Who sent it: "You", or their name.
fn author(saved: &SavedMessage, state: &AppState) -> Option<String> {
    let message = &saved.message;
    if message.notice.is_some() {
        return None;
    }
    if message.direction == Direction::Outgoing || message.author.is_none() {
        return Some("You".into());
    }
    let sid = message.author.as_deref()?;
    Some(
        state
            .conversation(&ConversationId::direct(sid))
            .map(|c| c.title.clone())
            .or_else(|| message.author_name.clone())
            .unwrap_or_else(|| "Unknown".into()),
    )
}

/// The message's text on one line, or what it is, as the chat list says
/// it for a poll, a shared contact or a payment.
fn preview(saved: &SavedMessage, author: Option<&str>, chat: Option<&str>, state: &AppState) -> String {
    let message = &saved.message;
    let name = |sid: &str| state.conversation(&ConversationId::direct(sid)).map(|c| c.title.clone()).unwrap_or_else(|| "Unknown".into());
    match (&message.notice, &message.poll, &message.content) {
        (Some(notice), _, _) => {
            let me = state.account.as_ref().map_or("", |a| a.aci.as_str());
            let admin = state.conversation(&message.conversation_id).is_some_and(|c| signal_backend::group_actions::we_are_admin(c, me));
            signal_backend::notice_text::chat_notice_text(notice, admin, name)
        }
        _ if message.deleted || message.view_once.is_some() => crate::views::conversation::message_preview(message),
        (None, Some(poll), _) => signal_store::poll_preview(&poll.question),
        (None, None, Some(content)) => {
            let sender = (message.direction == Direction::Incoming).then_some(author.unwrap_or("Unknown contact"));
            signal_store::content_preview(content, sender, chat)
        }
        (None, None, None) => crate::views::conversation::message_preview(message),
    }
}

fn filter_button(
    id: &'static str,
    label: String,
    on: bool,
    palette: Palette,
    cx: &mut Context<LaterPane>,
    filter: Filter,
) -> impl IntoElement {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .px_3()
        .py_1()
        .rounded_full()
        .text_sm()
        .cursor_pointer()
        .when(on, |d| d.bg(palette.row_selected).font_weight(FontWeight::SEMIBOLD))
        .when(!on, |d| d.text_color(palette.text_secondary).hover(|d| d.bg(palette.row_hover)))
        .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
        .child(label)
}

fn row_button(id: SharedString, icon: IconName, tooltip: &'static str, palette: Palette) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .p_1()
        .rounded_full()
        .cursor_pointer()
        .hover(|d| d.bg(palette.row_selected))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx))
        .child(Icon::new(icon).size_4().text_color(palette.text))
}

impl Render for LaterPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let state = self.state.read(cx);
        let collapsed = state.nav_collapsed;
        let in_progress = state.later_in_progress();
        let completed = state.saved.len() - in_progress;
        let completed_view = self.filter == Filter::Completed;
        let rows: Vec<(SavedMessage, Option<signal_store::Conversation>, Option<String>, String)> = self
            .rows(state)
            .into_iter()
            .map(|s| {
                let chat = state.conversation(&s.message.conversation_id).cloned();
                let author = author(s, state);
                let text = preview(s, author.as_deref(), chat.as_ref().map(|c| c.title.as_str()), state);
                (s.clone(), chat, author, text)
            })
            .collect();
        let (empty_title, empty_subtitle) = if completed_view {
            ("No completed items", "Messages you mark done appear here.")
        } else {
            ("Nothing saved for later", "Right-click any message and choose Save for Later to keep it here.")
        };
        let (selected, hovered) = (self.selected, self.hovered);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.sidebar)
            .text_color(palette.text)
            .child(
                div()
                    .h(px(52.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_3()
                    .when(collapsed, |d| d.mt(crate::views::common::title_bar_inset(window)))
                    .pl(px(16.))
                    .when(collapsed, |d| d.child(crate::views::nav::show_tabs_button(&self.state, palette, cx)))
                    .child(div().flex_1().text_lg().font_weight(FontWeight::SEMIBOLD).child("Later"))
                    .when(completed_view && completed > 0, |d| {
                        let state = self.state.clone();
                        d.child(
                            row_button("later-clear-completed".into(), IconName::Trash, "Remove all completed", palette)
                                .rounded_md()
                                .on_click(move |_, _, cx| state.update(cx, |s, cx| s.clear_later_done(cx))),
                        )
                    }),
            )
            .child(
                div()
                    .px_3()
                    .pb_2()
                    .flex()
                    .gap_1()
                    .child(filter_button(
                        "later-in-progress",
                        format!("In progress · {in_progress}"),
                        !completed_view,
                        palette,
                        cx,
                        Filter::InProgress,
                    ))
                    .child(filter_button("later-completed", format!("Completed · {completed}"), completed_view, palette, cx, Filter::Completed)),
            )
            .child(
                div()
                    .id("later-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(rows.is_empty(), |d| {
                        d.child(
                            div()
                                .px_4()
                                .py_8()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .text_center()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(empty_title))
                                .child(div().text_sm().text_color(palette.text_secondary).child(empty_subtitle)),
                        )
                    })
                    .children(rows.into_iter().map(|(saved, chat, author, preview)| {
                        let id = saved.message.id;
                        let done = saved.done();
                        let chat_id = saved.message.conversation_id.clone();
                        let title = chat.as_ref().map(|c| c.title.clone()).unwrap_or_else(|| "Unknown chat".into());
                        let avatar = match &chat {
                            Some(chat) => conversation_avatar(chat, px(40.)),
                            None => crate::views::common::avatar("?", 0, px(40.)).into_any_element(),
                        };
                        let text = match author {
                            Some(author) => format!("{author}: {preview}"),
                            None => preview,
                        };
                        let key = SharedString::from(format!("later-{id}"));
                        let (toggle_state, remove_state, menu_state) = (self.state.clone(), self.state.clone(), self.state.clone());
                        div()
                            .id(key.clone())
                            .debug_selector({
                                let key = key.clone();
                                move || key.to_string()
                            })
                            .relative()
                            .mx_2()
                            .px(px(10.))
                            .py_2()
                            .flex()
                            .items_center()
                            .gap_3()
                            .rounded(px(10.))
                            .cursor_pointer()
                            .when(selected == Some(id), |d| d.bg(palette.row_selected))
                            .hover(|d| d.bg(palette.row_hover))
                            .on_click(cx.listener(move |this, _, _, cx| this.open(chat_id.clone(), id, cx)))
                            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                if *over {
                                    this.hovered = Some(id);
                                } else if this.hovered == Some(id) {
                                    this.hovered = None;
                                }
                                cx.notify();
                            }))
                            .context_menu(move |menu, _, _| {
                                let (toggle, remove) = (menu_state.clone(), menu_state.clone());
                                menu.item(
                                    PopupMenuItem::new(if done { "Move to In progress" } else { "Mark complete" })
                                        .icon(if done { IconName::RotateCcw } else { IconName::Check })
                                        .on_click(move |_, _, cx| toggle.update(cx, |s, cx| s.set_later_done(id, !done, cx))),
                                )
                                .item(
                                    PopupMenuItem::new("Remove from Later")
                                        .icon(IconName::BookmarkX)
                                        .on_click(move |_, _, cx| remove.update(cx, |s, cx| s.remove_from_later(id, cx))),
                                )
                            })
                            .child(avatar)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_baseline()
                                            .gap_2()
                                            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(palette.text_secondary)
                                                    .child(short_timestamp(saved.message.sent_at)),
                                            ),
                                    )
                                    .child(div().text_sm().text_color(palette.text_secondary).line_clamp(2).child(text)),
                            )
                            // Shown on hover, as Slack's row actions. They float over the
                            // time, on the row's hover color, so the text doesn't reflow.
                            .when(hovered == Some(id), |d| d.child(
                                div()
                                    .absolute()
                                    .top(px(6.))
                                    .right(px(6.))
                                    .flex()
                                    .rounded_full()
                                    .bg(palette.row_hover)
                                    .child(
                                        row_button(
                                            format!("later-toggle-{id}").into(),
                                            if done { IconName::RotateCcw } else { IconName::Check },
                                            if done { "Move to In progress" } else { "Mark complete" },
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            toggle_state.update(cx, |s, cx| s.set_later_done(id, !done, cx));
                                        }),
                                    )
                                    .child(
                                        row_button(format!("later-remove-{id}").into(), IconName::BookmarkX, "Remove from Later", palette)
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                remove_state.update(cx, |s, cx| s.remove_from_later(id, cx));
                                            }),
                                    ),
                            ))
                    })),
            )
    }
}

/// Beside the list when no chat is open.
pub fn render_placeholder(palette: Palette) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.background)
        .text_color(palette.text_secondary)
        .child("Select a saved message to see it in its chat")
}

#[cfg(test)]
mod tests {
    use signal_backend::Command;

    use crate::state::NavTab;
    use crate::views::test_support::{click_at, demo_root, shows, wait};

    use super::*;

    #[gpui_kit::test]
    fn saved_messages_open_in_their_chat_and_can_be_done_and_removed(cx: &mut gpui_kit::TestAppContext) {
        let (backend, state, mut vcx, _dir) = demo_root(cx);
        wait(&mut vcx, "the chats", &mut |cx| state.read_with(cx, |s, _| !s.conversations.is_empty()));
        // Two messages of the first chat that has some (the demo's).
        let db = backend.db().clone();
        let chats: Vec<ConversationId> = state.read_with(&vcx, |s, _| s.conversations.iter().map(|c| c.id.clone()).collect());
        let (chat, messages) = futures::executor::block_on(backend.spawn(async move {
            for chat in chats {
                let messages = db.messages(&chat, None, 50).await?;
                let texts: Vec<_> = messages.into_iter().filter(|m| m.notice.is_none() && !m.deleted && !m.body.is_empty()).collect();
                if texts.len() >= 2 {
                    return Ok::<_, signal_store::Error>(Some((chat, texts)));
                }
            }
            Ok(None)
        }))
        .unwrap()
        .expect("a demo chat with two messages");
        let (first, second) = (messages[0].id, messages[1].id);
        state.update(&mut vcx, |s, cx| {
            s.save_for_later(first, cx);
            s.save_for_later(second, cx);
            s.set_tab(NavTab::Later, cx);
        });
        wait(&mut vcx, "both saved", &mut |cx| state.read_with(cx, |s, _| s.is_saved(first) && s.is_saved(second)));
        assert!(shows(&mut vcx, "nav-later"));
        assert_eq!(state.read_with(&vcx, |s, _| s.later_in_progress()), 2, "the tab's badge");
        let first_row: &'static str = format!("later-{first}").leak();
        let second_row: &'static str = format!("later-{second}").leak();
        wait(&mut vcx, "the rows", &mut |cx| cx.debug_bounds(first_row).is_some() && cx.debug_bounds(second_row).is_some());

        // A click opens it in its chat, beside the list.
        click_at(&mut vcx, first_row);
        wait(&mut vcx, "its chat", &mut |cx| state.read_with(cx, |s, _| s.selected.as_ref() == Some(&chat)));
        assert_eq!(state.read_with(&vcx, |s, _| s.tab), NavTab::Later);
        let message_row: &'static str = format!("row-{first}").leak();
        wait(&mut vcx, "the message beside the list", &mut |cx| cx.debug_bounds(message_row).is_some());

        // Done (from the buttons shown on hover), it moves to Completed;
        // cleared, it's gone.
        let at = vcx.debug_bounds(first_row).unwrap().center();
        vcx.simulate_mouse_move(at, None, gpui_kit::Modifiers::none());
        let toggle: &'static str = format!("later-toggle-{first}").leak();
        wait(&mut vcx, "the row's buttons", &mut |cx| cx.debug_bounds(toggle).is_some());
        click_at(&mut vcx, toggle);
        wait(&mut vcx, "done", &mut |cx| state.read_with(cx, |s, _| s.saved.iter().any(|m| m.message.id == first && m.done())));
        assert!(!shows(&mut vcx, first_row), "not in progress any more");
        assert_eq!(state.read_with(&vcx, |s, _| s.later_in_progress()), 1, "a done one leaves the badge");
        click_at(&mut vcx, "later-completed");
        wait(&mut vcx, "the completed row", &mut |cx| cx.debug_bounds(first_row).is_some());
        click_at(&mut vcx, "later-clear-completed");
        wait(&mut vcx, "cleared", &mut |cx| state.read_with(cx, |s, _| !s.is_saved(first)));

        // Deleted, a saved message leaves the list.
        state.read_with(&vcx, |s, _| s.send(Command::DeleteForMe { message_ids: vec![second] }));
        wait(&mut vcx, "the deleted one gone", &mut |cx| state.read_with(cx, |s, _| s.saved.is_empty()));
        backend.shutdown();
    }
}
