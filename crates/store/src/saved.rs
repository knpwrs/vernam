//! Messages saved for later (Slack's "Later"; Signal has nothing like
//! it). They stay in this account's database: nothing is synced to our
//! other devices or sent to anyone. A message deleted, or deleted for
//! everyone (unless it's kept), leaves the list by itself
//! (`saved_messages`' foreign key and trigger).

use sqlx::Row as _;
use sqlx::sqlite::SqliteRow;

use crate::{AppDb, MESSAGE_COLUMNS, Message, Result, message_from_row};

/// A message saved for later.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedMessage {
    pub message: Message,
    /// When it was saved (unix millis).
    pub saved_at: i64,
    /// When it was marked done; `None` while it's still to do.
    pub completed_at: Option<i64>,
}

impl SavedMessage {
    pub fn done(&self) -> bool {
        self.completed_at.is_some()
    }
}

fn saved_from_row(row: &SqliteRow) -> Result<SavedMessage> {
    Ok(SavedMessage { message: message_from_row(row)?, saved_at: row.try_get("saved_at")?, completed_at: row.try_get("completed_at")? })
}

impl AppDb {
    /// Saves message `message_id` for later, to do; saved already, it
    /// stays as it was. Any message can be saved, a notice too, except one
    /// deleted for everyone that wasn't kept, which has nothing left to
    /// show. False when it can't be, or isn't there.
    pub async fn save_for_later(&self, message_id: i64, saved_at: i64) -> Result<bool> {
        let done = sqlx::query(
            "INSERT INTO saved_messages (message_id, saved_at) \
             SELECT id, ?2 FROM messages WHERE id = ?1 AND (deleted = 0 OR kept_deleted = 1) \
             ON CONFLICT (message_id) DO NOTHING",
        )
        .bind(message_id)
        .bind(saved_at)
        .execute(&self.writer)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Takes message `message_id` off the list. False when it wasn't on it.
    pub async fn remove_from_later(&self, message_id: i64) -> Result<bool> {
        let done = sqlx::query("DELETE FROM saved_messages WHERE message_id = ?").bind(message_id).execute(&self.writer).await?;
        Ok(done.rows_affected() > 0)
    }

    /// Marks a saved message done (at `completed_at`) or to do again
    /// (`None`). False when it isn't saved.
    pub async fn set_later_completed(&self, message_id: i64, completed_at: Option<i64>) -> Result<bool> {
        let done = sqlx::query("UPDATE saved_messages SET completed_at = ? WHERE message_id = ?")
            .bind(completed_at)
            .bind(message_id)
            .execute(&self.writer)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Takes every message marked done off the list; returns how many.
    pub async fn clear_completed_later(&self) -> Result<u64> {
        let done = sqlx::query("DELETE FROM saved_messages WHERE completed_at IS NOT NULL").execute(&self.writer).await?;
        Ok(done.rows_affected())
    }

    /// Every saved message, most recently saved first.
    pub async fn saved_messages(&self) -> Result<Vec<SavedMessage>> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {MESSAGE_COLUMNS}, s.saved_at, s.completed_at FROM saved_messages s \
             JOIN messages ON messages.id = s.message_id ORDER BY s.saved_at DESC, s.message_id DESC"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(saved_from_row).collect()
    }
}
