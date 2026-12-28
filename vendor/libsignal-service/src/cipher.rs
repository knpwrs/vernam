use std::{convert::TryFrom, fmt, time::SystemTime};

use aes::cipher::block_padding::{Iso7816, Padding};
use base64::prelude::*;
use libsignal_core::ServiceIdKind;
use libsignal_protocol::{
    group_decrypt, message_decrypt_prekey, message_decrypt_signal, Aci,
    message_encrypt, process_sender_key_distribution_message,
    sealed_sender_decrypt_to_usmc, sealed_sender_encrypt,
    CiphertextMessageType, DeviceId, Direction, IdentityChange, IdentityKey,
    IdentityKeyPair, IdentityKeyStore, KyberPreKeyStore,
    PlaintextContent, Pni, PreKeySignalMessage, PreKeyStore, ProtocolAddress,
    ProtocolStore, PublicKey, SealedSenderDecryptionResult, SenderCertificate,
    SenderKeyDistributionMessage, SenderKeyStore, ServiceId, SessionNotFound,
    SessionStore, SessionUsabilityRequirements, SignalMessage,
    SignalProtocolError, SignedPreKeyStore, Timestamp,
    UnidentifiedSenderMessageContent,
};
use prost::Message;
use rand::{rng, CryptoRng, Rng};
use uuid::Uuid;

use crate::{
    content::{Content, Metadata},
    envelope::Envelope,
    proto::PniSignatureMessage,
    push_service::{ServiceError, DEFAULT_DEVICE_ID},
    sender::OutgoingPushMessage,
    session_store::SessionStoreExt,
    utils::BASE64_RELAXED,
    ServiceIdExt,
};

/// The report spam tokens of recently decrypted envelopes
/// (`Envelope.report_spam_token`), by server GUID. Kept apart from
/// [`Metadata`], whose fields other crates (presage's stores) list
/// exhaustively. Holds the newest [`REPORT_SPAM_TOKENS_KEPT`].
static REPORT_SPAM_TOKENS: std::sync::Mutex<
    std::collections::VecDeque<(Uuid, Vec<u8>)>,
> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// How many tokens [`take_report_spam_token`] can still find.
pub const REPORT_SPAM_TOKENS_KEPT: usize = 256;

fn keep_report_spam_token(server_guid: Uuid, token: Vec<u8>) {
    let mut tokens = REPORT_SPAM_TOKENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    tokens.retain(|(guid, _)| *guid != server_guid);
    if tokens.len() >= REPORT_SPAM_TOKENS_KEPT {
        tokens.pop_front();
    }
    tokens.push_back((server_guid, token));
}

/// The report spam token the envelope with this server GUID carried, if
/// any (once: it's forgotten as it's taken).
pub fn take_report_spam_token(server_guid: Uuid) -> Option<Vec<u8>> {
    let mut tokens = REPORT_SPAM_TOKENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = tokens.iter().position(|(guid, _)| *guid == server_guid)?;
    tokens.remove(index).map(|(_, token)| token)
}

/// signal-gpui: the identity keys recently decrypted envelopes came under:
/// which of our service ids (with the device) it was for, its server GUID,
/// and the key. Kept apart from [`Metadata`] as [`REPORT_SPAM_TOKENS`] is.
static RECEIVED_IDENTITIES: std::sync::Mutex<
    std::collections::VecDeque<(ProtocolAddress, Uuid, IdentityKey)>,
> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// How many identities [`take_received_identity`] can still find for each of
/// our service ids, so that one account's backlog can't push out another's.
pub const RECEIVED_IDENTITIES_KEPT: usize = 256;

fn keep_received_identity(
    ours: &ProtocolAddress,
    server_guid: Uuid,
    identity: IdentityKey,
) {
    let mut identities = RECEIVED_IDENTITIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    identities.retain(|(_, guid, _)| *guid != server_guid);
    if identities.iter().filter(|(to, ..)| to == ours).count()
        >= RECEIVED_IDENTITIES_KEPT
    {
        if let Some(oldest) = identities.iter().position(|(to, ..)| to == ours)
        {
            identities.remove(oldest);
        }
    }
    identities.push_back((ours.clone(), server_guid, identity));
}

/// The identity key of the session the envelope with this server GUID was
/// decrypted on (once: it's forgotten as it's taken). On an archived session
/// it can be one that has been replaced since. `None` for an envelope that
/// used no session, such as a sender key message.
pub fn take_received_identity(server_guid: Uuid) -> Option<IdentityKey> {
    let mut identities = RECEIVED_IDENTITIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = identities
        .iter()
        .position(|(_, guid, _)| *guid == server_guid)?;
    identities.remove(index).map(|(.., identity)| identity)
}

