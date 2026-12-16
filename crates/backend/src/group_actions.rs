//! What a group's settings offer us and how they word their
//! confirmations, as Signal Desktop does (`ConversationDetails`,
//! `ContactModal`, `RemoveGroupMemberConfirmationDialog`,
//! `GroupV2Permissions`, `GroupLinkManagement`, `PendingInvites`,
//! `GroupV2JoinDialog`, `AddGroupMemberErrorDialog`): the app's dialogs and
//! the terminal app's commands both read them from here.

use signal_store::{Conversation, ConversationKind};

pub use crate::chat_actions::Confirmation;
use crate::group_admin::Permission;
use crate::remote_config::RemoteConfig;

/// Whether we're an admin of a group we're in.
pub fn we_are_admin(chat: &Conversation, me: &str) -> bool {
    !chat.left && !chat.ended && chat.admins.iter().any(|a| a == me)
}

/// Whether we're still in the group (not left, not ended): what most of
/// its settings need.
pub fn in_group(chat: &Conversation) -> bool {
    !chat.left && !chat.ended
}

/// Whether we may rename the group or change its description (Desktop's
/// `canEditGroupInfo`).
pub fn can_edit_details(chat: &Conversation) -> bool {
    chat.kind == ConversationKind::Group && chat.can_edit_info && !chat.left
}

/// Desktop's `canAddNewMembers`.
pub fn can_add_members(chat: &Conversation) -> bool {
    chat.can_add_members && in_group(chat)
}

/// Desktop's `canTerminateGroup`: admins, with `groupTerminate.send`.
pub fn can_end(chat: &Conversation, me: &str, config: &RemoteConfig) -> bool {
    in_group(chat) && chat.admins.iter().any(|a| a == me) && config.group_terminate_send()
}

/// Whether the group link's row shows: admins, or anyone while it's on.
pub fn shows_link(chat: &Conversation, me: &str) -> bool {
    in_group(chat) && (we_are_admin(chat, me) || chat.group_state.link.is_some())
}

/// Desktop's `canDoGroupAdminActions` for `member`: we're an admin, and
/// they're a member other than us.
pub fn can_manage_member(chat: &Conversation, me: &str, member: &str) -> bool {
    we_are_admin(chat, me) && member != me && chat.members.iter().any(|m| m == member)
}

/// Desktop's `buildModifyMemberRoleChange`: an admin's label goes with the
/// role when only admins may have labels.
pub fn label_goes_with_admin(chat: &Conversation, member: &str) -> bool {
    chat.admins.iter().any(|a| a == member) && chat.member_labels.contains_key(member) && chat.group_state.labels_admins_only
}

/// "Make admin" or "Remove as admin", asked first.
pub fn toggle_admin(name: &str, is_admin: bool, label_goes: bool) -> Confirmation {
    if is_admin {
        let mut body = format!("Remove {name} as group admin?");
        if label_goes {
            body.push_str(" This will also clear their member label.");
        }
        Confirmation { title: String::new(), body, ok: "Remove as admin" }
    } else {
        Confirmation { title: String::new(), body: format!("{name} will be able to edit this group and its members."), ok: "Make admin" }
    }
}

/// Desktop's `RemoveGroupMemberConfirmationDialog`.
pub fn remove_member(name: &str, with_link: bool) -> Confirmation {
    let body = if with_link {
        "They will be notified that you removed them from the group. They will not be able to rejoin via the group link."
    } else {
        "They will be notified that you removed them from the group."
    };
    Confirmation { title: format!("Remove “{name}” from the group?"), body: body.into(), ok: "Remove" }
}

/// The same dialog's "Remove and delete messages" (Desktop's "super
/// remove", commit f53f1eb3), with `groupSuperRemove.send`: what it deletes
/// on their devices.
pub fn remove_and_delete(name: &str, group: &str) -> Confirmation {
    Confirmation {
        title: format!("Remove “{name}” and delete group messages from their device?"),
        body: format!(
            "This will delete all messages, call logs, stories, and the member list from “{group}” on their device. The group name and who removed them will remain."
        ),
        ok: "Remove and delete messages",
    }
}

/// Said instead when their devices can't.
pub const DELETE_UNAVAILABLE: &str = "Delete messages is not available for this user.";

/// "Do you really want to leave?"
pub fn leave() -> Confirmation {
    Confirmation {
        title: "Do you really want to leave?".into(),
        body: "You will no longer be able to send or receive messages in this group.".into(),
        ok: "Leave",
    }
}

/// Desktop's two confirmations before ending a group
/// (`ConversationDetailsActions`): what it means, then whether you're sure.
pub fn end_group(title: &str) -> [Confirmation; 2] {
    [
        Confirmation {
            title: format!("End “{title}”?"),
            body: "Members will no longer be able to send messages or start calls in the group. They will be notified that you ended the group.".into(),
            ok: "End group",
        },
        Confirmation {
            title: format!("End “{title}”?"),
            body: "This will end the group permanently. Are you sure you want to proceed?".into(),
            ok: "End group",
        },
    ]
}

