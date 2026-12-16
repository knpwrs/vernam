//! Deleting a group's data when an admin removed us, or ended the group,
//! and asked for its messages to go too (Desktop's "super remove",
//! `destroyMessages` with `GROUP_SUPER_REMOVE_CLEANUP_FIELDS`,
//! `ts/util/cleanup.preload.ts`).

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::{AppDb, CONVERSATION_COLUMNS, ConversationId, DRAFT_STYLES, GroupState, NAME_COLLISIONS, Notice, Result, refresh_preview};

/// The saved files a message's or story's JSON names.
fn files_in(json: &str, found: &mut impl FnMut(&str)) {
    fn walk(value: &serde_json::Value, found: &mut impl FnMut(&str)) {
        match value {
            serde_json::Value::Object(fields) => {
                for (key, value) in fields {
                    match value {
                        // An attachment's file and preview, and a quote's
                        // image (the quoted message's own file).
                        serde_json::Value::String(path) if matches!(key.as_str(), "local_path" | "thumbnail_path" | "thumbnail") => {
                            found(path)
                        }
                        _ => walk(value, found),
                    }
                }
            }
            serde_json::Value::Array(values) => values.iter().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    if let Ok(value) = serde_json::from_str(json) {
        walk(&value, found);
    }
}

/// Setting prefix: a [`GroupDeletion`] by the group's id (JSON).
const DELETION: &str = "group_deletion.";

/// What's left to do of a group's deletion, kept until it's all done so one
/// cut short can be finished.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupDeletion {
    /// Its messages and the rest are still there ([`AppDb::delete_group_data`]).
    /// Says why they go, which may not be saved in the chat either.
    pub because: Option<GroupGone>,
    /// The notices of what happened, with their times: they come after the
    /// messages went.
    pub notices: Vec<(i64, Notice)>,
    /// Files of messages that are gone ([`AppDb::deleted_group_files`]).
    pub files: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupGone {
    Ended,
    Left,
}

fn deletion_key(id: &ConversationId) -> String {
    format!("{DELETION}{}", id.0)
}

async fn read_deletion(db: impl sqlx::SqliteExecutor<'_>, id: &ConversationId) -> Result<GroupDeletion> {
    let json: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = ?").bind(deletion_key(id)).fetch_optional(db).await?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default())
}

async fn write_deletion(db: impl sqlx::SqliteExecutor<'_>, id: &ConversationId, deletion: &GroupDeletion) -> Result<()> {
    if *deletion == GroupDeletion::default() {
        sqlx::query("DELETE FROM settings WHERE key = ?").bind(deletion_key(id)).execute(db).await?;
    } else {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(deletion_key(id))
            .bind(serde_json::to_string(deletion)?)
            .execute(db)
            .await?;
    }
    Ok(())
}

pub(crate) async fn is_data_deleted(db: impl sqlx::SqliteExecutor<'_>, id: &ConversationId) -> Result<bool> {
    let deleted: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(json_extract(group_state, '$.data_deleted'), 0) AND (left_group OR group_ended) FROM conversations WHERE id = ?",
    )
    .bind(&id.0)
    .fetch_optional(db)
    .await?;
    Ok(deleted.unwrap_or(false))
}

/// A message's columns that name files.
type MessageFiles = (String, Option<String>, Option<String>, Option<String>);

impl AppDb {
    /// Deletes a group's messages, calls, stories, scheduled messages,
    /// draft, members and settings, keeping the chat, its name, and whether
    /// we'd accepted it. Their files are left to the caller:
    /// [`Self::deleted_group_files`], then [`Self::finish_group_deletion`].
    pub async fn delete_group_data(&self, id: &ConversationId) -> Result<()> {
        let mut tx = self.write().await?;
        // Files of an earlier deletion that weren't all gone yet.
        let mut deletion = read_deletion(&mut *tx, id).await?;
        let files = &mut deletion.files;
        let last_message_at: Option<i64> =
            sqlx::query_scalar("SELECT last_message_at FROM conversations WHERE id = ?").bind(&id.0).fetch_optional(&mut *tx).await?;
        let messages: Vec<MessageFiles> = sqlx::query_as(
            "SELECT attachments, link_preview, quote, content FROM messages WHERE conversation_id = ?1 \
               AND (attachments != '[]' OR link_preview IS NOT NULL OR quote IS NOT NULL OR content IS NOT NULL)",
        )
        .bind(&id.0)
        .fetch_all(&mut *tx)
        .await?;
        for (attachments, preview, quote, content) in &messages {
            for json in [Some(attachments), preview.as_ref(), quote.as_ref(), content.as_ref()].into_iter().flatten() {
                files_in(json, &mut |path| {
                    files.insert(path.to_owned());
                });
            }
        }
        // Accepting can rest on a message of ours or on who added us, and
        // both go: without this it would be a message request again.
        let accepted: Option<bool> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT accepted FROM (SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE id = ?)")))
                .bind(&id.0)
                .fetch_optional(&mut *tx)
                .await?;
        sqlx::query("DELETE FROM messages WHERE conversation_id = ?").bind(&id.0).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM pinned_messages WHERE conversation_id = ?").bind(&id.0).execute(&mut *tx).await?;
        let stories: Vec<String> =
            sqlx::query_scalar("DELETE FROM stories WHERE group_id = ? RETURNING content").bind(&id.0).fetch_all(&mut *tx).await?;
        for json in &stories {
            files_in(json, &mut |path| {
                files.insert(path.to_owned());
            });
        }
        sqlx::query("DELETE FROM scheduled_messages WHERE conversation_id = ?").bind(&id.0).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM story_send_modes WHERE id = ?").bind(&id.0).execute(&mut *tx).await?;
        for prefix in [DRAFT_STYLES, NAME_COLLISIONS] {
            sqlx::query("DELETE FROM settings WHERE key = ?").bind(format!("{prefix}{}", id.0)).execute(&mut *tx).await?;
        }
        let state = GroupState { data_deleted: true, ..Default::default() };
        sqlx::query(
            "UPDATE conversations SET unread_count = 0, marked_unread = 0, draft = NULL, description = NULL, members = NULL, \
                admins = NULL, member_labels = NULL, expire_timer = 0, added_by = NULL, can_edit_info = 0, can_label = 0, \
                can_add_members = 0, group_state = ?2, message_request = CASE WHEN ?3 THEN 1 ELSE message_request END WHERE id = ?1",
        )
        .bind(&id.0)
        .bind(serde_json::to_string(&state)?)
        .bind(accepted.unwrap_or(false))
        .execute(&mut *tx)
        .await?;
        refresh_preview(&mut tx, id).await?;
        // It keeps its place in the chat list (Desktop leaves `active_at`).
        sqlx::query("UPDATE conversations SET last_message_at = ? WHERE id = ?")
            .bind(last_message_at.unwrap_or(0))
            .bind(&id.0)
            .execute(&mut *tx)
            .await?;
        deletion.because = None;
        write_deletion(&mut *tx, id, &deletion).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Notes that a group's data is to be deleted and the `notices` to leave,
    /// so a deletion cut short can be finished ([`Self::group_deletions`]).
    /// Being in it again (`set_left`) calls it off.
    pub async fn begin_group_deletion(&self, id: &ConversationId, because: GroupGone, notices: Vec<(i64, Notice)>) -> Result<()> {
        let mut tx = self.write().await?;
        let files = read_deletion(&mut *tx, id).await?.files;
        write_deletion(&mut *tx, id, &GroupDeletion { because: Some(because), notices, files }).await?;
        tx.commit().await?;
        Ok(())
    }

    /// We're in it again, so a deletion that never got to its messages would
    /// take what came since.
    pub(crate) async fn call_off_group_deletion(&self, id: &ConversationId) -> Result<()> {
        if self.setting(&deletion_key(id)).await?.is_none() {
            return Ok(());
        }
        let mut tx = self.write().await?;
        let deletion = read_deletion(&mut *tx, id).await?;
        if deletion.because.is_some() {
            write_deletion(&mut *tx, id, &GroupDeletion { files: deletion.files, ..Default::default() }).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Deletions not finished yet, each with what's left to do.
    pub async fn group_deletions(&self) -> Result<Vec<(ConversationId, GroupDeletion)>> {
        let begun = self.settings_with_prefix(DELETION).await?;
        Ok(begun.into_iter().map(|(id, json)| (ConversationId(id), serde_json::from_str(&json).unwrap_or_default())).collect())
    }

    /// The files of a deleted group's messages that nothing else uses.
    pub async fn deleted_group_files(&self, id: &ConversationId) -> Result<Vec<String>> {
        let mut files: HashSet<String> = read_deletion(&self.pool, id).await?.files.into_iter().collect();
        self.keep_unused(&mut files).await?;
        Ok(files.into_iter().collect())
    }

    /// A deleted group's notices are in and its files gone too, all but
    /// `kept`, which are left for the next try.
    pub async fn finish_group_deletion(&self, id: &ConversationId, kept: &[String]) -> Result<()> {
        let deletion = GroupDeletion { files: kept.iter().cloned().collect(), ..Default::default() };
        write_deletion(&self.writer, id, &deletion).await
    }

    /// Whether a group's data was deleted ([`Conversation::data_deleted`]).
    ///
    /// [`Conversation::data_deleted`]: crate::Conversation::data_deleted
    pub async fn is_data_deleted(&self, id: &ConversationId) -> Result<bool> {
        is_data_deleted(&self.pool, id).await
    }

    /// The groups whose messages [`Self::delete_group_data`] deleted.
    pub async fn groups_with_deleted_data(&self) -> Result<Vec<ConversationId>> {
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM conversations WHERE kind = 'group' AND json_extract(group_state, '$.data_deleted') = 1 AND (left_group OR group_ended)")
                .fetch_all(&self.pool)
                .await?;
        Ok(ids.into_iter().map(ConversationId).collect())
    }

    /// Drops from `files` those another message or story still uses (a
    /// message forwarded from the group shares its files, and a private
    /// reply shows the quoted one's photo). Read a page at a time: the history
    /// can be large.
    pub async fn keep_unused(&self, files: &mut HashSet<String>) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let mut after = i64::MIN;
        loop {
            let rows: Vec<(i64, String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT id, attachments, link_preview, quote, content FROM messages WHERE id > ? \
                   AND (attachments != '[]' OR link_preview IS NOT NULL OR quote IS NOT NULL OR content IS NOT NULL) \
                 ORDER BY id LIMIT 500",
            )
            .bind(after)
            .fetch_all(&self.pool)
            .await?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            for (_, attachments, preview, quote, content) in rows {
                for json in [Some(attachments), preview, quote, content].into_iter().flatten() {
                    files_in(&json, &mut |path| {
                        files.remove(path);
                    });
                }
            }
        }
        let stories: Vec<String> = sqlx::query_scalar("SELECT content FROM stories").fetch_all(&self.pool).await?;
        for json in &stories {
            files_in(json, &mut |path| {
                files.remove(path);
            });
        }
        Ok(())
    }
}