/// signal-gpui: an identity store that notes the key libsignal passes to
/// `save_identity` (the active session's) or `record_received_identity` (an
/// archived one's) for a message; each successful decrypt calls exactly one. presage-store-sqlite (not vendored) doesn't
/// implement the second, whose default does nothing.
pub struct IdentityWatcher<S> {
    pub store: S,
    pub received: Option<IdentityKey>,
}

impl<S> IdentityWatcher<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            received: None,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl<S: IdentityKeyStore> IdentityKeyStore for IdentityWatcher<S> {
    async fn get_identity_key_pair(
        &self,
    ) -> Result<IdentityKeyPair, SignalProtocolError> {
        self.store.get_identity_key_pair().await
    }

    async fn get_local_registration_id(
        &self,
    ) -> Result<u32, SignalProtocolError> {
        self.store.get_local_registration_id().await
    }

    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange, SignalProtocolError> {
        let change = self.store.save_identity(address, identity).await?;
        self.received = Some(*identity);
        Ok(change)
    }

    async fn is_trusted_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        direction: Direction,
    ) -> Result<bool, SignalProtocolError> {
        self.store
            .is_trusted_identity(address, identity, direction)
            .await
    }

    async fn get_identity(
        &self,
        address: &ProtocolAddress,
    ) -> Result<Option<IdentityKey>, SignalProtocolError> {
        self.store.get_identity(address).await
    }

    async fn record_received_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<(), SignalProtocolError> {
        self.store
            .record_received_identity(address, identity)
            .await?;
        self.received = Some(*identity);
        Ok(())
    }
}

/// Decrypts incoming messages and encrypts outgoing messages.
///
/// Equivalent of SignalServiceCipher in Java.
#[derive(Clone)]
pub struct ServiceCipher<S> {
    protocol_store: S,
    trust_roots: Vec<PublicKey>,
    local_address: ProtocolAddress,
}

impl<S> fmt::Debug for ServiceCipher<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceCipher")
            .field("protocol_store", &"...")
            .field("trust_root", &"...")
            .field("local_address", &self.local_address)
            .finish()
    }
}

fn debug_envelope(envelope: &Envelope) -> String {
    if envelope.content.is_none() {
        "Envelope { empty }".to_string()
    } else {
        format!(
            "Envelope {{ \
                 source_address: {:?}, \
                 source_device: {:?}, \
                 server_guid: {:?}, \
                 client_timestamp: {:?}, \
                 content: {} bytes, \
             }}",
            envelope.parse_source_service_id(),
            envelope.source_device_id(),
            envelope.server_guid(),
            envelope.client_timestamp(),
            envelope.content().len(),
        )
    }
}

