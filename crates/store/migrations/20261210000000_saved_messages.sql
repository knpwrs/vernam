-- Messages saved for later (Slack's "Later"; Signal has nothing like it):
-- kept in this account's database only, never synced or sent. A message
-- deleted, or deleted for everyone without "Keep deleted messages", leaves
-- the list. `saved_at` and `completed_at` are unix millis; `completed_at`
-- is set once it's marked done.
CREATE TABLE saved_messages (
    message_id   INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    saved_at     INTEGER NOT NULL,
    completed_at INTEGER
) STRICT;

CREATE TRIGGER messages_deleted_saved AFTER UPDATE OF deleted, kept_deleted ON messages
WHEN new.deleted = 1 AND new.kept_deleted = 0
BEGIN
    DELETE FROM saved_messages WHERE message_id = new.id;
END;
