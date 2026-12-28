//! Attachment backfill: a file that's no longer on Signal's servers is asked
//! for from our phone, which uploads it again and answers with where it is
//! (Desktop's `ts/jobs/helpers/attachmentBackfill.preload.ts`).
//!
//! Only a download someone asked for does this, and only once all our
//! devices know how (the `attachmentBackfill` capability on our own
//! profile). Answering such a request is for a primary device, so the ones
//! our other linked devices send are ignored, as in Desktop.
//!
//! Differences from Desktop: a file the phone says it doesn't have can be
//! asked for again (Desktop marks it for good with `backfillError`, and
//! shows it as unavailable, a look attachments don't have here), and a file
//! the phone lists that our copy of the message doesn't have is left out
//! rather than added as an empty one.

use super::*;
use mapping::{BackfillAnswer, Backfilled};

/// How long the phone has to answer (Desktop's `REQUEST_TIMEOUT`).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What of a message was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wanted {
    Attachment(usize),
    LongText,
}

/// A request the phone hasn't fulfilled yet.
#[derive(Debug)]
struct Pending {
    /// Tells this request from a later one for the same message.
    id: u64,
    /// The message's own time: a deleted one's id can be another's later.
    sent_at: i64,
    /// The phone has answered, if only that it's still uploading.
    answered: bool,
    /// To download once it's uploaded.
    wanted: Vec<Wanted>,
}

/// The requests waiting, by message (Desktop's `#pendingRequests`).
#[derive(Debug, Default)]
pub(super) struct Requests {
    pending: HashMap<i64, Pending>,
    next: u64,
}

impl Requests {
    /// Notes that `wanted` is asked for. The new request's id, or `None`
    /// when one for this message is already waiting.
    fn ask(&mut self, message_id: i64, sent_at: i64, wanted: Wanted) -> Option<u64> {
        if let Some(pending) = self.pending.get_mut(&message_id).filter(|p| p.sent_at == sent_at) {
            if !pending.wanted.contains(&wanted) {
                pending.wanted.push(wanted);
            }
            return None;
        }
        self.next += 1;
        self.pending.insert(message_id, Pending { id: self.next, sent_at, answered: false, wanted: vec![wanted] });
        Some(self.next)
    }

    /// The request ran out of time: whether nothing answered it. What was
    /// asked for is then no longer waited for.
    fn time_out(&mut self, message_id: i64, id: u64) -> bool {
        let unanswered = self.pending.get(&message_id).is_some_and(|p| p.id == id && !p.answered);
        if unanswered {
            self.pending.remove(&message_id);
        }
        unanswered
    }

    fn answered(&mut self, message_id: i64) {
        if let Some(pending) = self.pending.get_mut(&message_id) {
            pending.answered = true;
        }
    }

    fn waits_for(&self, message_id: i64, wanted: Wanted) -> bool {
        self.pending.get(&message_id).is_some_and(|p| p.wanted.contains(&wanted))
    }

    /// Whether `wanted` was being waited for; it isn't any more.
    fn take(&mut self, message_id: i64, wanted: Wanted) -> bool {
        let Some(pending) = self.pending.get_mut(&message_id) else { return false };
        let before = pending.wanted.len();
        pending.wanted.retain(|w| *w != wanted);
        pending.wanted.len() != before
    }

    /// Done with: what was still waited for, or `None` without a request.
    fn finish(&mut self, message_id: i64) -> Option<Vec<Wanted>> {
        self.pending.remove(&message_id).map(|p| p.wanted)
    }

    /// The account's data is gone, and message ids start over.
    pub(super) fn clear(&mut self) {
        self.pending.clear();
    }
}

/// Which attachment each of the phone's answers is for. A sticker's image
/// comes first there, and after the message's attachments here (`mapping`).
fn places(attachments: &[AttachmentMeta]) -> Vec<usize> {
    let of = |sticker: bool| attachments.iter().enumerate().filter(move |(_, a)| a.sticker == sticker).map(|(i, _)| i);
    of(true).chain(of(false)).collect()
}