impl<S> ServiceCipher<S>
where
    S: ProtocolStore + SenderKeyStore + SessionStoreExt + Clone,
{
    pub fn new(
        protocol_store: S,
        trust_roots: Vec<PublicKey>,
        local_address: ProtocolAddress,
    ) -> Self {
        Self {
            protocol_store,
            trust_roots,
            local_address,
        }
    }

    /// Opens ("decrypts") an envelope.
    ///
    /// Envelopes may be empty, in which case this method returns `Ok(None)`
    ///
    /// # PNI signature side-cars
    ///
    /// A side-car is verified during decryption and, when valid, its
    /// PNI is exposed as `Metadata::pni_verified`. A side-car on a message with
    /// no `content` is discarded, with a `tracing::warn!`; upstream Signal
    /// clients only ever attach a side-car alongside `content`, so this path is
    /// unreachable in practice, and wiring it through would change this method's
    /// return type.
    ///
    /// **NOTE**: must process `Metadata::pni_verified` to confirm the sender's
    /// PNI, not the raw side-car message.
    #[tracing::instrument(skip(envelope, csprng), fields(envelope = debug_envelope(&envelope)))]
    pub async fn open_envelope<R: Rng + CryptoRng>(
        &mut self,
        envelope: Envelope,
        csprng: &mut R,
    ) -> Result<Option<Content>, ServiceError> {
        let local_service: ServiceId =
            ServiceId::parse_from_service_id_string(self.local_address.name())
                .expect("valid protocol address name");

        if envelope.content.is_some() {
            let plaintext = self.decrypt(&envelope, csprng).await?;
            let was_plaintext = plaintext.metadata.was_plaintext;

            tracing::Span::current()
                .record("envelope_metadata", plaintext.metadata.to_string());

            // Ingest side-car messages *before* processing content (which possibly triggers an early `return Ok(None)`)

            // signal-gpui: one that can't be applied is logged and the
            // rest of the message still goes through, as Desktop's
            // `#innerHandleContentMessage` does
            // (ts/textsecure/MessageReceiver.preload.ts, commit 2b652907).
            if let Some(bytes) =
                &plaintext.message.sender_key_distribution_message
            {
                if let Err(error) = self
                    .apply_sender_key_distribution(bytes, &plaintext.metadata)
                    .await
                {
                    tracing::error!(
                        %error,
                        "failed to process sender key distribution message"
                    );
                }
            }

            let Some(content) = &plaintext.message.content else {
                // Cheap-out: post-decrypt side-ops are not propagated alongside the
                // Option<Content>, so a content-less message drops its sidecar here.
                // TODO: return a Vec<DecryptPostOp> next to the Option<Content>.
                if let Some(pni) = plaintext.metadata.pni_verified {
                    tracing::warn!(
                        ?pni,
                        "dropped verified PNI signature: content-less message"
                    );
                }
                tracing::warn!("empty decrypted content");
                return Ok(None);
            };

            // Only the tokens of envelopes that decrypted to real content are
            // kept (not plaintext ones, which may only carry a decryption
            // error), so an invalid one can't push out a real sender's.
            if !was_plaintext {
                if let (Some(guid), Some(token)) = (
                    envelope.parse_server_guid(),
                    envelope.report_spam_token.clone().filter(|t| !t.is_empty()),
                ) {
                    keep_report_spam_token(guid, token);
                }
            }

            // Now, process actual content, *after* side-car messages such as SKDM or PNI
            // signatures.

            // Sanity test: if the envelope was plaintext, the message should *only* be a
            // decryption failure error
            if was_plaintext {
                let crate::proto::content::Content::DecryptionErrorMessage(dme) =
                    content
                else {
                    tracing::error!(
                        ?envelope,
                        "Received a plaintext envelope with a non-decryption error message."
                    );
                    return Ok(None);
                };
                tracing::warn!(
                    ?envelope,
                    len = dme.len(),
                    "Received a decryption error message."
                );
            }

            // Filter out SyncMessages that don't come from our own ACI.
            if matches!(content, crate::proto::content::Content::SyncMessage(_))
                && (plaintext.metadata.sender.aci() != local_service.aci()
                    || local_service.kind() == ServiceIdKind::Pni)
            {
                tracing::warn!("Source is not ourself.");
                return Ok(None);
            }

            let content =
                Content::from_proto(plaintext.message, plaintext.metadata);
            Ok(Some(content?))
        } else {
            Ok(None)
        }
    }

    /// Applies a sender key distribution message that came with a message.
    async fn apply_sender_key_distribution(
        &mut self,
        bytes: &[u8],
        metadata: &Metadata,
    ) -> Result<(), ServiceError> {
        let skdm = SenderKeyDistributionMessage::try_from(bytes)?;
        let sender = metadata.protocol_address()?;
        process_sender_key_distribution_message(
            &sender,
            &skdm,
            &mut self.protocol_store,
        )
        .await?;
        tracing::info!(
            distribution_id = %skdm.distribution_id()?,
            sender = %sender,
            "applied sender key distribution message"
        );
        Ok(())
    }

    /// Verify a `PniSignatureMessage` sidecar against the sender's stored identity keys.
    async fn verify_pni_signature(
        &self,
        sender: ServiceId,
        sender_device: DeviceId,
        pni_signature: &PniSignatureMessage,
    ) -> Option<Pni> {
        let Some(sender_aci) = sender.aci() else {
            tracing::warn!("ignoring PNI signature: source is not an ACI");
            return None;
        };

        let Some(pni) =
            Pni::parse_from_service_id_binary(pni_signature.pni.as_deref()?)
        else {
            tracing::warn!("ignoring PNI signature: unparseable PNI");
            return None;
        };
        let signature = pni_signature.signature.as_deref()?;

        let aci_address = sender_aci.to_protocol_address(sender_device).ok()?;
        let aci_identity = self
            .protocol_store
            .get_identity(&aci_address)
            .await
            .ok()
            .flatten()?;

        let pni_address = pni.to_protocol_address(sender_device).ok()?;
        let pni_identity =
            match self.protocol_store.get_identity(&pni_address).await {
                Ok(Some(id)) => id,
                _ => {
                    if sender_device == *DEFAULT_DEVICE_ID {
                        tracing::warn!(
                            "ignoring PNI signature: no PNI identity known"
                        );
                        return None;
                    }
                    // The PNI identity is recorded under the primary device.
                    let primary =
                        pni.to_protocol_address(*DEFAULT_DEVICE_ID).ok()?;
                    match self.protocol_store.get_identity(&primary).await {
                        Ok(Some(id)) => id,
                        _ => {
                            tracing::warn!(
                                "ignoring PNI signature: no PNI identity known"
                            );
                            return None;
                        },
                    }
                },
            };

        let verified = pni_identity
            .verify_alternate_identity(&aci_identity, signature)
            .inspect_err(|e| {
                tracing::warn!(?e, "PNI signature verification error");
            })
            .ok()?;

        if verified {
            tracing::info!(
                aci = %sender_aci.service_id_string(),
                pni = %pni.service_id_string(),
                "verified PNI signature"
            );
            Some(pni)
        } else {
            tracing::warn!(
                aci = %sender_aci.service_id_string(),
                pni = %pni.service_id_string(),
                "invalid PNI signature"
            );
            None
        }
    }

    /// Equivalent of decrypt(Envelope, ciphertext)
    ///
    /// Triage of legacy messages happens inside this method, as opposed to the
    /// Java implementation, because it makes the borrow checker and the
    /// author happier.
    #[tracing::instrument(skip(envelope, csprng), fields(envelope = debug_envelope(envelope)))]
    async fn decrypt<R: Rng + CryptoRng>(
        &mut self,
        envelope: &Envelope,
        csprng: &mut R,
    ) -> Result<Plaintext, ServiceError> {
        let local_service: ServiceId =
            ServiceId::parse_from_service_id_string(self.local_address.name())
                .expect("valid protocol address name");

        let ciphertext = if let Some(msg) = envelope.content.as_ref() {
            msg
        } else {
            return Err(ServiceError::InvalidFrame {
                reason:
                    "envelope should have either a legacy message or content.",
            });
        };

        let server_guid = envelope.parse_server_guid();

        let Some(destination_service_id) =
            envelope.parse_destination_service_id()
        else {
            tracing::warn!(
                "missing destination service id; ignoring invalid message."
            );
            return Err(ServiceError::InvalidFrame {
                reason: "missing destination service id",
            });
        };

        if destination_service_id != local_service {
            tracing::warn!(
                "mismatching destination service id; ignoring invalid message."
            );
            return Err(ServiceError::InvalidFrame {
                reason: "mismatch destination service id",
            });
        }

        let source_service_id = envelope.parse_source_service_id();

        if destination_service_id.kind() == ServiceIdKind::Pni
            && source_service_id.is_none()
        {
            tracing::warn!("received sealed sender message to our PNI; ignoring invalid message");
            return Err(ServiceError::InvalidFrame {
                reason: "sealed sender received on our PNI",
            });
        }

        // TODO: let chain in edition 2024
        if let Some(source_service_id) = source_service_id {
            if source_service_id.kind() == ServiceIdKind::Pni
                && envelope.r#type() != Type::ServerDeliveryReceipt
            {
                tracing::warn!("got a message from a PNI that was not a ServerDeliveryReceipt; ignoring invalid message");
                return Err(ServiceError::InvalidFrame {
                    reason: "PNI received a non-ServerDeliveryReceipt",
                });
            }
        }

        // Extract both kinds of timestamps.
        // Note that we do not `?` here, but rather only later, in case we ever have a branch which
        // is not concerned with envelope metadata.
        let client_timestamp = chrono::DateTime::from_timestamp_millis(
            envelope.client_timestamp() as i64,
        )
        .ok_or(ServiceError::InvalidFrame {
            reason: "unparseable timestamp",
        });
        let server_timestamp = chrono::DateTime::from_timestamp_millis(
            envelope.server_timestamp() as i64,
        )
        .ok_or(ServiceError::InvalidFrame {
            reason: "unparseable server timestamp",
        });

        /// Decrypted bytes plus the [`Metadata`] fields that vary by envelope type.
        struct DecryptedPayload {
            data: Vec<u8>,
            sender: ServiceId,
            sender_device: DeviceId,
            was_plaintext: bool,
            unidentified_sender: bool,
            needs_receipt: bool,
        }

        let mut identities = IdentityWatcher::new(self.protocol_store.clone());

        use crate::proto::envelope::Type;
        let parts = match envelope.r#type() {
            Type::PrekeyMessage => {
                let source_service_id = source_service_id
                    .expect("prekey bundle format contains source_service_id");
                let sender_device = envelope.source_device_id().try_into()?;
                let sender = get_preferred_protocol_address(
                    &self.protocol_store,
                    &source_service_id,
                    sender_device,
                )
                .await?;

                let message = PreKeySignalMessage::try_from(&ciphertext[..])?;
                let mut data = message_decrypt_prekey(
                    &message,
                    &sender,
                    &self.local_address,
                    &mut self.protocol_store.clone(),
                    &mut identities,
                    &mut self.protocol_store.clone(),
                    &self.protocol_store.clone(),
                    &mut self.protocol_store.clone(),
                    csprng,
                )
                .await?
                .plaintext;

                // signal-gpui: the message's own version, not the active
                // session's. libsignal 0.106 (Tahini) can decrypt on an
                // archived session without making it active, or archive the
                // active one while decrypting, which left no session to
                // ask and dropped a message that had decrypted.
                strip_padding_version(
                    u32::from(message.message_version()),
                    &mut data,
                )?;
                DecryptedPayload {
                    data,
                    sender: source_service_id,
                    sender_device,
                    was_plaintext: false,
                    unidentified_sender: false,
                    needs_receipt: false,
                }
            },
            Type::PlaintextContent => {
                tracing::warn!(?envelope, "Envelope with plaintext content.  This usually indicates a decryption retry.");
                let source_service_id = source_service_id
                    .expect("prekey bundle format contains source_service_id");
                // Unsealed envelope wrapping a PlaintextContent.
                // Should contain a DecryptionErrorMessage.
                let plaintext_content =
                    PlaintextContent::try_from(&ciphertext[..])?;
                let mut data = plaintext_content.body().to_vec();
                strip_padding(&mut data)?;
                DecryptedPayload {
                    data,
                    sender: source_service_id,
                    sender_device: envelope.source_device_id().try_into()?,
                    was_plaintext: true,
                    unidentified_sender: false,
                    needs_receipt: false,
                }
            },
            Type::DoubleRatchet => {
                let source_service_id = source_service_id
                    .expect("prekey bundle format contains source_service_id");
                let sender_device = envelope.source_device_id().try_into()?;
                let sender = get_preferred_protocol_address(
                    &self.protocol_store,
                    &source_service_id,
                    sender_device,
                )
                .await?;

                let message = SignalMessage::try_from(&ciphertext[..])?;
                let mut data = message_decrypt_signal(
                    &message,
                    &sender,
                    &self.local_address,
                    &mut self.protocol_store.clone(),
                    &mut identities,
                    csprng,
                )
                .await?
                .as_slice()
                .to_vec();

                // signal-gpui: the message's own version, not the active
                // session's. libsignal 0.106 (Tahini) can decrypt on an
                // archived session without making it active, or archive the
                // active one while decrypting, which left no session to
                // ask and dropped a message that had decrypted.
                strip_padding_version(
                    u32::from(message.message_version()),
                    &mut data,
                )?;
                DecryptedPayload {
                    data,
                    sender: source_service_id,
                    sender_device,
                    was_plaintext: false,
                    unidentified_sender: false,
                    needs_receipt: false,
                }
            },
            Type::UnidentifiedSender => {
                let SealedSenderDecryptionResult {
                    sender_uuid,
                    sender_e164: _,
                    device_id,
                    mut message,
                } = sealed_sender_decrypt(
                    ciphertext,
                    &self.trust_roots,
                    Timestamp::from_epoch_millis(envelope.client_timestamp()),
                    None,
                    self.local_address.clone(),
                    &mut identities,
                    &mut self.protocol_store.clone(),
                    &mut self.protocol_store.clone(),
                    &mut self.protocol_store.clone(),
                    &mut self.protocol_store.clone(),
                    &mut self.protocol_store,
                )
                .await?;

                let Some(sender) =
                    ServiceId::parse_from_service_id_string(&sender_uuid)
                else {
                    return Err(
                        SignalProtocolError::InvalidSealedSenderMessage(
                            "invalid sender UUID".to_string(),
                        )
                        .into(),
                    );
                };

                let needs_receipt = if source_service_id.is_some() {
                    tracing::warn!(?envelope, "Received an unidentified delivery over an identified channel.  Marking needs_receipt=false");
                    false
                } else {
                    true
                };

                if sender.kind() == ServiceIdKind::Pni {
                    tracing::warn!(
                        "sealed sender used for PNI; ignoring invalid message"
                    );
                    return Err(ServiceError::InvalidFrame {
                        reason: "sealed sender used for PNI",
                    });
                }

                strip_padding(&mut message)?;

                DecryptedPayload {
                    data: message,
                    sender,
                    sender_device: device_id,
                    was_plaintext: false,
                    unidentified_sender: true,
                    needs_receipt,
                }
            },
            _ => {
                // else
                return Err(ServiceError::InvalidFrame {
                    reason: "envelope has unknown type",
                });
            },
        };

        if let (Some(guid), Some(identity)) = (server_guid, identities.received)
        {
            keep_received_identity(&self.local_address, guid, identity);
        }

        let message = crate::proto::Content::decode(parts.data.as_slice())?;
        let pni_verified = if let Some(msg) = &message.pni_signature_message {
            self.verify_pni_signature(parts.sender, parts.sender_device, msg)
                .await
        } else {
            None
        };
        let metadata = Metadata {
            destination: destination_service_id,
            sender: parts.sender,
            sender_device: parts.sender_device,
            client_timestamp: client_timestamp?,
            server_timestamp: server_timestamp?,
            needs_receipt: parts.needs_receipt,
            unidentified_sender: parts.unidentified_sender,
            was_plaintext: parts.was_plaintext,
            server_guid,
            pni_verified,
        };
        Ok(Plaintext { metadata, message })
    }

    #[tracing::instrument(
        skip(address, unidentified_access, content, csprng),
        fields(
            address = %address,
            with_unidentified_access = unidentified_access.is_some(),
            content_length = content.len(),
        )
    )]
    pub(crate) async fn encrypt<R: Rng + CryptoRng>(
        &mut self,
        address: &ProtocolAddress,
        unidentified_access: Option<&SenderCertificate>,
        content: &[u8],
        csprng: &mut R,
    ) -> Result<OutgoingPushMessage, ServiceError> {
        let mut rng = rng();

        let session_record = self
            .protocol_store
            .load_session(address)
            .await?
            .ok_or_else(|| {
            SignalProtocolError::SessionNotFound(SessionNotFound::new(
                address.clone(),
                "encrypt",
            ))
        })?;

        let record_usable = session_record
            .has_usable_sender_chain(
                SystemTime::now(),
                SessionUsabilityRequirements::NotStale,
            )
            .unwrap_or(false);
        if !record_usable {
            Err(SignalProtocolError::SessionNotFound(SessionNotFound::new(
                address.clone(),
                "encrypt",
            )))?;
        }

        let padded_content =
            add_padding(session_record.session_version()?, content)?;

        if let Some(unindentified_access) = unidentified_access {
            let destination_registration_id =
                session_record.remote_registration_id()?;

            let message = sealed_sender_encrypt(
                address,
                unindentified_access,
                &padded_content,
                &mut self.protocol_store.clone(),
                &mut self.protocol_store,
                SystemTime::now(),
                csprng,
            )
            .await?;

            use crate::proto::envelope::Type;
            Ok(OutgoingPushMessage {
                r#type: Type::UnidentifiedSender as u32,
                destination_device_id: address.device_id(),
                destination_registration_id,
                content: BASE64_RELAXED.encode(message),
            })
        } else {
            let message = message_encrypt(
                &padded_content,
                address,
                &self.local_address,
                &mut self.protocol_store.clone(),
                &mut self.protocol_store.clone(),
                SystemTime::now(),
                &mut rng,
            )
            .await?;

            let destination_registration_id =
                session_record.remote_registration_id()?;

            let body = BASE64_RELAXED.encode(message.serialize());

            use crate::proto::envelope::Type;
            let message_type = match message.message_type() {
                CiphertextMessageType::PreKey => Type::PrekeyMessage,
                CiphertextMessageType::Whisper => Type::DoubleRatchet,
                t => panic!("Bad type: {:?}", t),
            } as u32;
            Ok(OutgoingPushMessage {
                r#type: message_type,
                destination_device_id: address.device_id(),
                destination_registration_id,
                content: body,
            })
        }
    }
}

