//! A group's settings, as the GUI's group settings show them
//! (`views::chat_settings` and `views::group_admin`, after Desktop's
//! `ConversationDetails`): `/group` opens a box of its link, permissions,
//! members (admins marked), requests and invitations, whose keys make or
//! revoke admins, remove members, answer requests, revoke invitations and
//! change the link and permissions; and commands rename the group, change
//! its description, add people, leave it, end it, and join one by its
//! link. Which of these we may do, and how each asks first, is
//! `signal_backend::group_actions`, which the GUI reads too.

use std::collections::{HashMap, HashSet};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use signal_backend::group_actions::{self as actions, PermissionKind, SizeAlert};
use signal_backend::group_admin::LinkChange;
use signal_backend::{Command, Event};
use signal_store::{Conversation, ConversationId, ConversationKind, DirectoryEntry};

use super::App;
use crate::panel::{self, Kind, Row, Target, View};

impl App {
    pub(super) fn group_command(&mut self, name: &str, rest: &str) -> Option<bool> {
        let done = match name {
            "group" => self.open_group(None),
            "rename" => self.rename(rest),
            "description" => self.describe(rest),
            "add" => self.add_members(rest),
            "leave" => self.leave(),
            "endgroup" if rest.trim() == "delete" => self.end_group_and_delete(),
            "endgroup" => self.end_group(),
            "link" => self.group_link(rest),
            "permissions" => self.permissions(rest),
            _ => return None,
        };
        Some(done)
    }

    pub(super) fn me(&self) -> String {
        self.our_aci.clone().unwrap_or_default()
    }

    /// Someone's name: their chat's title, or as the open chat or the box
    /// looked them up; "Unknown" as in the GUI.
    pub(super) fn name_of(&self, sid: &str, looked_up: &HashMap<String, String>) -> String {
        self.titles
            .get(sid)
            .or_else(|| self.chat.as_ref().and_then(|chat| chat.names.get(sid)))
            .or_else(|| looked_up.get(sid))
            .cloned()
            .unwrap_or_else(|| "Unknown".to_owned())
    }

    /// The open chat when it's a group, or says why not.
    fn open_group_chat(&mut self) -> Option<Conversation> {
        match self.open_conversation().cloned() {
            Some(chat) if chat.kind == ConversationKind::Group => Some(chat),
            Some(_) => {
                self.say("This isn't a group");
                None
            }
            None => {
                self.say("Open a group first");
                None
            }
        }
    }