impl Actor {
    /// A download someone asked for found the file gone from Signal's
    /// servers: asks the phone for it. `false` when it can't be asked.
    pub(super) async fn request_backfill(self: &Rc<Self>, manager: &SignalManager, message: &Message, wanted: Wanted) -> bool {
        let conversation = &message.conversation_id;
        // Desktop's `isMessageErased` and `isReservedConversation`.
        if message.deleted || conversation.as_direct().is_some_and(signal_store::is_reserved_aci) {
            return false;
        }
        if !self.can_backfill(manager).await {
            return false;
        }
        let Some(target_conversation) = Self::conversation_identifier(conversation) else { return false };
        let message_id = message.id;
        let Some(id) = self.backfills.borrow_mut().ask(message_id, message.sent_at, wanted) else { return true };
        info!(sent_at = message.sent_at, "asking the phone for an attachment that's gone from the server");
        self.enqueue(Outbound::Backfill {
            message_id,
            request: id,
            body: SyncMessage {
                content: Some(sync_message::Content::AttachmentBackfillRequest(sync_message::AttachmentBackfillRequest {
                    target_message: Some(self.addressable(message)),
                    target_conversation: Some(target_conversation),
                })),
                ..SyncMessage::with_padding(&mut rand::rng())
            },
        });
        true
    }

    /// Gives the phone its time to answer, from when the request went (or
    /// couldn't). Desktop starts counting as it queues it, but there syncs
    /// don't wait behind uploads, as they can here.
    pub(super) fn await_backfill(self: &Rc<Self>, message_id: i64, request: u64) {
        let this = self.clone();
        tokio::task::spawn_local(async move {
            tokio::time::sleep(REQUEST_TIMEOUT).await;
            let timed_out = this.backfills.borrow_mut().time_out(message_id, request);
            if !timed_out {
                return;
            }
            info!("the phone didn't answer an attachment backfill request");
            this.long_text_not_coming(message_id).await;
            // Nothing to say of a message deleted meanwhile (`#onTimeout`).
            if this.db.message(message_id).await.ok().flatten().is_some_and(|m| !m.deleted) {
                this.emit(Event::BackfillFailed(crate::BackfillFailure::Timeout));
            }
        });
    }

    /// Whether all our devices know backfill, by our own profile (Desktop's
    /// `isBackfillEnabled`). Desktop reads its own profile routinely; here
    /// it's read when it isn't known to have it.
    async fn can_backfill(&self, manager: &SignalManager) -> bool {
        if self.knows_backfill().await {
            return true;
        }
        let me = self.self_aci();
        let Some(aci) = Aci::parse_from_service_id_string(&me) else { return false };
        match crate::profiles::fetch_capabilities(manager, aci).await {
            Ok(capabilities) => {
                self.save_capabilities(&me, capabilities).await;
                capabilities.attachment_backfill
            }
            Err(error) => {
                debug!(error = %format!("{error:#}"), "couldn't read our own capabilities");
                false
            }
        }
    }

    async fn knows_backfill(&self) -> bool {
        let setting = format!("{}{}", crate::SETTING_ATTACHMENT_BACKFILL, self.self_aci());
        self.db.setting(&setting).await.ok().flatten().as_deref() == Some("1")
    }