struct Plaintext {
    metadata: Metadata,
    message: crate::proto::Content,
}

/// signal-gpui: a message padded to a multiple of 160 bytes, as for a
/// current session (Desktop's `padMessage`, for sender key messages).
pub(crate) fn pad_message(contents: &[u8]) -> Vec<u8> {
    add_padding(3, contents).expect("version 3 pads")
}

#[expect(clippy::comparison_chain)]
fn add_padding(version: u32, contents: &[u8]) -> Result<Vec<u8>, ServiceError> {
    if version < 2 {
        Err(ServiceError::PaddingVersion(version))
    } else if version == 2 {
        Ok(contents.to_vec())
    } else {
        let message_length = contents.len();
        let message_length_with_terminator = contents.len() + 1;
        let mut message_part_count = message_length_with_terminator / 160;
        if !message_length_with_terminator.is_multiple_of(160) {
            message_part_count += 1;
        }

        let message_length_with_padding = message_part_count * 160;

        let mut buffer = vec![0u8; message_length_with_padding];
        buffer[..message_length].copy_from_slice(contents);
        Iso7816::raw_pad(&mut buffer, message_length);
        Ok(buffer)
    }
}

#[expect(clippy::comparison_chain)]
fn strip_padding_version(
    version: u32,
    contents: &mut Vec<u8>,
) -> Result<(), ServiceError> {
    if version < 2 {
        Err(ServiceError::InvalidFrame {
            reason: "unknown version",
        })
    } else if version == 2 {
        Ok(())
    } else {
        strip_padding(contents)?;
        Ok(())
    }
}