    /// `/group`: its settings in a box, the row `at` chosen.
    fn open_group(&mut self, at: Option<Target>) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        // The people the open chat's names don't cover: who asked to
        // join, who's invited and who invited them.
        let g = &chat.group_state;
        let wanted: Vec<String> = g
            .requests
            .iter()
            .map(|r| r.aci.clone())
            .chain(g.invites.iter().flat_map(|i| [i.service_id.clone(), i.by.clone()]))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let conversation = chat.id.clone();
        self.open_panel(Kind::Group { conversation: conversation.clone(), names: HashMap::new() });
        if let Some(at) = at
            && let Some(view) = self.panel_view(80)
            && let Some(index) = view.rows.iter().filter_map(|row| row.target.as_ref()).position(|t| *t == at)
            && let Some(panel) = self.panel.as_mut()
        {
            panel.cursor = index;
        }
        // As the GUI does when a group's details open.
        self.send(Command::RefreshGroup { conversation: conversation.clone() });
        if !wanted.is_empty() {
            let db = self.backend.db().clone();
            self.query_then(async move { db.display_names(&wanted).await.unwrap_or_default() }, move |app, found| {
                if let Some(panel) = app.panel.as_mut()
                    && let Kind::Group { conversation: open, names } = &mut panel.kind
                    && *open == conversation
                {
                    names.extend(found);
                }
            });
        }
        true
    }

    /// The group box's rows.
    pub(super) fn group_view(&self, id: &ConversationId, looked_up: &HashMap<String, String>, width: usize) -> Option<View> {
        let chat = self.conversation(id)?;
        let me = self.me();
        let admin = actions::we_are_admin(chat, &me);
        let in_group = actions::in_group(chat);
        let name = |sid: &str| self.name_of(sid, looked_up);
        let muted = panel::muted();
        let accent = Style::default().fg(Color::Cyan);
        let mut rows = Vec::new();
        if chat.ended {
            rows.push(Row::text("This group has ended", Style::default().fg(Color::Yellow)));
        }
        if let Some(description) = chat.description.as_deref().filter(|d| !d.trim().is_empty()) {
            rows.extend(panel::paragraph(description, width, muted));
        }
        if actions::shows_link(chat, &me) {
            rows.push(Row::blank());
            rows.push(Row::heading("Group link"));
            let state = match &chat.group_state.link {
                Some(link) if link.approval => format!("On · {}", actions::APPROVAL_TITLE.to_lowercase()),
                Some(_) => "On".to_owned(),
                None => "Off".to_owned(),
            };
            rows.push(Row::choice(Line::from(state), Target::GroupLink));
            if let Some(link) = &chat.group_state.link {
                rows.extend(panel::paragraph(&link.url, width, muted));
            }
        }
        if admin {
            rows.push(Row::blank());
            rows.push(Row::heading("Permissions"));
            for kind in PermissionKind::ALL {
                let (title, _) = kind.text();
                let line = Line::from(vec![Span::raw(format!("{title}: ")), Span::styled(actions::access_label(kind.admins_only(chat)), accent)]);
                rows.push(Row::choice(line, Target::Permission(kind)));
            }
        }
        rows.push(Row::blank());
        rows.push(Row::heading(format!("Members ({})", chat.members.len())));
        let mut members: Vec<(String, String)> = chat.members.iter().map(|sid| (sid.clone(), if *sid == me { "You".to_owned() } else { name(sid) })).collect();
        // Us first, then by name.
        members.sort_by_key(|(sid, name)| (*sid != me, name.to_lowercase()));
        for (sid, title) in members {
            let mut spans = vec![Span::raw(title)];
            if let Some(label) = chat.member_labels.get(&sid) {
                let text = match &label.emoji {
                    Some(emoji) => format!("{emoji} {}", label.text),
                    None => label.text.clone(),
                };
                spans.push(Span::styled(format!("  {text}"), muted));
            }
            if chat.admins.contains(&sid) {
                spans.push(Span::styled("  Admin", accent));
            }
            rows.push(Row::choice(Line::from(spans), Target::Member(sid)));
        }
        let g = &chat.group_state;
        if in_group {
            rows.push(Row::blank());
            rows.push(Row::heading(format!("Requests ({})", g.requests.len())));
            for request in &g.requests {
                rows.push(Row::choice(Line::from(name(&request.aci)), Target::Request(request.aci.clone())));
            }
            if admin || !g.requests.is_empty() {
                rows.extend(panel::paragraph(&actions::requests_info(&chat.title), width, muted));
            }
            rows.push(Row::blank());
            rows.push(Row::heading(format!("Invites ({})", g.invites.len())));
            let ours: Vec<&str> = g.invites.iter().filter(|i| i.by == me).map(|i| i.service_id.as_str()).collect();
            if !ours.is_empty() {
                rows.push(Row::text("Invited by you", muted));
                for sid in ours {
                    rows.push(Row::choice(Line::from(name(sid)), Target::Invite(vec![sid.to_owned()])));
                }
            }
            let others = actions::invites_by_others(&g.invites, &me);
            if !others.is_empty() {
                rows.push(Row::text("Invited by others", muted));
                for (by, invitees) in others {
                    let line = Line::from(vec![Span::raw(name(&by)), Span::styled(format!("  Invited {}", invitees.len()), muted)]);
                    rows.push(Row::choice(line, Target::Invite(invitees)));
                }
            }
            rows.extend(panel::paragraph(actions::INVITES_INFO, width, muted));
        }
        let cursor = self.panel.as_ref().map_or(0, |p| p.cursor);
        let chosen = rows.iter().filter_map(|row| row.target.as_ref()).nth(cursor).or_else(|| rows.iter().filter_map(|row| row.target.as_ref()).last());
        let hint = match chosen {
            Some(Target::Member(sid)) if *sid == me => "Esc close".to_owned(),
            Some(Target::Member(sid)) if actions::can_manage_member(chat, &me, sid) => {
                let admin = if chat.admins.contains(sid) { "a remove as admin" } else { "a make admin" };
                let delete = if self.backend.remote_config().group_super_remove_send() { " · d remove and delete messages" } else { "" };
                format!("Enter message · s safety number · {admin} · r remove{delete} · Esc close")
            }
            Some(Target::Member(_)) => "Enter message · s safety number · Esc close".to_owned(),
            Some(Target::Request(_)) if admin => "y approve · n deny · Esc close".to_owned(),
            Some(Target::Invite(_)) if admin => "r revoke · Esc close".to_owned(),
            Some(Target::GroupLink) if admin && g.link.is_some() => "o turn off · r reset · a approval · Esc close".to_owned(),
            Some(Target::GroupLink) if admin => "o turn on · Esc close".to_owned(),
            Some(Target::Permission(_)) => "Enter change · Esc close".to_owned(),
            _ => "Esc close".to_owned(),
        };
        // The link's QR code while it's chosen, for a phone to scan.
        let qr = match (chosen, &g.link) {
            (Some(Target::GroupLink), Some(link)) => crate::link::qr_lines(&link.url),
            _ => None,
        };
        Some(View { title: chat.title.clone(), rows, hint, footer: Vec::new(), qr })
    }

    /// A key in the group box, on `target`.
    pub(super) fn on_group_key(&mut self, id: ConversationId, key: char, target: Option<Target>) {
        let Some(chat) = self.conversation(&id).cloned() else { return };
        let Some(target) = target else { return };
        let me = self.me();
        let admin = actions::we_are_admin(&chat, &me);
        let looked_up = match self.panel.as_ref().map(|p| &p.kind) {
            Some(Kind::Group { names, .. }) => names.clone(),
            _ => HashMap::new(),
        };
        let with_link = chat.group_state.link.is_some();
        match (&target, key) {
            // The GUI's contact modal: message them, or their safety number.
            (Target::Member(sid), '\n') if *sid != me => {
                let title = self.name_of(sid, &looked_up);
                self.panel = None;
                self.start_conversation(DirectoryEntry { id: ConversationId::direct(sid), kind: ConversationKind::Direct, title, phone: None });
            }
            (Target::Member(sid), 's') if *sid != me => {
                let name = self.name_of(sid, &looked_up);
                self.open_safety(ConversationId::direct(sid), name);
            }
            (Target::Member(sid), 'a') if actions::can_manage_member(&chat, &me, sid) => {
                let is_admin = chat.admins.contains(sid);
                let asked = actions::toggle_admin(&self.name_of(sid, &looked_up), is_admin, actions::label_goes_with_admin(&chat, sid));
                if self.panel_confirmed('a', &target, &asked) {
                    self.send(Command::SetGroupAdmin { conversation: id, member: sid.clone(), admin: !is_admin });
                }
            }
            (Target::Member(sid), 'r') if actions::can_manage_member(&chat, &me, sid) => {
                let asked = actions::remove_member(&self.name_of(sid, &looked_up), with_link);
                if self.panel_confirmed('r', &target, &asked) {
                    self.send(Command::RemoveFromGroup { conversation: id, service_id: sid.clone(), delete_data: false });
                }
            }
            (Target::Member(sid), 'd') if actions::can_manage_member(&chat, &me, sid) && self.backend.remote_config().group_super_remove_send() => {
                let asked = actions::remove_and_delete(&self.name_of(sid, &looked_up), &chat.title);
                if self.panel_confirmed('d', &target, &asked) {
                    self.remove_and_delete(id, sid.clone());
                }
            }
            (Target::Request(sid), 'y' | 'n') if admin => {
                let approve = key == 'y';
                let asked = actions::answer_request(&self.name_of(sid, &looked_up), approve, with_link);
                if self.panel_confirmed(key, &target, &asked) {
                    self.send(Command::AnswerJoinRequest { conversation: id, member: sid.clone(), approve });
                }
            }
            (Target::Invite(invitees), 'r') if admin => {
                let by = chat.group_state.invites.iter().find(|i| Some(&i.service_id) == invitees.first()).map(|i| i.by.clone()).unwrap_or_default();
                let first = invitees.first().map(|sid| self.name_of(sid, &looked_up)).unwrap_or_default();
                let asked = actions::revoke_invites(&first, invitees.len(), &self.name_of(&by, &looked_up));
                if self.panel_confirmed('r', &target, &asked) {
                    self.send(Command::RevokeGroupInvites { conversation: id, invitees: invitees.clone() });
                }
            }
            // The GUI's switches don't ask; its reset does.
            (Target::GroupLink, 'o') if admin => {
                let change = if with_link { LinkChange::Off } else { LinkChange::On };
                self.send(Command::ChangeGroupLink { conversation: id, change });
            }
            (Target::GroupLink, 'a') if admin && with_link => {
                let approval = chat.group_state.link.as_ref().is_some_and(|l| l.approval);
                self.send(Command::ChangeGroupLink { conversation: id, change: LinkChange::Approval(!approval) });
            }
            (Target::GroupLink, 'r') if admin && with_link => {
                if self.panel_confirmed('r', &target, &actions::reset_link()) {
                    self.send(Command::ChangeGroupLink { conversation: id, change: LinkChange::Reset });
                }
            }
            (Target::Permission(kind), '\n') if admin => {
                let permission = kind.set(!kind.admins_only(&chat));
                self.send(Command::SetGroupPermission { conversation: id, permission });
            }
            _ => {}
        }
    }

    /// `/rename <name>`: the GUI's group name field.
    fn rename(&mut self, title: &str) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if !self.may_edit(&chat) {
            return true;
        }
        if title.is_empty() {
            self.say("/rename <new name>");
            return false;
        }
        if title == chat.title {
            self.say("That's the group's name already");
            return true;
        }
        self.send(Command::UpdateGroup { conversation: chat.id, title: Some(title.to_owned()), description: None });
        true
    }

    /// `/description [text]`: shows it, or sets it (`-` clears it).
    fn describe(&mut self, text: &str) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if text.is_empty() {
            let current = chat.description.as_deref().filter(|d| !d.trim().is_empty()).unwrap_or("none");
            self.say(format!("Description: {current} · /description <text> changes it, /description - clears it"));
            return false;
        }
        if !self.may_edit(&chat) {
            return true;
        }
        let description = if text == "-" { String::new() } else { text.to_owned() };
        if description == chat.description.clone().unwrap_or_default() {
            self.say("That's the description already");
            return true;
        }
        self.send(Command::UpdateGroup { conversation: chat.id, title: None, description: Some(description) });
        true
    }

    /// Whether we may change the group's details, or says why not.
    fn may_edit(&mut self, chat: &Conversation) -> bool {
        if actions::can_edit_details(chat) && !chat.ended {
            return true;
        }
        self.say(if !actions::in_group(chat) { "You're no longer in this group" } else { "Only admins can edit this group's details" });
        false
    }

    /// `/add <name>, <name>…`: the GUI's "Add members", picking people by
    /// name or number from those it offers (`AppDb::people`), within the
    /// group size limits. What can't be added is put back to fix.
    fn add_members(&mut self, names: &str) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if !actions::can_add_members(&chat) {
            self.say(if !actions::in_group(&chat) { "You're no longer in this group" } else { "Only admins can add members" });
            return true;
        }
        let wanted: Vec<String> = names.split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect();
        if wanted.is_empty() {
            self.say("/add <name or number>, <name or number>…");
            return false;
        }
        let db = self.backend.db().clone();
        let typed = format!("/add {names}");
        self.query_then(async move { db.people().await.map_err(|error| format!("{error:#}")) }, move |app, people| {
            let people = match people {
                Ok(people) => people,
                Err(error) => {
                    tracing::warn!(%error, "couldn't read the people to add");
                    return app.say("Couldn't read your contacts");
                }
            };
            match pick_people(&wanted, &people, &chat.members) {
                Ok(picked) => app.add_picked(&chat, picked),
                Err(why) => {
                    app.say(why);
                    if app.input.is_empty() {
                        app.input.set(&typed);
                    }
                }
            }
        });
        true
    }

    fn add_picked(&mut self, chat: &Conversation, picked: Vec<String>) {
        let config = self.backend.remote_config();
        let (recommended, hard) = (config.group_size_recommended(), config.group_size_hard_limit());
        // As the GUI's picker counts: who's in the group, and who's picked.
        let total = chat.members.len() + picked.len();
        if total > hard {
            let (title, body) = actions::size_alert(SizeAlert::Maximum, hard);
            return self.say(format!("{title}: {body}"));
        }
        if total >= recommended {
            let (title, body) = actions::size_alert(SizeAlert::Recommended, recommended);
            self.say(format!("{title}: {body}"));
        }
        self.send(Command::AddGroupMembers { conversation: chat.id.clone(), members: picked });
    }

    /// `/leave`, after the GUI's "Do you really want to leave?".
    fn leave(&mut self) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if !actions::in_group(&chat) {
            self.say(if chat.ended { "This group has ended" } else { "You're no longer in this group" });
            return true;
        }
        if !self.command_confirmed("leave", &actions::leave(), "Enter again to leave") {
            return false;
        }
        self.send(Command::LeaveGroup { conversation: chat.id });
        true
    }

    /// `/endgroup`, after the GUI's two confirmations.
    fn end_group(&mut self) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if !actions::can_end(&chat, &self.me(), &self.backend.remote_config()) {
            self.say(if !actions::in_group(&chat) { "You're no longer in this group" } else { "Only admins can end this group" });
            return true;
        }
        let [first, second] = actions::end_group(&chat.title);
        if self.command_asked("endgroup2") {
            if self.command_confirmed("endgroup2", &second, "Enter again to end the group") {
                self.send(Command::EndGroup { conversation: chat.id, delete_data: false });
                return true;
            }
            return false;
        }
        if self.command_confirmed("endgroup", &first, "Enter again to go on") {
            // The second question.
            self.command_confirmed("endgroup2", &second, "Enter again to end the group");
        }
        false
    }

    /// Those of `people` whose devices can't delete a group's messages,
    /// then `then` with them; profiles not read yet are asked for.
    fn unable_then(&mut self, people: Vec<String>, then: impl FnOnce(&mut App, Vec<String>) + Send + 'static) {
        let db = self.backend.db().clone();
        self.query_then(async move { actions::unable_to_delete(&db, people).await }, move |app, unable| {
            for service_id in unable.to_load {
                app.send(Command::LoadProfile { service_id });
            }
            then(app, unable.people);
        });
    }

    /// Removes someone and deletes the group's messages on their devices,
    /// or says they can't.
    fn remove_and_delete(&mut self, conversation: ConversationId, service_id: String) {
        self.unable_then(vec![service_id.clone()], move |app, unable| {
            if unable.is_empty() {
                app.send(Command::RemoveFromGroup { conversation, service_id, delete_data: true });
            } else {
                app.say(actions::DELETE_UNAVAILABLE);
            }
        });
    }

    /// `/endgroup delete`: ends it and deletes its messages on everyone's
    /// devices, asking first, and again where some can't.
    fn end_group_and_delete(&mut self) -> bool {
        const THEN: &str = "Enter again to end it and delete its messages";
        let Some(chat) = self.open_group_chat() else { return true };
        if !actions::can_end(&chat, &self.me(), &self.backend.remote_config()) {
            self.say(if !actions::in_group(&chat) { "You're no longer in this group" } else { "Only admins can end this group" });
            return true;
        }
        if !self.backend.remote_config().group_super_remove_send() {
            self.say("Deleting a group's messages for everyone isn't available yet: /endgroup ends it");
            return true;
        }
        // Who can't was shown already.
        if self.command_asked("endgroup-unable") {
            self.command_confirmed("endgroup-unable", &actions::some_cannot_delete(), THEN);
            self.send(Command::EndGroup { conversation: chat.id, delete_data: true });
            return true;
        }
        if !self.command_confirmed("endgroup-delete", &actions::end_and_delete(&chat.title), THEN) {
            return false;
        }
        let me = self.me();
        self.unable_then(chat.members.clone(), move |app, unable| {
            if unable.is_empty() {
                return app.send(Command::EndGroup { conversation: chat.id, delete_data: true });
            }
            // Asked about the chat that's open: not once another is.
            if app.chat.as_ref().is_none_or(|open| open.id != chat.id) {
                return;
            }
            let mut asked = actions::some_cannot_delete();
            let names = actions::unable_names(&unable, &me, |sid| app.name_of(sid, &HashMap::new()));
            // Who comes first: the status line cuts off what doesn't fit.
            asked.title = format!("{}: {}.", asked.title, names.join(", "));
            app.command_confirmed("endgroup-unable", &asked, THEN);
        });
        // The command stays typed, for Enter to answer what comes.
        false
    }

    /// `/link [on|off|reset|approval on|off]`: with nothing after it,
    /// the link in the group box (with its QR code where there's room).
    fn group_link(&mut self, change: &str) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        let me = self.me();
        if !actions::in_group(&chat) {
            self.say("You're no longer in this group");
            return true;
        }
        let admin = actions::we_are_admin(&chat, &me);
        if change.is_empty() {
            if !actions::shows_link(&chat, &me) {
                self.say("The group link is off, and only admins can turn it on");
                return true;
            }
            return self.open_group(Some(Target::GroupLink));
        }
        if !admin {
            self.say("Only admins can change the group link");
            return true;
        }
        let link = chat.group_state.link.as_ref();
        let words: Vec<&str> = change.split_whitespace().collect();
        let change = match words.as_slice() {
            ["on"] if link.is_some() => return self.said("The group link is on already"),
            ["on"] => LinkChange::On,
            ["off"] if link.is_none() => return self.said("The group link is off already"),
            ["off"] => LinkChange::Off,
            ["reset"] if link.is_none() => return self.said("Turn the group link on first (/link on)"),
            ["reset"] => {
                if !self.command_confirmed("link reset", &actions::reset_link(), "Enter again to reset it") {
                    return false;
                }
                LinkChange::Reset
            }
            ["approval", on @ ("on" | "off")] => match link {
                None => return self.said("Turn the group link on first (/link on)"),
                Some(link) if link.approval == (*on == "on") => return self.said(format!("Admin approval is {on} already")),
                Some(_) => LinkChange::Approval(*on == "on"),
            },
            _ => {
                self.say("/link, or /link on, off, reset, approval on or approval off");
                return false;
            }
        };
        self.send(Command::ChangeGroupLink { conversation: chat.id, change });
        true
    }

    /// Says `text`; the command's done.
    fn said(&mut self, text: impl Into<String>) -> bool {
        self.say(text);
        true
    }

    /// `/permissions [add|edit|send] [all|admins]`: with nothing after it,
    /// the permissions in the group box.
    fn permissions(&mut self, choice: &str) -> bool {
        let Some(chat) = self.open_group_chat() else { return true };
        if !actions::we_are_admin(&chat, &self.me()) {
            self.say("Only admins can change this group's permissions");
            return true;
        }
        if choice.is_empty() {
            return self.open_group(Some(Target::Permission(PermissionKind::AddMembers)));
        }
        let words: Vec<String> = choice.split_whitespace().map(str::to_lowercase).collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (kind, admins_only) = match words.as_slice() {
            [kind @ ("add" | "edit" | "send"), level @ ("all" | "admins")] => {
                let kind = match *kind {
                    "add" => PermissionKind::AddMembers,
                    "edit" => PermissionKind::EditInfo,
                    _ => PermissionKind::SendMessages,
                };
                (kind, *level == "admins")
            }
            _ => {
                self.say("/permissions add, edit or send, then all or admins");
                return false;
            }
        };
        if kind.admins_only(&chat) == admins_only {
            self.say(format!("{}: {} already", kind.text().0, actions::access_label(admins_only)));
            return true;
        }
        self.send(Command::SetGroupPermission { conversation: chat.id, permission: kind.set(admins_only) });
        true
    }

    /// A `signal.group` link given to `/join`: what it leads to, then
    /// (`/join` again while that shows) joining it, as the GUI's join
    /// dialog does.
    pub(super) fn join_group_link(&mut self, url: &str) -> bool {
        let previewed = self.extras.group_preview.as_ref().is_some_and(|(preview, at)| preview.url == url && at.elapsed() < super::NOTICE_SHOWN);
        if previewed {
            self.extras.group_preview = None;
            self.send(Command::JoinGroupLink { url: url.to_owned() });
            return true;
        }
        self.say("Opening the group link…");
        self.send(Command::OpenGroupLink { url: url.to_owned() });
        // Kept, so Enter again joins once it's read.
        false
    }

    pub(super) fn on_group_event(&mut self, event: Event) {
        match event {
            Event::GroupLinkPreview(preview) => {
                let (prompt, join) = actions::join_prompt(preview.approval);
                self.say(format!(
                    "{} · Group · {}. {prompt} Enter again to {}",
                    preview.title,
                    actions::member_count(preview.member_count),
                    join.to_lowercase()
                ));
                self.extras.group_preview = Some((preview, std::time::Instant::now()));
            }
            Event::GroupOpened { conversation, toast } => {
                if let Some(toast) = toast {
                    self.say(toast);
                }
                if self.conversation(&conversation).is_some() {
                    self.open_found_chat(conversation, None);
                } else {
                    self.pending_open = Some(conversation);
                    self.conversations_dirty = true;
                    self.last_load = None;
                }
            }
            Event::GroupLinkFailed { title, description } => {
                self.extras.group_preview = None;
                self.say([title, description].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": "));
            }
            _ => {}
        }
    }
}

