//! Removing someone from a group and ending a group, either of which can
//! also delete the group's messages on other people's devices (Desktop's
//! "super remove": `RemoveGroupMemberConfirmationDialog`,
//! `ConversationDetailsActions`).

use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, Window, div};
use signal_backend::{Command, group_actions};
use signal_store::{Conversation, ConversationId};

use crate::state::AppState;
use crate::views::message_request::{Choice, Run, confirm, notify, text_body};

/// Runs `then` with those of `people` who can't all delete a group's
/// messages (`group_actions::unable_to_delete`), loading the profiles it
/// hadn't read.
fn unable_to_delete(
    state: &Entity<AppState>,
    people: Vec<String>,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(Vec<String>, &mut Window, &mut App) + 'static,
) {
    let backend = state.read(cx).backend.clone();
    let db = backend.db().clone();
    let read = backend.spawn(async move { group_actions::unable_to_delete(&db, people).await });
    let state = state.clone();
    window
        .spawn(cx, async move |cx| {
            let unable = read.await;
            let _ = cx.update(|window, cx| {
                for service_id in unable.to_load {
                    state.read(cx).send(Command::LoadProfile { service_id });
                }
                then(unable.people, window, cx);
            });
        })
        .detach();
}

/// Desktop's `RemoveGroupMemberConfirmationDialog`.
pub fn confirm_remove(state: Entity<AppState>, group: ConversationId, member: String, name: &str, window: &mut Window, cx: &mut App) {
    let chat = state.read(cx).conversation(&group).cloned();
    let with_link = chat.as_ref().is_some_and(|c| c.group_state.link.is_some());
    let group_name = chat.map(|c| c.title).unwrap_or_default();
    let asked = group_actions::remove_member(name, with_link);
    let remove = |delete_data: bool| -> Run {
        let (state, group, member) = (state.clone(), group.clone(), member.clone());
        Rc::new(move |_, cx| {
            state.read(cx).send(Command::RemoveFromGroup { conversation: group.clone(), service_id: member.clone(), delete_data })
        })
    };
    let mut choices = Vec::new();
    if state.read(cx).remote_config().group_super_remove_send() {
        let (state, member, name, remove) = (state.clone(), member.clone(), name.to_owned(), remove(true));
        let run: Run = Rc::new(move |window, cx| {
            let (state, member, remove) = (state.clone(), member.clone(), remove.clone());
            let run: Run = Rc::new(move |window, cx| {
                let remove = remove.clone();
                unable_to_delete(&state, vec![member.clone()], window, cx, move |unable, window, cx| {
                    if unable.is_empty() {
                        remove(window, cx);
                    } else {
                        notify(window, cx, group_actions::DELETE_UNAVAILABLE);
                    }
                });
            });
            let asked = group_actions::remove_and_delete(&name, &group_name);
            confirm(
                window,
                cx,
                Some(asked.title),
                text_body(asked.body),
                vec![Choice { id: "remove-and-delete-confirm", label: asked.ok.into(), danger: true, run }],
            );
        });
        choices.push(Choice { id: "remove-and-delete", label: "Remove and delete messages".into(), danger: true, run });
    }
    choices.push(Choice { id: "remove-confirm", label: asked.ok.into(), danger: true, run: remove(false) });
    confirm(window, cx, Some(asked.title), text_body(asked.body), choices);
}

/// Desktop's confirmations before ending a group: what it means, then
/// whether you're sure; or, to delete its messages too, what that deletes,
/// then who it can't be done for.
pub fn confirm_end(state: Entity<AppState>, chat: Conversation, window: &mut Window, cx: &mut App) {
    let end = |delete_data: bool| -> Run {
        let (state, id) = (state.clone(), chat.id.clone());
        Rc::new(move |_, cx| state.read(cx).send(Command::EndGroup { conversation: id.clone(), delete_data }))
    };
    let [first, second] = group_actions::end_group(&chat.title);
    let mut choices = Vec::new();
    if state.read(cx).remote_config().group_super_remove_send() {
        let (state, chat, end) = (state.clone(), chat.clone(), end(true));
        let run: Run = Rc::new(move |window, cx| confirm_end_and_delete(&state, &chat, end.clone(), window, cx));
        choices.push(Choice { id: "end-and-delete", label: "End group and delete messages".into(), danger: true, run });
    }
    let end = end(false);
    let sure: Run = Rc::new(move |window, cx| {
        confirm(
            window,
            cx,
            Some(second.title.clone()),
            text_body(second.body.clone()),
            vec![Choice { id: "end-confirm", label: second.ok.into(), danger: true, run: end.clone() }],
        );
    });
    choices.push(Choice { id: "end-group", label: first.ok.into(), danger: true, run: sure });
    confirm(window, cx, Some(first.title), text_body(first.body), choices);
}

fn confirm_end_and_delete(state: &Entity<AppState>, chat: &Conversation, end: Run, window: &mut Window, cx: &mut App) {
    let asked = group_actions::end_and_delete(&chat.title);
    let (state, chat) = (state.clone(), chat.clone());
    let run: Run = Rc::new(move |window, cx| {
        let (state_after, chat, end) = (state.clone(), chat.clone(), end.clone());
        unable_to_delete(&state, chat.members.clone(), window, cx, move |unable, window, cx| {
            if unable.is_empty() {
                end(window, cx);
            } else {
                some_unable(state_after, chat, unable, end, window, cx);
            }
        });
    });
    confirm(
        window,
        cx,
        Some(asked.title),
        text_body(asked.body),
        vec![Choice { id: "end-and-delete-confirm", label: asked.ok.into(), danger: true, run }],
    );
}

/// Who can't delete the group's messages: us first, then by name.
fn some_unable(state: Entity<AppState>, chat: Conversation, unable: Vec<String>, end: Run, window: &mut Window, cx: &mut App) {
    let me = state.read(cx).account.as_ref().map(|a| a.aci.clone()).unwrap_or_default();
    let names = crate::views::group_admin::load_names(&state, unable.clone(), cx);
    let asked = group_actions::some_cannot_delete();
    let asked_body = asked.body;
    let body = Rc::new(move |cx: &App| {
        let names = names.read(cx);
        let people = group_actions::unable_names(&unable, &me, |sid| names.get(sid).cloned().unwrap_or_else(|| "Unknown".into()));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(asked_body.clone())
            .child(
                div()
                    .id("end-unable")
                    .debug_selector(|| "end-unable".into())
                    .max_h(gpui_kit::px(200.))
                    .overflow_y_scroll()
                    .children(people.into_iter().map(|name| div().py_1().child(name))),
            )
            .into_any_element()
    });
    // Desktop's Cancel goes back to the first dialog.
    let back: Run = Rc::new(move |window, cx| confirm_end(state.clone(), chat.clone(), window, cx));
    crate::views::message_request::confirm_or(
        window,
        cx,
        Some(asked.title),
        body,
        vec![Choice { id: "end-delete-anyway", label: asked.ok.into(), danger: true, run: end }],
        Some(back),
    );
}