fn strip_padding(contents: &mut Vec<u8>) -> Result<(), ServiceError> {
    let new_length = Iso7816::raw_unpad(contents)?.len();
    contents.resize(new_length, 0);
    Ok(())
}

/// Equivalent of `SignalServiceCipher::getPreferredProtocolAddress`
pub async fn get_preferred_protocol_address<S: SessionStore>(
    session_store: &S,
    address: &ServiceId,
    device_id: DeviceId,
) -> Result<ProtocolAddress, libsignal_protocol::error::SignalProtocolError> {
    let address = address.to_protocol_address(device_id);
    if session_store.load_session(&address).await?.is_some() {
        return Ok(address);
    }

    Ok(address)
}

/// Error thrown when the sealed sending decryption fails.
///
/// The USMC sender field is only populated when the USMC could be validated against the trust roots;
/// hence the sender information can be trusted, give or take an active attacker on the Signal
/// side.
#[derive(thiserror::Error)]
#[error("error: {inner}, usmc: {}", sender.is_some())]
pub struct SealedSenderDecryptionError {
    pub inner: SignalProtocolError,
    pub sender: Option<ProtocolAddress>,
}

impl fmt::Debug for SealedSenderDecryptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedSenderDecryptionError")
            .field("inner", &self.inner)
            .field("sender", &self.sender)
            .finish()
    }
}