/// The people `/add` names, from those the GUI's picker offers: each a
/// name (exactly, else the one whose name has it) or a number. Who's in
/// the group already isn't added again; anything unclear says why.
fn pick_people(wanted: &[String], people: &[DirectoryEntry], members: &[String]) -> Result<Vec<String>, String> {
    let mut picked: Vec<String> = Vec::new();
    for query in wanted {
        let needle = query.to_lowercase();
        let digits: String = query.chars().filter(char::is_ascii_digit).collect();
        let exact: Vec<&DirectoryEntry> = people.iter().filter(|p| p.title.to_lowercase() == needle).collect();
        let found = if exact.is_empty() {
            people
                .iter()
                .filter(|p| p.title.to_lowercase().contains(&needle) || (digits.len() >= 3 && p.phone.as_deref().is_some_and(|ph| ph.contains(&digits))))
                .collect()
        } else {
            exact
        };
        let person = match found.as_slice() {
            [] => return Err(format!("No one called {query} to add")),
            [one] => *one,
            more => {
                // With their numbers, which tell them apart.
                let names: Vec<String> = more
                    .iter()
                    .take(4)
                    .map(|p| match &p.phone {
                        Some(phone) => format!("{} ({phone})", p.title),
                        None => p.title.clone(),
                    })
                    .collect();
                return Err(format!("Which {query}? {}", names.join(", ")));
            }
        };
        let Some(sid) = person.id.as_direct() else { continue };
        if members.iter().any(|m| m == sid) {
            return Err(format!("{} is in the group already", person.title));
        }
        if !picked.iter().any(|p| p == sid) {
            picked.push(sid.to_owned());
        }
    }
    Ok(picked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(sid: &str, title: &str, phone: Option<&str>) -> DirectoryEntry {
        DirectoryEntry { id: ConversationId::direct(sid), kind: ConversationKind::Direct, title: title.into(), phone: phone.map(Into::into) }
    }

    #[test]
    fn add_picks_people_by_name_or_number() {
        let people = [person("a", "Ana Ruiz", Some("+15550001111")), person("b", "Leo Martin", None), person("c", "Leona", None)];
        let wanted = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(pick_people(&wanted(&["ana"]), &people, &[]), Ok(vec!["a".to_owned()]));
        // Exactly, before a name that has it.
        assert_eq!(pick_people(&wanted(&["leona"]), &people, &[]), Ok(vec!["c".to_owned()]));
        assert_eq!(pick_people(&wanted(&["555 0001"]), &people, &[]), Ok(vec!["a".to_owned()]));
        assert_eq!(pick_people(&wanted(&["leo"]), &people, &[]), Err("Which leo? Leo Martin, Leona".into()));
        assert_eq!(pick_people(&wanted(&["kim"]), &people, &[]), Err("No one called kim to add".into()));
        assert_eq!(pick_people(&wanted(&["ana"]), &people, &["a".into()]), Err("Ana Ruiz is in the group already".into()));
    }
}