    /// The phone's answer, to us or to another of our devices (Desktop's
    /// `handleResponse`): where each file is now, which are still being
    /// uploaded, and which it can't upload. What we asked for is downloaded.
    pub(super) async fn on_backfill_answer(
        self: &Rc<Self>,
        manager: &SignalManager,
        thread: mapping::ThreadRef,
        author: Option<String>,
        sent_at: i64,
        answer: BackfillAnswer,
    ) {
        if !self.knows_backfill().await {
            return info!("ignoring an attachment backfill answer: not all our devices know it");
        }
        // Also a group only our own chats know, such as one left before
        // linking.
        let conversation = match &thread {
            mapping::ThreadRef::GroupId(id) => self.group_for_identifier(&hex::encode(id)).await,
            mapping::ThreadRef::Direct(_) => self.resolve_thread(manager, &thread).await,
        };
        let Some(conversation) = conversation else {
            return warn!("an attachment backfill answer for no chat we have");
        };
        let message = match self.db.find_message(&conversation, author.as_deref(), sent_at).await {
            Ok(Some(message)) => message,
            Ok(None) => return warn!("an attachment backfill answer for no message we have"),
            Err(error) => return self.error("failed to look up message", error),
        };
        let message_id = message.id;
        self.backfills.borrow_mut().answered(message_id);
        let (attachments, long_text) = match answer {
            BackfillAnswer::NotFound => {
                // Another device's request says nothing here. (Desktop keeps
                // the request, so the file couldn't be asked for again until
                // a restart.)
                let ours = self.backfills.borrow_mut().finish(message_id);
                if ours.is_some() {
                    self.long_text_not_coming(message_id).await;
                    self.emit(Event::BackfillFailed(crate::BackfillFailure::NotFound));
                }
                return;
            }
            BackfillAnswer::Found { attachments, long_text } => (attachments, long_text),
        };
        if message.deleted {
            self.backfills.borrow_mut().finish(message_id);
            // (One kept when it was deleted still has its long text.)
            self.long_text_not_coming(message_id).await;
            return;
        }
        let places = places(&message.attachments);
        if attachments.len() > places.len() {
            warn!(theirs = attachments.len(), ours = places.len(), "the phone has more attachments for a message");
        }
        let (mut pending, mut failed, mut changed) = (0, false, false);
        let mut moved = Vec::new();
        for (index, found) in places.into_iter().zip(attachments) {
            if message.attachments[index].local_path.is_some() {
                continue;
            }
            let pointer = match found {
                Backfilled::Uploading => {
                    pending += 1;
                    continue;
                }
                Backfilled::Failed => {
                    failed = true;
                    continue;
                }
                Backfilled::Uploaded(pointer) => pointer,
            };
            let Some(found) = mapping::found_attachment(&pointer) else {
                warn!("the phone's answer doesn't say where an attachment is");
                failed = true;
                continue;
            };
            match self.db.set_attachment_found(message_id, message.sent_at, index, &found).await {
                Ok(true) => {
                    changed = true;
                    moved.push(index);
                }
                Ok(false) => {}
                Err(error) => self.error("failed to record attachment", error),
            }
        }
        let mut text_moved = false;
        if let Some((found, ours)) = long_text.zip(message.long_text.as_ref()) {
            let waiting = self.backfills.borrow().waits_for(message_id, Wanted::LongText);
            match found {
                Backfilled::Uploading => pending += 1,
                // Another device asked while ours is still downloading, which
                // goes by where the text was: moving it would lose the result.
                Backfilled::Uploaded(_) if !waiting && ours.state == signal_store::LongTextState::Downloading => {}
                Backfilled::Uploaded(pointer) if let Some(remote) = mapping::remote_of(&pointer) => {
                    let size = pointer.size.map_or(ours.size, u64::from);
                    match self.db.set_long_text_found(message_id, ours, &remote, size).await {
                        Ok(found) => text_moved = found,
                        Err(error) => self.error("failed to store message", error),
                    }
                }
                Backfilled::Uploaded(_) | Backfilled::Failed => {
                    failed = true;
                    if self.backfills.borrow_mut().take(message_id, Wanted::LongText) {
                        self.long_text_not_coming(message_id).await;
                    }
                }
            }
        }
        // Only what we asked for: this can be the answer to another device.
        // Nothing is awaited from here until the request is finished, so one
        // asked for while the answer was being saved counts too.
        let (downloads, download_text) = {
            let mut requests = self.backfills.borrow_mut();
            moved.retain(|index| requests.take(message_id, Wanted::Attachment(*index)));
            (moved, text_moved && requests.take(message_id, Wanted::LongText))
        };
        if pending == 0 {
            // Whatever the answer left out isn't coming either. (Desktop says
            // nothing then, and a long text stays "Downloading".)
            let left = self.backfills.borrow_mut().finish(message_id).unwrap_or_default();
            for wanted in left {
                match wanted {
                    Wanted::LongText => {
                        failed = true;
                        self.long_text_not_coming(message_id).await;
                    }
                    Wanted::Attachment(index) => {
                        failed |= message.attachments.get(index).is_some_and(|a| a.local_path.is_none());
                    }
                }
            }
        }
        if failed {
            self.download_failed();
        }
        if changed {
            self.emit(Event::MessageChanged { conversation: conversation.clone(), message_id });
        }
        if downloads.is_empty() && !download_text {
            return;
        }
        let (this, manager) = (self.clone(), manager.clone());
        tokio::task::spawn_local(async move {
            if download_text {
                this.download_long_text(&manager, message_id, LongTextTry::Backfilled).await;
            }
            for index in downloads {
                let Some(message) = this.db.message(message_id).await.ok().flatten() else { return };
                let Some(meta) = message.attachments.get(index).filter(|a| a.local_path.is_none()) else { continue };
                // Never asked for again from here (Desktop's
                // `AttachmentDownloadSource.BACKFILL`).
                if let Err(error) = this.download_remote(&manager, &message.conversation_id, message_id, message.sent_at, index, meta).await {
                    warn!(error = %format!("{error:#}"), "couldn't download a backfilled attachment");
                    this.download_failed();
                }
            }
        });
    }