impl From<SignalProtocolError> for SealedSenderDecryptionError {
    fn from(e: SignalProtocolError) -> Self {
        SealedSenderDecryptionError {
            inner: e,
            sender: None,
        }
    }
}

/// Decrypt a Sealed Sender message `ciphertext` in either the v1 or v2 format, validate its sender
/// certificate, and then decrypt the inner message payload.
///
/// This method calls [`sealed_sender_decrypt_to_usmc`] to extract the sender information, including
/// the embedded [`SenderCertificate`]. The sender certificate (signed by the [`ServerCertificate`])
/// is then validated against the `trust_root` baked into the client to ensure that the sender's
/// identity was not forged.
#[allow(clippy::too_many_arguments)]
#[tracing::instrument(
    skip(
        ciphertext,
        trust_roots,
        identity_store,
        session_store,
        pre_key_store,
        signed_pre_key_store,
        sender_key_store,
        kyber_pre_key_store
    ),
    fields(
        ciphertext = ciphertext.len(),
    )
)]
async fn sealed_sender_decrypt(
    ciphertext: &[u8],
    trust_roots: &[PublicKey],
    timestamp: Timestamp,
    local_e164: Option<String>,
    local_address: ProtocolAddress,
    identity_store: &mut dyn IdentityKeyStore,
    session_store: &mut dyn SessionStore,
    pre_key_store: &mut dyn PreKeyStore,
    signed_pre_key_store: &mut dyn SignedPreKeyStore,
    sender_key_store: &mut dyn SenderKeyStore,
    kyber_pre_key_store: &mut dyn KyberPreKeyStore,
) -> Result<SealedSenderDecryptionResult, SealedSenderDecryptionError> {
    let usmc =
        sealed_sender_decrypt_to_usmc(ciphertext, identity_store).await?;

    if !usmc
        .sender()?
        .validate_with_trust_roots(trust_roots, timestamp)?
    {
        return Err(SignalProtocolError::InvalidSealedSenderMessage(
            "trust root validation failed".to_string(),
        )
        .into());
    }

    // signal-gpui: a certificate whose sender isn't an ACI is dropped before
    // anything is decrypted, as Desktop's `unsealEnvelope` does
    // (ts/textsecure/MessageReceiver.preload.ts, commit 5f26c653). No
    // sender goes with the error, so no retry is asked for. It also keeps
    // a sender that isn't a UUID from reaching the `expect` below.
    if Aci::parse_from_service_id_string(usmc.sender()?.sender_uuid()?)
        .is_none()
    {
        return Err(SignalProtocolError::InvalidSealedSenderMessage(
            "sender certificate without an ACI".to_string(),
        )
        .into());
    }

    let local_service_id =
        ServiceId::parse_from_service_id_string(local_address.name())
            .expect("valid protocol address name");
    let is_local_uuid = local_service_id.raw_uuid()
        == usmc
            .sender()?
            .sender_uuid()?
            .parse::<Uuid>()
            // Validity checked inside certificate checker
            .expect("valid uuid");

    let is_local_e164 = match (local_e164, usmc.sender()?.sender_e164()?) {
        (Some(l), Some(s)) => l == s,
        (_, _) => false,
    };

    if (is_local_e164 || is_local_uuid)
        && usmc.sender()?.sender_device_id()? == local_address.device_id()
    {
        return Err(SignalProtocolError::SealedSenderSelfSend.into());
    }

    let remote_address = ProtocolAddress::new(
        usmc.sender()?.sender_uuid()?.to_string(),
        usmc.sender()?.sender_device_id()?,
    );

    sealed_sender_decrypt_with_validated_usmc(
        &usmc,
        &remote_address,
        &local_address,
        identity_store,
        session_store,
        pre_key_store,
        signed_pre_key_store,
        sender_key_store,
        kyber_pre_key_store,
    )
    .await
    .map_err(|inner| SealedSenderDecryptionError {
        inner,
        sender: Some(remote_address),
    })
}