/// Ending the group and deleting its messages for everyone in it, with
/// `groupSuperRemove.send` (Desktop commit 2a8e00b8).
pub fn end_and_delete(title: &str) -> Confirmation {
    Confirmation {
        title: format!("End “{title}” and delete the group messages for everybody?"),
        body: "This will delete the group’s messages, call logs, stories, and member list for all members. The group name and who ended the group will remain.".into(),
        ok: "End group and delete messages",
    }
}

/// Asked after [`end_and_delete`] when some members' devices can't; their
/// names go with it.
pub fn some_cannot_delete() -> Confirmation {
    Confirmation {
        title: "Some members cannot delete messages".into(),
        body: "Delete messages is not available for some group members. Delete messages for everybody else?".into(),
        ok: "Delete messages anyway",
    }
}

/// Those unable to delete, as [`some_cannot_delete`] lists them: us first,
/// then by name.
pub fn unable_names(unable: &[String], me: &str, name: impl Fn(&str) -> String) -> Vec<String> {
    let mut people: Vec<(bool, String)> =
        unable.iter().map(|sid| if sid == me { (false, "You".to_owned()) } else { (true, name(sid)) }).collect();
    people.sort_by_cached_key(|(other, name)| (*other, name.to_lowercase()));
    people.into_iter().map(|(_, name)| name).collect()
}

/// How many members' profiles one question asks for, first of those whose
/// capability we've never read.
const PROFILES_ASKED: usize = 20;

/// Which of `people` have a device that can't delete a group's messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unable {
    /// By their profile's `adminRemoveAndDelete`; someone whose profile
    /// hasn't been read counts too, as in Desktop.
    pub people: Vec<String>,
    /// Those of them to load the profile of ([`crate::Command::LoadProfile`]),
    /// so a later try can go ahead: they may have updated since.
    pub to_load: Vec<String>,
}

pub async fn unable_to_delete(db: &signal_store::AppDb, people: Vec<String>) -> Unable {
    let known = db.settings_with_prefix(crate::SETTING_REMOVE_AND_DELETE).await.unwrap_or_default();
    sort_unable(&known.into_iter().collect(), people)
}

fn sort_unable(known: &std::collections::HashMap<String, String>, people: Vec<String>) -> Unable {
    let people: Vec<String> = people.into_iter().filter(|sid| known.get(sid).is_none_or(|v| v != "1")).collect();
    let (never, before): (Vec<_>, Vec<_>) = people.iter().cloned().partition(|sid| !known.contains_key(sid));
    Unable { people, to_load: never.into_iter().chain(before).take(PROFILES_ASKED).collect() }
}

/// The link's "Reset link".
pub fn reset_link() -> Confirmation {
    Confirmation {
        title: String::new(),
        body: "Are you sure you want to reset the group link? People will no longer be able to join the group using the current link.".into(),
        ok: "Reset link",
    }
}

/// The link's "Require admin approval" and what it means.
pub const APPROVAL_TITLE: &str = "Require admin approval";
pub const APPROVAL_INFO: &str = "Require an admin to approve new members joining via the group link";

/// Approving or turning down a request to join.
pub fn answer_request(name: &str, approve: bool, with_link: bool) -> Confirmation {
    if approve {
        Confirmation { title: String::new(), body: format!("Approve request from \"{name}\"?"), ok: "Approve Request" }
    } else if with_link {
        Confirmation {
            title: String::new(),
            body: format!("Deny request from \"{name}\"? They will not be able to request to join via the group link again."),
            ok: "Deny Request",
        }
    } else {
        Confirmation { title: String::new(), body: format!("Deny request from \"{name}\"?"), ok: "Deny Request" }
    }
}

/// Revoking invitations: one by name, or `count` sent by `by`.
pub fn revoke_invites(invitee: &str, count: usize, by: &str) -> Confirmation {
    let body = if count == 1 { format!("Revoke group invite for \"{invitee}\"?") } else { format!("Revoke {count} invites sent by \"{by}\"?") };
    Confirmation { title: String::new(), body, ok: "Revoke" }
}

/// What the requests list says under its rows.
pub fn requests_info(title: &str) -> String {
    format!("People on this list are attempting to join \"{title}\" via the group link.")
}

/// What the invitations list says under its rows.
pub const INVITES_INFO: &str =
    "Details about people invited to this group aren’t shown until they join. Invitees will only see messages after they join the group.";

/// Desktop's admin view of "Requests & invites": how many are waiting.
pub fn pending_count(chat: &Conversation) -> usize {
    chat.group_state.requests.len() + chat.group_state.invites.len()
}

/// Invitations sent by others, grouped by who sent them, in the order
/// they come (Desktop shows ours one by one, others' so).
pub fn invites_by_others(invites: &[signal_store::GroupInvite], me: &str) -> Vec<(String, Vec<String>)> {
    let mut by_inviter: Vec<(String, Vec<String>)> = Vec::new();
    for invite in invites.iter().filter(|i| i.by != me) {
        match by_inviter.iter_mut().find(|(by, _)| *by == invite.by) {
            Some((_, list)) => list.push(invite.service_id.clone()),
            None => by_inviter.push((invite.by.clone(), vec![invite.service_id.clone()])),
        }
    }
    by_inviter
}

