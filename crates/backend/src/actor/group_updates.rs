//! Group changes that ask for the group's messages to be deleted, kept until
//! everyone they're for has them. Only our message carries the request (the
//! group server never sees it), and once we've ended the group or removed
//! someone there's no asking again, so a failed send is tried again, across
//! restarts (Desktop queues it as a `GroupUpdate` job on its
//! `conversationJobQueue`, which also gives up after a day).

use std::{collections::HashSet, rc::Rc, time::Duration};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use presage::{libsignal_service::content::ContentBody, proto::DataMessage};
use prost::Message as _;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{Actor, Outbound, now_millis};

/// Setting prefix: an [`Unsent`] by the message's timestamp.
const UNSENT: &str = "unsent_group_update.";

/// Desktop's `MAX_RETRY_TIME`.
const GIVE_UP_MS: i64 = 24 * 60 * 60 * 1000;

/// The first wait before trying again; each next one is twice as long.
const RETRY: Duration = Duration::from_secs(5 * 60);

/// People tried at once, so other messages don't wait behind a large group.
const BATCH: usize = 20;

const BETWEEN_BATCHES: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Unsent {
    /// The encoded `DataMessage`, in base64.
    body: String,
    timestamp: u64,
    /// Those it hasn't reached.
    recipients: Vec<String>,
}

impl Unsent {
    fn new(data: &DataMessage, timestamp: u64, recipients: impl IntoIterator<Item = String>) -> Self {
        let mut recipients: Vec<String> = recipients.into_iter().collect();
        recipients.sort();
        recipients.dedup();
        Self { body: BASE64_STANDARD.encode(data.encode_to_vec()), timestamp, recipients }
    }

    fn data(&self) -> Option<DataMessage> {
        DataMessage::decode(BASE64_STANDARD.decode(&self.body).ok()?.as_slice()).ok()
    }

    /// Takes off those it's done with; whether anyone's left.
    fn done(&mut self, with: &[String]) -> bool {
        self.recipients.retain(|r| !with.contains(r));
        !self.recipients.is_empty()
    }

    /// The next people to try, and whether there are more after them.
    fn next_batch(&self, tried: &HashSet<String>) -> (Vec<String>, bool) {
        let mut left = self.recipients.iter().filter(|r| !tried.contains(*r));
        let batch = left.by_ref().take(BATCH).cloned().collect();
        (batch, left.next().is_some())
    }

    fn too_old(&self, now: i64) -> bool {
        now.saturating_sub_unsigned(self.timestamp) > GIVE_UP_MS
    }
}

/// Whether a message asks for a group's messages to be deleted.
pub(super) fn asks_to_delete(body: &ContentBody) -> bool {
    matches!(body, ContentBody::DataMessage(data) if data.group_v2.as_ref().is_some_and(|g| g.delete_data.is_some()))
}

impl Actor {
    /// Keeps a change that asks for the messages to be deleted until it
    /// reaches `recipients`. Before it's first sent.
    pub(super) async fn keep_group_update(self: &Rc<Self>, data: &DataMessage, timestamp: u64, recipients: HashSet<String>) {
        let unsent = Unsent::new(data, timestamp, recipients);
        if !unsent.recipients.is_empty() {
            self.save_unsent(&unsent).await;
            self.retry_group_update(timestamp, false);
        }
    }

    async fn save_unsent(&self, unsent: &Unsent) {
        let Ok(json) = serde_json::to_string(unsent) else { return };
        if let Err(error) = self.db.set_setting(&format!("{UNSENT}{}", unsent.timestamp), &json).await {
            warn!(%error, "failed to keep a group update to send again");
        }
    }

    /// A kept change reached these people, or never will (they're no longer
    /// registered).
    pub(super) async fn group_update_reached(&self, timestamp: u64, people: &[String]) {
        let key = format!("{UNSENT}{timestamp}");
        let Some(mut unsent) = self.db.setting(&key).await.ok().flatten().and_then(|json| serde_json::from_str::<Unsent>(&json).ok())
        else {
            return;
        };
        if unsent.done(people) {
            self.save_unsent(&unsent).await;
        } else if let Err(error) = self.db.remove_setting(&key).await {
            warn!(%error, "failed to forget a group update that was sent");
        }
    }

    /// Sends the changes kept before the app last quit.
    pub(super) async fn resume_group_updates(self: &Rc<Self>) {
        match self.db.settings_with_prefix(UNSENT).await {
            Ok(kept) => {
                for timestamp in kept.into_iter().filter_map(|(timestamp, _)| timestamp.parse().ok()) {
                    self.retry_group_update(timestamp, true);
                }
            }
            Err(error) => warn!(%error, "couldn't read the group updates to send again"),
        }
    }