#[allow(clippy::too_many_arguments)]
async fn sealed_sender_decrypt_with_validated_usmc(
    usmc: &UnidentifiedSenderMessageContent,
    remote_address: &ProtocolAddress,
    local_address: &ProtocolAddress,
    identity_store: &mut dyn IdentityKeyStore,
    session_store: &mut dyn SessionStore,
    pre_key_store: &mut dyn PreKeyStore,
    signed_pre_key_store: &mut dyn SignedPreKeyStore,
    sender_key_store: &mut dyn SenderKeyStore,
    kyber_pre_key_store: &mut dyn KyberPreKeyStore,
) -> Result<SealedSenderDecryptionResult, SignalProtocolError> {
    let mut rng = rng();

    let message = match usmc.msg_type()? {
        CiphertextMessageType::Whisper => {
            let ctext = SignalMessage::try_from(usmc.contents()?)?;
            message_decrypt_signal(
                &ctext,
                remote_address,
                local_address,
                session_store,
                identity_store,
                &mut rng,
            )
            .await?
        },
        CiphertextMessageType::PreKey => {
            let ctext = PreKeySignalMessage::try_from(usmc.contents()?)?;
            message_decrypt_prekey(
                &ctext,
                remote_address,
                local_address,
                session_store,
                identity_store,
                pre_key_store,
                signed_pre_key_store,
                kyber_pre_key_store,
                &mut rng,
            )
            .await?
            .plaintext
        },
        CiphertextMessageType::SenderKey => {
            group_decrypt(usmc.contents()?, sender_key_store, remote_address)
                .await?
        },
        CiphertextMessageType::Plaintext => {
            // Sealed sender envelope wrapping a PlaintextContent.
            // Should contain a DecryptionErrorMessage.
            let plaintext_content =
                PlaintextContent::try_from(usmc.contents()?)?;
            plaintext_content.body().to_vec()
        },
    };

    Ok(SealedSenderDecryptionResult {
        sender_uuid: usmc.sender()?.sender_uuid()?.to_string(),
        sender_e164: usmc.sender()?.sender_e164()?.map(|s| s.to_string()),
        device_id: usmc.sender()?.sender_device_id()?,
        message,
    })
}