    /// Desktop's `showDownloadFailedToast` ("icu:Toast--download-failed").
    pub(super) fn download_failed(&self) {
        self.emit(Event::Error("Download failed".into()));
    }

    /// A long text being waited for won't come: it can be asked for again.
    async fn long_text_not_coming(&self, message_id: i64) {
        use signal_store::LongTextState;
        let Some(message) = self.db.message(message_id).await.ok().flatten() else { return };
        let Some(long_text) = message.long_text.filter(|l| l.state == LongTextState::Downloading) else { return };
        match self.db.set_long_text_state(message_id, &long_text, LongTextState::Failed, long_text.attempts, None).await {
            Ok(true) => self.emit(Event::MessageChanged { conversation: message.conversation_id, message_id }),
            Ok(false) => {}
            Err(error) => self.error("failed to store message", error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_request_goes_for_a_message_until_its_answered() {
        let mut requests = Requests::default();
        let first = requests.ask(1, 10, Wanted::Attachment(0)).unwrap();
        assert_eq!(requests.ask(1, 10, Wanted::Attachment(1)), None, "the same request covers it");
        assert_eq!(requests.ask(1, 10, Wanted::Attachment(1)), None);
        // Still uploading: the timeout no longer counts, and what was asked
        // for is still wanted, once.
        requests.answered(1);
        assert!(!requests.time_out(1, first));
        assert!(requests.take(1, Wanted::Attachment(1)));
        assert!(!requests.take(1, Wanted::Attachment(1)));
        assert!(!requests.take(1, Wanted::LongText));
        assert_eq!(requests.finish(1), Some(vec![Wanted::Attachment(0)]), "never covered by an answer");
        assert_eq!(requests.finish(1), None);

        // Unanswered, it can be asked for again, and the older request's
        // timeout leaves the newer one alone.
        let second = requests.ask(1, 10, Wanted::LongText).unwrap();
        assert!(requests.time_out(1, second));
        let third = requests.ask(1, 10, Wanted::LongText).unwrap();
        assert!(!requests.time_out(1, second));
        assert!(requests.time_out(1, third));
        assert!(!requests.take(1, Wanted::LongText), "an answer that comes later downloads nothing");

        // The id is another message's now: it asks for its own.
        let old = requests.ask(1, 10, Wanted::LongText).unwrap();
        assert!(requests.ask(1, 20, Wanted::Attachment(0)).is_some());
        assert!(!requests.time_out(1, old));
        assert!(requests.waits_for(1, Wanted::Attachment(0)) && !requests.waits_for(1, Wanted::LongText));
    }

    #[test]
    fn a_stickers_image_comes_first_in_the_answer() {
        let meta = |sticker: bool| -> AttachmentMeta {
            serde_json::from_value(serde_json::json!({ "content_type": "image/webp", "size": 1, "sticker": sticker })).unwrap()
        };
        assert_eq!(places(&[meta(false), meta(false)]), [0, 1]);
        assert_eq!(places(&[meta(true)]), [0]);
        assert_eq!(places(&[meta(false), meta(true)]), [1, 0]);
    }
}