    /// Sends a kept change again, `now` or first after a while, until
    /// everyone has it: a few people at a time, then everyone left again
    /// after a longer wait, or once we're connected again (Desktop's
    /// `waitForOnline`).
    fn retry_group_update(self: &Rc<Self>, timestamp: u64, now: bool) {
        let this = self.clone();
        tokio::task::spawn_local(async move {
            let mut wait = RETRY;
            let mut tried = HashSet::new();
            let mut sleep = if now { Duration::ZERO } else { RETRY };
            loop {
                let reconnected = tokio::time::timeout(sleep, this.group_updates_wake.notified()).await.is_ok();
                if reconnected {
                    wait = RETRY;
                }
                match this.send_kept_group_update(timestamp, &mut tried).await {
                    Sent::Gone => break,
                    Sent::Some => sleep = BETWEEN_BATCHES,
                    Sent::All => {
                        tried.clear();
                        sleep = wait;
                        wait *= 2;
                    }
                }
            }
        });
    }

    /// Queues a kept change for the next few it hasn't reached who aren't in
    /// `tried`, and adds them to it.
    async fn send_kept_group_update(&self, timestamp: u64, tried: &mut HashSet<String>) -> Sent {
        let key = format!("{UNSENT}{timestamp}");
        let json = match self.db.setting(&key).await {
            Ok(Some(json)) => json,
            Ok(None) => return Sent::Gone,
            Err(error) => {
                warn!(%error, "couldn't read a group update to send again");
                return Sent::All;
            }
        };
        let unsent = serde_json::from_str::<Unsent>(&json).ok().filter(|u| !u.too_old(now_millis()));
        let Some((unsent, data)) = unsent.and_then(|u| u.data().map(|data| (u, data))) else {
            warn!("giving up on telling some members to delete a group's messages");
            let _ = self.db.remove_setting(&key).await;
            return Sent::Gone;
        };
        let (batch, more) = unsent.next_batch(tried);
        for recipient in batch {
            tried.insert(recipient.clone());
            // Out of the group by now, so without our profile key.
            self.enqueue(Outbound::GroupUpdateTo { recipient, body: data.clone().into(), timestamp, outside: true });
        }
        if more { Sent::Some } else { Sent::All }
    }
}

/// What [`Actor::send_kept_group_update`] did.
enum Sent {
    /// Nothing: everyone has it, or it's too old.
    Gone,
    /// Others haven't been tried yet.
    Some,
    /// Everyone left has been tried.
    All,
}

#[cfg(test)]
mod tests {
    use super::*;
    use presage::proto::{GroupContextV2, group_context_v2::DeleteData};

    #[test]
    fn a_kept_change_goes_once_everyone_has_it() {
        let people = ["b", "a", "b"].map(str::to_owned);
        let group_v2 = GroupContextV2 { delete_data: Some(DeleteData { member_acis: Vec::new(), terminate: Some(true) }), ..Default::default() };
        let data = DataMessage { group_v2: Some(group_v2), ..Default::default() };
        assert!(asks_to_delete(&data.clone().into()) && !asks_to_delete(&DataMessage::default().into()));
        let unsent = Unsent::new(&data, 1_000, people);
        assert_eq!(unsent.recipients, ["a", "b"]);
        // As it's read after a restart.
        let mut unsent: Unsent = serde_json::from_str(&serde_json::to_string(&unsent).unwrap()).unwrap();
        assert_eq!(unsent.data(), Some(data));
        assert!(unsent.done(&["a".into()]));
        assert!(!unsent.done(&["b".into(), "c".into()]));
        assert!(!unsent.too_old(1_000 + GIVE_UP_MS) && unsent.too_old(1_001 + GIVE_UP_MS));
    }

    #[test]
    fn a_large_group_is_tried_a_few_at_a_time() {
        let unsent = Unsent::new(&DataMessage::default(), 1, (0..BATCH + 5).map(|n| format!("{n:03}")));
        let mut tried = HashSet::new();
        let (first, more) = unsent.next_batch(&tried);
        assert!(first.len() == BATCH && more);
        tried.extend(first);
        let (rest, more) = unsent.next_batch(&tried);
        assert!(rest.len() == 5 && !more && rest.iter().all(|r| !tried.contains(r)));
    }
}
