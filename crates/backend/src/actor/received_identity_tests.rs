//! Which identity key a message was decrypted under, with libsignal's own
//! sessions: the vendored cipher's `IdentityWatcher`, whose crate can't run
//! tests of its own (its dev-dependencies are removed).

use presage::libsignal_service::cipher::IdentityWatcher;
use presage::libsignal_service::protocol::*;

/// Takes a changed key, as the app's store does (`OnNewIdentity::Trust`);
/// libsignal's own test store refuses one.
struct Trusting(InMemIdentityKeyStore);

#[async_trait::async_trait(?Send)]
impl IdentityKeyStore for Trusting {
    async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair, SignalProtocolError> {
        self.0.get_identity_key_pair().await
    }
    async fn get_local_registration_id(&self) -> Result<u32, SignalProtocolError> {
        self.0.get_local_registration_id().await
    }
    async fn save_identity(&mut self, address: &ProtocolAddress, key: &IdentityKey) -> Result<IdentityChange, SignalProtocolError> {
        self.0.save_identity(address, key).await
    }
    async fn is_trusted_identity(&self, _: &ProtocolAddress, _: &IdentityKey, _: Direction) -> Result<bool, SignalProtocolError> {
        Ok(true)
    }
    async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>, SignalProtocolError> {
        self.0.get_identity(address).await
    }
}

fn address(name: &str) -> ProtocolAddress {
    ProtocolAddress::new(name.to_owned(), DeviceId::new(1).unwrap())
}

fn store() -> InMemSignalProtocolStore {
    InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rand::rng()), 1)
        .unwrap()
}

/// A bundle for `store`, whose keys it saves under `id`.
async fn bundle(
    store: &mut InMemSignalProtocolStore,
    id: u32,
) -> PreKeyBundle {
    let mut rng = rand::rng();
    let identity = store.get_identity_key_pair().await.unwrap();
    let sign = |key: &[u8]| {
        identity
            .private_key()
            .calculate_signature(key, &mut rand::rng())
            .unwrap()
    };
    let one_time = KeyPair::generate(&mut rng);
    let signed = KeyPair::generate(&mut rng);
    let kyber = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng);
    let signed_signature = sign(&signed.public_key.serialize());
    let kyber_signature = sign(&kyber.public_key.serialize());
    let now = Timestamp::from_epoch_millis(1);
    store
        .save_pre_key(id.into(), &PreKeyRecord::new(id.into(), &one_time))
        .await
        .unwrap();
    store
        .save_signed_pre_key(
            id.into(),
            &SignedPreKeyRecord::new(
                id.into(),
                now,
                &signed,
                &signed_signature,
            ),
        )
        .await
        .unwrap();
    store
        .save_kyber_pre_key(
            id.into(),
            &KyberPreKeyRecord::new(
                id.into(),
                now,
                &kyber,
                &kyber_signature,
            ),
        )
        .await
        .unwrap();
    PreKeyBundle::new(
        1,
        DeviceId::new(1).unwrap(),
        Some((id.into(), one_time.public_key)),
        id.into(),
        signed.public_key,
        signed_signature.to_vec(),
        id.into(),
        kyber.public_key,
        kyber_signature.to_vec(),
        *identity.identity_key(),
    )
    .unwrap()
}

async fn encrypt(
    store: &mut InMemSignalProtocolStore,
    from: &ProtocolAddress,
    to: &ProtocolAddress,
) -> CiphertextMessage {
    message_encrypt(
        b"hi",
        to,
        from,
        &mut store.session_store,
        &mut store.identity_store,
        std::time::SystemTime::now(),
        &mut rand::rng(),
    )
    .await
    .unwrap()
}

/// Decrypts, returning what the watcher saw.
async fn decrypt(
    store: &mut InMemSignalProtocolStore,
    from: &ProtocolAddress,
    to: &ProtocolAddress,
    message: &CiphertextMessage,
) -> Option<IdentityKey> {
    let mut identities = IdentityWatcher::new(Trusting(store.identity_store.clone()));
    match message {
        CiphertextMessage::PreKeySignalMessage(message) => {
            message_decrypt_prekey(
                message,
                from,
                to,
                &mut store.session_store,
                &mut identities,
                &mut store.pre_key_store,
                &store.signed_pre_key_store,
                &mut store.kyber_pre_key_store,
                &mut rand::rng(),
            )
            .await
            .unwrap();
        },
        CiphertextMessage::SignalMessage(message) => {
            message_decrypt_signal(
                message,
                from,
                to,
                &mut store.session_store,
                &mut identities,
                &mut rand::rng(),
            )
            .await
            .unwrap();
        },
        _ => panic!("not a session message"),
    }
    let received = identities.received;
    store.identity_store = identities.store.0;
    received
}

/// Someone sets Signal up again, and a message from before comes late.
#[tokio::test]
async fn a_message_on_an_archived_session_names_its_key() {
    let (alice, bob) = (address("alice"), address("bob"));
    let (mut ours, mut before, mut after) = (store(), store(), store());
    for (id, theirs) in [(1, &mut before), (2, &mut after)] {
        let bundle = bundle(&mut ours, id).await;
        process_prekey_bundle(
            &bob,
            &alice,
            &mut theirs.session_store,
            &mut theirs.identity_store,
            &bundle,
            std::time::SystemTime::now(),
            &mut rand::rng(),
        )
        .await
        .unwrap();
    }
    let first = encrypt(&mut before, &alice, &bob).await;
    let late = encrypt(&mut before, &alice, &bob).await;
    let new = encrypt(&mut after, &alice, &bob).await;
    let old_key = *before.get_identity_key_pair().await.unwrap().identity_key();
    let new_key = *after.get_identity_key_pair().await.unwrap().identity_key();

    assert_eq!(decrypt(&mut ours, &alice, &bob, &first).await, Some(old_key));
    assert_eq!(decrypt(&mut ours, &alice, &bob, &new).await, Some(new_key));
    assert_eq!(
        decrypt(&mut ours, &alice, &bob, &late).await,
        Some(old_key)
    );
    // The key we trust stays the new one.
    assert_eq!(ours.get_identity(&alice).await.unwrap(), Some(new_key));
}