#[cfg(test)]
mod report_spam_token_tests {
    use super::*;

    #[test]
    fn tokens_are_taken_once_and_the_oldest_go_first() {
        let first = Uuid::from_u128(1);
        keep_report_spam_token(first, vec![1]);
        assert_eq!(take_report_spam_token(first), Some(vec![1]));
        assert_eq!(take_report_spam_token(first), None);
        keep_report_spam_token(first, vec![2]);
        for n in 0..REPORT_SPAM_TOKENS_KEPT as u128 {
            keep_report_spam_token(Uuid::from_u128(1000 + n), vec![3]);
        }
        assert_eq!(take_report_spam_token(first), None);
        assert_eq!(take_report_spam_token(Uuid::from_u128(1000)), Some(vec![3]));
    }
}

#[cfg(test)]
mod received_identity_tests {
    use super::*;

    #[test]
    fn identities_are_taken_once_and_the_oldest_go_first() {
        let key = *IdentityKeyPair::generate(&mut rng()).identity_key();
        let address = |name: &str| {
            ProtocolAddress::new(name.into(), *crate::push_service::DEFAULT_DEVICE_ID)
        };
        let (ours, another) = (address("ours"), address("another"));
        let (first, theirs) = (Uuid::from_u128(1), Uuid::from_u128(2));
        keep_received_identity(&ours, first, key);
        assert_eq!(take_received_identity(first), Some(key));
        assert_eq!(take_received_identity(first), None);
        keep_received_identity(&another, theirs, key);
        keep_received_identity(&ours, first, key);
        for n in 0..RECEIVED_IDENTITIES_KEPT as u128 {
            keep_received_identity(&ours, Uuid::from_u128(1000 + n), key);
        }
        assert_eq!(take_received_identity(first), None);
        assert_eq!(take_received_identity(Uuid::from_u128(1000)), Some(key));
        assert_eq!(take_received_identity(theirs), Some(key));
    }
}