/// One of Desktop's three permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    AddMembers,
    EditInfo,
    SendMessages,
}

impl PermissionKind {
    pub const ALL: [PermissionKind; 3] = [PermissionKind::AddMembers, PermissionKind::EditInfo, PermissionKind::SendMessages];

    /// Its title and what it means, in Desktop's words.
    pub fn text(self) -> (&'static str, &'static str) {
        match self {
            Self::AddMembers => ("Who can add members", "Choose who can add members to this group."),
            Self::EditInfo => (
                "Who can edit group info",
                "Choose who can edit group name, photo, description, disappearing messages timer, and pinned messages.",
            ),
            Self::SendMessages => ("Who can send messages", "Choose who can send messages to the group."),
        }
    }

    /// Whether only admins may, in `chat` now.
    pub fn admins_only(self, chat: &Conversation) -> bool {
        let g = &chat.group_state;
        match self {
            Self::AddMembers => g.members_admins_only,
            Self::EditInfo => g.info_admins_only,
            Self::SendMessages => g.announcements_only,
        }
    }

    /// The change that makes it admins only, or all members.
    pub fn set(self, admins_only: bool) -> Permission {
        match self {
            Self::AddMembers => Permission::AddMembers { admins_only },
            Self::EditInfo => Permission::EditInfo { admins_only },
            Self::SendMessages => Permission::SendMessages { admins_only },
        }
    }
}

/// The permission choices, as Desktop's selects offer them.
pub fn access_label(admins_only: bool) -> &'static str {
    if admins_only { "Only Admins" } else { "All members" }
}

/// What Desktop's join dialog asks, and its button.
pub fn join_prompt(approval: bool) -> (&'static str, &'static str) {
    if approval {
        (
            "An admin of this group must approve your request before you can join this group. When you request to join, your name and photo will be shared with its members.",
            "Request to Join",
        )
    } else {
        ("Do you want to join this group and share your name and photo with its members?", "Join")
    }
}

/// "1 member", "4 members".
pub fn member_count(count: u32) -> String {
    if count == 1 { "1 member".to_owned() } else { format!("{count} members") }
}

/// Desktop's group size alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeAlert {
    Maximum,
    Recommended,
}

/// A size alert's title and words (`AddGroupMemberErrorDialog.dom.tsx`),
/// `max` as each caller of Desktop's passes it.
pub fn size_alert(alert: SizeAlert, max: usize) -> (&'static str, String) {
    match alert {
        SizeAlert::Maximum => ("Maximum group size reached", format!("Signal groups can have a maximum of {max} members.")),
        SizeAlert::Recommended => (
            "Recommended member limit reached",
            format!("Signal groups perform best with {max} members or less. Adding more members will cause delays sending and receiving messages."),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use signal_store::GroupInvite;

    #[test]
    fn others_invites_group_by_who_sent_them() {
        let invites = [
            GroupInvite { service_id: "a".into(), by: "ana".into() },
            GroupInvite { service_id: "b".into(), by: "me".into() },
            GroupInvite { service_id: "c".into(), by: "ana".into() },
        ];
        assert_eq!(invites_by_others(&invites, "me"), [("ana".to_owned(), vec!["a".to_owned(), "c".to_owned()])]);
        assert_eq!(revoke_invites("x", 2, "Ana").body, "Revoke 2 invites sent by \"Ana\"?");
        assert_eq!(revoke_invites("Sam", 1, "Ana").body, "Revoke group invite for \"Sam\"?");
    }

    #[test]
    fn members_with_an_old_or_unread_client_cant_delete() {
        let known = [("a", "1"), ("b", "0")].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        let people = ["a", "b", "c"].map(str::to_owned).to_vec();
        let unable = sort_unable(&known, people);
        assert_eq!(unable, Unable { people: vec!["b".into(), "c".into()], to_load: vec!["c".into(), "b".into()] });
        let name = |sid: &str| if sid == "c" { "ana".to_owned() } else { "Zoe".to_owned() };
        assert_eq!(unable_names(&["b".into(), "me".into(), "c".into()], "me", name), ["You", "ana", "Zoe"]);
    }

    #[test]
    fn confirmations_say_what_desktop_does() {
        assert_eq!(toggle_admin("Ana", true, true).body, "Remove Ana as group admin? This will also clear their member label.");
        assert_eq!(toggle_admin("Ana", false, false).ok, "Make admin");
        assert!(remove_member("Ana", true).body.ends_with("rejoin via the group link."));
        assert_eq!(answer_request("Ana", false, false).body, "Deny request from \"Ana\"?");
        assert_eq!(PermissionKind::EditInfo.set(true), Permission::EditInfo { admins_only: true });
        assert_eq!(member_count(1), "1 member");
    }
}
