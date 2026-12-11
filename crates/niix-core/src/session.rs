use std::time::SystemTime;

use async_trait::async_trait;
use futures_util::FutureExt;
use libsignal_protocol::{
    CiphertextMessage, CiphertextMessageType, DeviceId, Direction, Fingerprint, GenericSignedPreKey, IdentityChange,
    IdentityKey, IdentityKeyPair, IdentityKeyStore, KyberPreKeyId, KyberPreKeyRecord, KyberPreKeyStore, PreKeyBundle,
    PreKeyId, PreKeyRecord, PreKeySignalMessage, PreKeyStore, ProtocolAddress, PublicKey, SessionRecord, SessionStore,
    SessionUsabilityRequirements, SignalMessage, SignalProtocolError, SignedPreKeyId, SignedPreKeyRecord,
    SignedPreKeyStore, Timestamp, kem,
};
use prost::Message;
use rand::TryRngCore;
use rusqlite::{Connection, OptionalExtension, params};

use crate::account::{Account, verify_certificate};
use crate::db::{Database, get_setting, put_setting};
use crate::onion::OnionAddress;
use crate::wire;

const KIND_ONE_TIME: i64 = 0;
const KIND_SIGNED: i64 = 1;
const KIND_KYBER: i64 = 2;
const KEY_BUNDLE_IDS: &str = "session.bundle_ids";
const KEY_BUNDLE_AT: &str = "session.bundle_at";
const KEY_BUNDLE_RETIRED: &str = "session.bundle_retired";
const ROTATE_AFTER_MILLIS: u64 = 7 * 24 * 60 * 60 * 1000;
const KEEP_RETIRED_MILLIS: u64 = 30 * 24 * 60 * 60 * 1000;
const MAX_RETIRED: usize = 8;
const RETIRED_LEN: usize = 16;
const FINGERPRINT_VERSION: u32 = 2;
const FINGERPRINT_ITERATIONS: u32 = 5200;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("no session with that device")]
    NoSession,
    #[error("the other device's identity key has changed")]
    IdentityChanged,
    #[error("the sender could not be authenticated")]
    Unauthenticated,
    #[error("duplicate message")]
    Duplicate,
    #[error("the message could not be decrypted")]
    Invalid,
    #[error("storage error: {0}")]
    Storage(String),
}

// ---- SessionError ----
impl From<rusqlite::Error> for SessionError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

impl From<SignalProtocolError> for SessionError {
    fn from(e: SignalProtocolError) -> Self {
        match e {
            SignalProtocolError::SessionNotFound(_) => Self::NoSession,
            SignalProtocolError::UntrustedIdentity(_) => Self::IdentityChanged,
            SignalProtocolError::DuplicatedMessage(..) => Self::Duplicate,
            SignalProtocolError::InvalidState(what, detail) if what == STORAGE => Self::Storage(detail),
            _ => Self::Invalid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealedKind {
    Handshake,
    Message,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub kind: SealedKind,
    pub bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct BundleMessage {
    #[prost(bytes = "vec", tag = "1")]
    identity_key: Vec<u8>,
    #[prost(uint32, tag = "2")]
    registration_id: u32,
    #[prost(uint32, tag = "3")]
    signed_id: u32,
    #[prost(bytes = "vec", tag = "4")]
    signed_key: Vec<u8>,
    #[prost(bytes = "vec", tag = "5")]
    signed_signature: Vec<u8>,
    #[prost(uint32, tag = "6")]
    kyber_id: u32,
    #[prost(bytes = "vec", tag = "7")]
    kyber_key: Vec<u8>,
    #[prost(bytes = "vec", tag = "8")]
    kyber_signature: Vec<u8>,
    #[prost(bytes = "vec", tag = "9")]
    certificate: Vec<u8>,
}

pub struct Sessions<'a> {
    db: &'a Database,
    account: &'a Account,
}

// ---- Sessions ----
impl<'a> Sessions<'a> {
    pub fn new(db: &'a Database, account: &'a Account) -> Self {
        Self { db, account }
    }

    pub fn bundle(&self) -> Result<Vec<u8>, SessionError> {
        self.transaction(|conn| {
            let mut store = Store { conn, account: self.account };
            let (signed_id, kyber_id) = self.current_pre_keys(conn, &mut store, epoch_millis())?;
            let signed = now(store.get_signed_pre_key(signed_id.into()))?;
            let kyber = now(store.get_kyber_pre_key(kyber_id.into()))?;
            let message = BundleMessage {
                identity_key: self.account.identity().identity_key().serialize().into_vec(),
                registration_id: self.account.registration_id(),
                signed_id,
                signed_key: signed.public_key()?.serialize().into_vec(),
                signed_signature: signed.signature()?,
                kyber_id,
                kyber_key: kyber.public_key()?.serialize().into_vec(),
                kyber_signature: kyber.signature()?,
                certificate: self.account.certificate().to_vec(),
            };
            Ok(message.encode_to_vec())
        })
    }

    fn current_pre_keys(&self, conn: &Connection, store: &mut Store<'_>, now: u64) -> Result<(u32, u32), SessionError> {
        let current = bundle_ids(conn)?;
        let made_at = get_setting(conn, KEY_BUNDLE_AT)?
            .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
            .map_or(0, u64::from_be_bytes);
        let mut retired = retired_pre_keys(conn)?;
        let ids = match current {
            Some(ids) if now.saturating_sub(made_at) < ROTATE_AFTER_MILLIS => ids,
            stale => {
                if let Some((signed_id, kyber_id)) = stale {
                    retired.push(Retired { signed_id, kyber_id, at: now });
                }
                let ids = self.generate_pre_keys(store, &retired)?;
                put_setting(conn, KEY_BUNDLE_IDS, &[ids.0.to_be_bytes(), ids.1.to_be_bytes()].concat())?;
                put_setting(conn, KEY_BUNDLE_AT, &now.to_be_bytes())?;
                ids
            }
        };
        let extra = retired.len().saturating_sub(MAX_RETIRED);
        let (gone, kept): (Vec<_>, Vec<_>) = retired
            .into_iter()
            .enumerate()
            .partition(|(index, old)| *index < extra || now.saturating_sub(old.at) > KEEP_RETIRED_MILLIS);
        for (_, old) in &gone {
            conn.execute(
                "DELETE FROM signal_prekeys WHERE (kind = ?1 AND id = ?2) OR (kind = ?3 AND id = ?4)",
                params![KIND_SIGNED, old.signed_id, KIND_KYBER, old.kyber_id],
            )?;
            conn.execute(
                "DELETE FROM signal_kyber_used WHERE kyber_id = ?1 AND signed_id = ?2",
                params![old.kyber_id, old.signed_id],
            )?;
        }
        let kept: Vec<u8> = kept.iter().flat_map(|(_, old)| old.encode()).collect();
        put_setting(conn, KEY_BUNDLE_RETIRED, &kept)?;
        Ok(ids)
    }

    fn generate_pre_keys(&self, store: &mut Store<'_>, retired: &[Retired]) -> Result<(u32, u32), SessionError> {
        let mut rng = rand::rngs::OsRng.unwrap_err();
        let identity = self.account.identity().private_key();
        let (signed_id, kyber_id) = loop {
            let (signed_id, kyber_id) = (random_id()?, random_id()?);
            if !retired.iter().any(|old| old.signed_id == signed_id || old.kyber_id == kyber_id) {
                break (signed_id, kyber_id);
            }
        };
        let pair = libsignal_protocol::KeyPair::generate(&mut rng);
        let signature =
            identity.calculate_signature(&pair.public_key.serialize(), &mut rng).map_err(|_| SessionError::Invalid)?;
        let stamp = Timestamp::from_epoch_millis(epoch_millis());
        let signed = SignedPreKeyRecord::new(signed_id.into(), stamp, &pair, &signature);
        now(store.save_signed_pre_key(signed_id.into(), &signed))?;
        let kyber = KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, kyber_id.into(), identity)?;
        now(store.save_kyber_pre_key(kyber_id.into(), &kyber))?;
        Ok((signed_id, kyber_id))
    }

    pub fn begin(
        &self,
        remote: &OnionAddress,
        bundle: &[u8],
        expected: Option<&IdentityKey>,
    ) -> Result<(), SessionError> {
        let message = BundleMessage::decode(bundle).map_err(|_| SessionError::Invalid)?;
        let identity_key = IdentityKey::decode(&message.identity_key).map_err(|_| SessionError::Invalid)?;
        if !verify_certificate(remote, &identity_key, &message.certificate) {
            return Err(SessionError::Unauthenticated);
        }
        if expected.is_some_and(|expected| *expected != identity_key) {
            return Err(SessionError::IdentityChanged);
        }
        let bundle = PreKeyBundle::new(
            message.registration_id,
            device(),
            None,
            message.signed_id.into(),
            PublicKey::deserialize(&message.signed_key).map_err(|_| SessionError::Invalid)?,
            message.signed_signature,
            message.kyber_id.into(),
            kem::PublicKey::deserialize(&message.kyber_key).map_err(|_| SessionError::Invalid)?,
            message.kyber_signature,
            identity_key,
        )?;
        self.transaction(|conn| {
            let mut sessions = Store { conn, account: self.account };
            let mut identities = Store { conn, account: self.account };
            let mut rng = rand::rngs::OsRng.unwrap_err();
            now(libsignal_protocol::initiate_session(
                &address(remote),
                &address(&self.account.address()),
                &mut sessions,
                &mut identities,
                &bundle,
                SystemTime::now(),
                &mut rng,
            ))?;
            Ok(())
        })
    }

    pub fn has_session(&self, remote: &OnionAddress) -> Result<bool, SessionError> {
        let store = Store { conn: self.db.connection(), account: self.account };
        let record = now(store.load_session(&address(remote)))?;
        Ok(record.is_some_and(|r| {
            r.has_usable_sender_chain(SystemTime::now(), SessionUsabilityRequirements::NotStale).unwrap_or(false)
        }))
    }

    pub fn encrypt(&self, remote: &OnionAddress, plaintext: &[u8]) -> Result<Sealed, SessionError> {
        let padded = wire::pad(plaintext).map_err(|_| SessionError::Invalid)?;
        self.transaction(|conn| {
            let mut sessions = Store { conn, account: self.account };
            let mut identities = Store { conn, account: self.account };
            let mut rng = rand::rngs::OsRng.unwrap_err();
            let message = now(libsignal_protocol::message_encrypt(
                &padded,
                &address(remote),
                &address(&self.account.address()),
                &mut sessions,
                &mut identities,
                SystemTime::now(),
                &mut rng,
            ))?;
            let kind = match message.message_type() {
                CiphertextMessageType::PreKey => SealedKind::Handshake,
                CiphertextMessageType::Whisper => SealedKind::Message,
                _ => return Err(SessionError::Invalid),
            };
            Ok(Sealed { kind, bytes: message.serialize().to_vec() })
        })
    }

    pub fn decrypt(
        &self,
        remote: &OnionAddress,
        sealed: &Sealed,
        certificate: Option<&[u8]>,
    ) -> Result<Vec<u8>, SessionError> {
        let message = match sealed.kind {
            SealedKind::Handshake => {
                let message =
                    PreKeySignalMessage::try_from(sealed.bytes.as_slice()).map_err(|_| SessionError::Invalid)?;
                let certificate = certificate.ok_or(SessionError::Unauthenticated)?;
                if !verify_certificate(remote, message.identity_key(), certificate) {
                    return Err(SessionError::Unauthenticated);
                }
                CiphertextMessage::PreKeySignalMessage(message)
            }
            SealedKind::Message => CiphertextMessage::SignalMessage(
                SignalMessage::try_from(sealed.bytes.as_slice()).map_err(|_| SessionError::Invalid)?,
            ),
        };
        self.transaction(|conn| {
            let mut sessions = Store { conn, account: self.account };
            let mut identities = Store { conn, account: self.account };
            let mut pre_keys = Store { conn, account: self.account };
            let signed = Store { conn, account: self.account };
            let mut kyber = Store { conn, account: self.account };
            let mut rng = rand::rngs::OsRng.unwrap_err();
            let padded = now(libsignal_protocol::message_decrypt(
                &message,
                &address(remote),
                &address(&self.account.address()),
                &mut sessions,
                &mut identities,
                &mut pre_keys,
                &signed,
                &mut kyber,
                &mut rng,
            ))?;
            Ok(wire::unpad(&padded).map_err(|_| SessionError::Invalid)?.to_vec())
        })
    }

    pub fn forget(&self, remote: &OnionAddress) -> Result<(), SessionError> {
        self.db.connection().execute("DELETE FROM signal_sessions WHERE address = ?1", [remote.to_base32()])?;
        Ok(())
    }

    pub fn remote_identity(&self, remote: &OnionAddress) -> Result<Option<IdentityKey>, SessionError> {
        let store = Store { conn: self.db.connection(), account: self.account };
        now(store.get_identity(&address(remote)))
    }

    pub fn accept_identity(&self, remote: &OnionAddress, identity_key: &IdentityKey) -> Result<(), SessionError> {
        self.transaction(|conn| {
            let name = remote.to_base32();
            conn.execute("DELETE FROM signal_sessions WHERE address = ?1", [&name])?;
            conn.execute(
                "INSERT INTO signal_identities (address, identity_key) VALUES (?1, ?2)
                 ON CONFLICT(address) DO UPDATE SET identity_key = excluded.identity_key",
                params![name, identity_key.serialize().as_ref()],
            )?;
            Ok(())
        })
    }

    pub fn safety_number(&self, remote: &OnionAddress) -> Result<Option<String>, SessionError> {
        let Some(theirs) = self.remote_identity(remote)? else {
            return Ok(None);
        };
        let fingerprint = Fingerprint::new(
            FINGERPRINT_VERSION,
            FINGERPRINT_ITERATIONS,
            self.account.address().public_key_bytes(),
            self.account.identity().identity_key(),
            remote.public_key_bytes(),
            &theirs,
        )
        .map_err(|_| SessionError::Invalid)?;
        Ok(Some(fingerprint.display_string().map_err(|_| SessionError::Invalid)?))
    }

    fn transaction<T>(&self, work: impl FnOnce(&Connection) -> Result<T, SessionError>) -> Result<T, SessionError> {
        let tx = self.db.connection().unchecked_transaction()?;
        let out = work(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

fn device() -> DeviceId {
    DeviceId::new(1).unwrap_or_else(|_| unreachable_device())
}

#[allow(clippy::panic)]
fn unreachable_device() -> DeviceId {
    panic!("device id 1 rejected")
}

fn address(onion: &OnionAddress) -> ProtocolAddress {
    ProtocolAddress::new(onion.to_base32(), device())
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn random_id() -> Result<u32, SessionError> {
    let bytes: [u8; 4] = crate::random::array().map_err(|e| SessionError::Storage(e.to_string()))?;
    Ok((u32::from_be_bytes(bytes) & 0x00FF_FFFF).max(1))
}

fn now<T>(future: impl Future<Output = Result<T, SignalProtocolError>>) -> Result<T, SessionError> {
    match future.now_or_never() {
        Some(result) => Ok(result?),
        None => Err(SessionError::Storage("a session operation did not complete".into())),
    }
}

const STORAGE: &str = "niix-storage";

fn storage(e: rusqlite::Error) -> SignalProtocolError {
    SignalProtocolError::InvalidState(STORAGE, e.to_string())
}

struct Store<'a> {
    conn: &'a Connection,
    account: &'a Account,
}

// ---- Store ----
impl Store<'_> {
    fn pre_key(&self, kind: i64, id: u32) -> Result<Option<Vec<u8>>, SignalProtocolError> {
        self.conn
            .query_row("SELECT record FROM signal_prekeys WHERE kind = ?1 AND id = ?2", params![kind, id], |r| r.get(0))
            .optional()
            .map_err(storage)
    }

    fn save_pre_key_record(&self, kind: i64, id: u32, record: &[u8]) -> Result<(), SignalProtocolError> {
        self.conn
            .execute(
                "INSERT INTO signal_prekeys (kind, id, record) VALUES (?1, ?2, ?3)
                 ON CONFLICT(kind, id) DO UPDATE SET record = excluded.record",
                params![kind, id, record],
            )
            .map(|_| ())
            .map_err(storage)
    }
}

#[async_trait(?Send)]
impl IdentityKeyStore for Store<'_> {
    async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair, SignalProtocolError> {
        Ok(*self.account.identity())
    }

    async fn get_local_registration_id(&self) -> Result<u32, SignalProtocolError> {
        Ok(self.account.registration_id())
    }

    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange, SignalProtocolError> {
        let previous = self.get_identity(address).await?;
        self.conn
            .execute(
                "INSERT INTO signal_identities (address, identity_key) VALUES (?1, ?2)
                 ON CONFLICT(address) DO UPDATE SET identity_key = excluded.identity_key",
                params![address.name(), identity.serialize().as_ref()],
            )
            .map_err(storage)?;
        Ok(IdentityChange::from_changed(previous.is_some_and(|p| p != *identity)))
    }

    async fn is_trusted_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        _direction: Direction,
    ) -> Result<bool, SignalProtocolError> {
        Ok(self.get_identity(address).await?.is_none_or(|known| known == *identity))
    }

    async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>, SignalProtocolError> {
        let key: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT identity_key FROM signal_identities WHERE address = ?1", [address.name()], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        key.map(|k| IdentityKey::decode(&k)).transpose()
    }
}

#[async_trait(?Send)]
impl SessionStore for Store<'_> {
    async fn load_session(&self, address: &ProtocolAddress) -> Result<Option<SessionRecord>, SignalProtocolError> {
        let record: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT record FROM signal_sessions WHERE address = ?1", [address.name()], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        record.map(|r| SessionRecord::deserialize(&r)).transpose()
    }

    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        record: &SessionRecord,
    ) -> Result<(), SignalProtocolError> {
        self.conn
            .execute(
                "INSERT INTO signal_sessions (address, record) VALUES (?1, ?2)
                 ON CONFLICT(address) DO UPDATE SET record = excluded.record",
                params![address.name(), record.serialize()?],
            )
            .map(|_| ())
            .map_err(storage)
    }
}

#[async_trait(?Send)]
impl PreKeyStore for Store<'_> {
    async fn get_pre_key(&self, id: PreKeyId) -> Result<PreKeyRecord, SignalProtocolError> {
        let record = self.pre_key(KIND_ONE_TIME, id.into())?.ok_or(SignalProtocolError::InvalidPreKeyId)?;
        PreKeyRecord::deserialize(&record)
    }

    async fn save_pre_key(&mut self, id: PreKeyId, record: &PreKeyRecord) -> Result<(), SignalProtocolError> {
        self.save_pre_key_record(KIND_ONE_TIME, id.into(), &record.serialize()?)
    }

    async fn remove_pre_key(&mut self, id: PreKeyId) -> Result<(), SignalProtocolError> {
        self.conn
            .execute("DELETE FROM signal_prekeys WHERE kind = ?1 AND id = ?2", params![KIND_ONE_TIME, u32::from(id)])
            .map(|_| ())
            .map_err(storage)
    }
}

#[async_trait(?Send)]
impl SignedPreKeyStore for Store<'_> {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> Result<SignedPreKeyRecord, SignalProtocolError> {
        let record = self.pre_key(KIND_SIGNED, id.into())?.ok_or(SignalProtocolError::InvalidSignedPreKeyId)?;
        SignedPreKeyRecord::deserialize(&record)
    }

    async fn save_signed_pre_key(
        &mut self,
        id: SignedPreKeyId,
        record: &SignedPreKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        self.save_pre_key_record(KIND_SIGNED, id.into(), &record.serialize()?)
    }
}

#[async_trait(?Send)]
impl KyberPreKeyStore for Store<'_> {
    async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> Result<KyberPreKeyRecord, SignalProtocolError> {
        let record = self.pre_key(KIND_KYBER, id.into())?.ok_or(SignalProtocolError::InvalidKyberPreKeyId)?;
        KyberPreKeyRecord::deserialize(&record)
    }

    async fn save_kyber_pre_key(
        &mut self,
        id: KyberPreKeyId,
        record: &KyberPreKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        self.save_pre_key_record(KIND_KYBER, id.into(), &record.serialize()?)
    }

    async fn mark_kyber_pre_key_used(
        &mut self,
        kyber_id: KyberPreKeyId,
        signed_id: SignedPreKeyId,
        base_key: &PublicKey,
    ) -> Result<(), SignalProtocolError> {
        let inserted = self
            .conn
            .execute(
                "INSERT OR IGNORE INTO signal_kyber_used (kyber_id, signed_id, base_key) VALUES (?1, ?2, ?3)",
                params![u32::from(kyber_id), u32::from(signed_id), base_key.serialize().as_ref()],
            )
            .map_err(storage)?;
        if inserted == 0 {
            return Err(SignalProtocolError::InvalidMessage(
                CiphertextMessageType::PreKey,
                "reused base key".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retired {
    signed_id: u32,
    kyber_id: u32,
    at: u64,
}

// ---- Retired ----
impl Retired {
    fn encode(&self) -> [u8; RETIRED_LEN] {
        let mut out = [0u8; RETIRED_LEN];
        let (ids, at) = out.split_at_mut(8);
        let (signed, kyber) = ids.split_at_mut(4);
        signed.copy_from_slice(&self.signed_id.to_be_bytes());
        kyber.copy_from_slice(&self.kyber_id.to_be_bytes());
        at.copy_from_slice(&self.at.to_be_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (signed, rest) = bytes.split_at_checked(4)?;
        let (kyber, at) = rest.split_at_checked(4)?;
        Some(Self {
            signed_id: u32::from_be_bytes(signed.try_into().ok()?),
            kyber_id: u32::from_be_bytes(kyber.try_into().ok()?),
            at: u64::from_be_bytes(at.try_into().ok()?),
        })
    }
}

fn retired_pre_keys(conn: &Connection) -> Result<Vec<Retired>, SessionError> {
    let stored = get_setting(conn, KEY_BUNDLE_RETIRED)?.unwrap_or_default();
    Ok(stored.chunks_exact(RETIRED_LEN).filter_map(Retired::decode).collect())
}

fn bundle_ids(conn: &Connection) -> Result<Option<(u32, u32)>, SessionError> {
    let value = get_setting(conn, KEY_BUNDLE_IDS)?;
    let Some(value) = value else { return Ok(None) };
    let (a, b) = value.split_at_checked(4).ok_or_else(|| SessionError::Storage("bundle ids".into()))?;
    let a: [u8; 4] = a.try_into().map_err(|_| SessionError::Storage("bundle ids".into()))?;
    let b: [u8; 4] = b.try_into().map_err(|_| SessionError::Storage("bundle ids".into()))?;
    Ok(Some((u32::from_be_bytes(a), u32::from_be_bytes(b))))
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    struct Device {
        db: Database,
        account: Account,
    }

    impl Device {
        fn new() -> Self {
            Self { db: Database::open_in_memory(&[9; 32]).unwrap(), account: Account::generate().unwrap() }
        }
        fn sessions(&self) -> Sessions<'_> {
            Sessions::new(&self.db, &self.account)
        }
        fn address(&self) -> OnionAddress {
            self.account.address()
        }
    }

    fn connect(alice: &Device, bob: &Device) {
        let bundle = bob.sessions().bundle().unwrap();
        alice.sessions().begin(&bob.address(), &bundle, None).unwrap();
        let first = alice.sessions().encrypt(&bob.address(), b"hello").unwrap();
        assert_eq!(first.kind, SealedKind::Handshake);
        let cert = alice.account.certificate();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &first, Some(&cert)).unwrap(), b"hello");
    }

    #[test]
    fn pre_keys_rotate_and_a_handshake_begun_before_still_opens() {
        let (alice, bob) = (Device::new(), Device::new());
        let bundle = bob.sessions().bundle().unwrap();
        assert_eq!(bob.sessions().bundle().unwrap(), bundle);
        alice.sessions().begin(&bob.address(), &bundle, None).unwrap();

        let conn = bob.db.connection();
        let mut store = Store { conn, account: &bob.account };
        let before = bundle_ids(conn).unwrap().unwrap();
        let later = epoch_millis() + ROTATE_AFTER_MILLIS + 1;
        let after = bob.sessions().current_pre_keys(conn, &mut store, later).unwrap();
        assert_ne!(before.0, after.0);
        assert_ne!(before.1, after.1);
        assert_ne!(bob.sessions().bundle().unwrap(), bundle);

        let first = alice.sessions().encrypt(&bob.address(), b"hello").unwrap();
        assert_eq!(first.kind, SealedKind::Handshake);
        let cert = alice.account.certificate();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &first, Some(&cert)).unwrap(), b"hello");

        let count = |id: u32| -> i64 {
            conn.query_row("SELECT count(*) FROM signal_prekeys WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(count(before.0), 1);
        let much_later = later + ROTATE_AFTER_MILLIS + KEEP_RETIRED_MILLIS + 2;
        bob.sessions().current_pre_keys(conn, &mut store, much_later).unwrap();
        assert_eq!(count(before.0), 0);
        assert_eq!(count(before.1), 0);
        assert_eq!(count(after.0), 1);
    }

    #[test]
    fn two_devices_talk_both_ways() {
        let (alice, bob) = (Device::new(), Device::new());
        assert!(!alice.sessions().has_session(&bob.address()).unwrap());
        assert!(matches!(alice.sessions().encrypt(&bob.address(), b"x"), Err(SessionError::NoSession)));
        connect(&alice, &bob);
        assert!(alice.sessions().has_session(&bob.address()).unwrap());
        assert!(bob.sessions().has_session(&alice.address()).unwrap());

        let reply = bob.sessions().encrypt(&alice.address(), b"hi alice").unwrap();
        assert_eq!(reply.kind, SealedKind::Message);
        assert_eq!(alice.sessions().decrypt(&bob.address(), &reply, None).unwrap(), b"hi alice");
        for i in 0..50u32 {
            let text = format!("message {i}");
            let (from, to) = if i % 3 == 0 { (&bob, &alice) } else { (&alice, &bob) };
            let sealed = from.sessions().encrypt(&to.address(), text.as_bytes()).unwrap();
            assert_eq!(sealed.kind, SealedKind::Message);
            assert_eq!(to.sessions().decrypt(&from.address(), &sealed, None).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn the_bundle_is_stable_and_ciphertext_hides_length() {
        let (alice, bob) = (Device::new(), Device::new());
        assert_eq!(bob.sessions().bundle().unwrap(), bob.sessions().bundle().unwrap());
        connect(&alice, &bob);
        let reply = bob.sessions().encrypt(&alice.address(), b"ok").unwrap();
        alice.sessions().decrypt(&bob.address(), &reply, None).unwrap();
        let short = alice.sessions().encrypt(&bob.address(), b"k").unwrap();
        let longer = alice.sessions().encrypt(&bob.address(), &[b'a'; 400]).unwrap();
        assert_eq!(short.bytes.len(), longer.bytes.len());
        let empty = alice.sessions().encrypt(&bob.address(), b"").unwrap();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &empty, None).unwrap(), b"");
    }

    #[test]
    fn out_of_order_and_duplicates() {
        let (alice, bob) = (Device::new(), Device::new());
        connect(&alice, &bob);
        let reply = bob.sessions().encrypt(&alice.address(), b"ok").unwrap();
        alice.sessions().decrypt(&bob.address(), &reply, None).unwrap();

        let one = alice.sessions().encrypt(&bob.address(), b"one").unwrap();
        let two = alice.sessions().encrypt(&bob.address(), b"two").unwrap();
        let three = alice.sessions().encrypt(&bob.address(), b"three").unwrap();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &three, None).unwrap(), b"three");
        assert_eq!(bob.sessions().decrypt(&alice.address(), &one, None).unwrap(), b"one");
        assert!(matches!(bob.sessions().decrypt(&alice.address(), &one, None), Err(SessionError::Duplicate)));
        assert_eq!(bob.sessions().decrypt(&alice.address(), &two, None).unwrap(), b"two");
    }

    #[test]
    fn a_forged_message_changes_nothing() {
        let (alice, bob) = (Device::new(), Device::new());
        connect(&alice, &bob);
        let good = alice.sessions().encrypt(&bob.address(), b"real").unwrap();
        for i in [0, good.bytes.len() / 2, good.bytes.len() - 1] {
            let mut bad = good.clone();
            bad.bytes[i] ^= 0x40;
            assert!(bob.sessions().decrypt(&alice.address(), &bad, None).is_err(), "byte {i}");
        }
        assert!(bob.sessions().decrypt(&alice.address(), &Sealed { kind: good.kind, bytes: vec![] }, None).is_err());
        let cert = alice.account.certificate();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &good, Some(&cert)).unwrap(), b"real");
    }

    #[test]
    fn nobody_can_speak_under_another_address() {
        let (alice, bob, mallory) = (Device::new(), Device::new(), Device::new());
        let bundle = bob.sessions().bundle().unwrap();

        let hers = mallory.sessions().bundle().unwrap();
        assert!(matches!(alice.sessions().begin(&bob.address(), &hers, None), Err(SessionError::Unauthenticated)));

        mallory.sessions().begin(&bob.address(), &bundle, None).unwrap();
        let forged = mallory.sessions().encrypt(&bob.address(), b"it's alice, honest").unwrap();
        let her_cert = mallory.account.certificate();
        let alice_cert = alice.account.certificate();
        for cert in [Some(&her_cert[..]), Some(&alice_cert[..]), None] {
            assert!(matches!(
                bob.sessions().decrypt(&alice.address(), &forged, cert),
                Err(SessionError::Unauthenticated)
            ));
        }
        assert!(!bob.sessions().has_session(&alice.address()).unwrap());
        assert!(bob.sessions().decrypt(&mallory.address(), &forged, Some(&her_cert)).is_ok());
    }

    #[test]
    fn a_contact_code_pins_the_identity_key() {
        let (alice, bob) = (Device::new(), Device::new());
        let bundle = bob.sessions().bundle().unwrap();
        let wrong = *alice.account.identity().identity_key();
        assert!(matches!(
            alice.sessions().begin(&bob.address(), &bundle, Some(&wrong)),
            Err(SessionError::IdentityChanged)
        ));
        let right = bob.account.contact_code().identity_key;
        alice.sessions().begin(&bob.address(), &bundle, Some(&right)).unwrap();
    }

    #[test]
    fn a_changed_identity_is_refused_until_accepted() {
        let (alice, bob) = (Device::new(), Device::new());
        connect(&alice, &bob);
        let seed = bob.account.onion_key().to_bytes();
        let reinstalled_db = Database::open_in_memory(&[9; 32]).unwrap();
        let fresh = Account::generate().unwrap();
        reinstalled_db.set_setting("account.onion_key", &seed).unwrap();
        reinstalled_db.set_setting("account.identity_key", &fresh.identity().serialize()).unwrap();
        reinstalled_db.set_setting("account.registration_id", &fresh.registration_id().to_be_bytes()).unwrap();
        let bob2 = Device { account: Account::load(&reinstalled_db).unwrap().unwrap(), db: reinstalled_db };
        assert_eq!(bob2.address(), bob.address());

        let bundle = bob2.sessions().bundle().unwrap();
        assert!(matches!(alice.sessions().begin(&bob.address(), &bundle, None), Err(SessionError::IdentityChanged)));
        let before = alice.sessions().safety_number(&bob.address()).unwrap().unwrap();

        alice.sessions().accept_identity(&bob.address(), bob2.account.identity().identity_key()).unwrap();
        alice.sessions().begin(&bob.address(), &bundle, None).unwrap();
        let sealed = alice.sessions().encrypt(&bob.address(), b"again").unwrap();
        let cert = alice.account.certificate();
        assert_eq!(bob2.sessions().decrypt(&alice.address(), &sealed, Some(&cert)).unwrap(), b"again");
        assert_ne!(alice.sessions().safety_number(&bob.address()).unwrap().unwrap(), before);
    }

    #[test]
    fn a_replayed_handshake_is_refused() {
        let (alice, bob) = (Device::new(), Device::new());
        let bundle = bob.sessions().bundle().unwrap();
        alice.sessions().begin(&bob.address(), &bundle, None).unwrap();
        let first = alice.sessions().encrypt(&bob.address(), b"hello").unwrap();
        let cert = alice.account.certificate();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &first, Some(&cert)).unwrap(), b"hello");
        assert!(bob.sessions().decrypt(&alice.address(), &first, Some(&cert)).is_err());
        let reply = bob.sessions().encrypt(&alice.address(), b"hi").unwrap();
        assert_eq!(alice.sessions().decrypt(&bob.address(), &reply, None).unwrap(), b"hi");
    }

    #[test]
    fn safety_numbers_match_on_both_sides() {
        let (alice, bob) = (Device::new(), Device::new());
        assert_eq!(alice.sessions().safety_number(&bob.address()).unwrap(), None);
        connect(&alice, &bob);
        let a = alice.sessions().safety_number(&bob.address()).unwrap().unwrap();
        let b = bob.sessions().safety_number(&alice.address()).unwrap().unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 60);
        assert!(a.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn sessions_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alice.db");
        let bob = Device::new();
        let sealed = {
            let db = Database::open(&path, &[5; 32]).unwrap();
            let account = Account::generate().unwrap();
            account.save(&db).unwrap();
            let alice = Device { db, account };
            connect(&alice, &bob);
            let reply = bob.sessions().encrypt(&alice.address(), b"before").unwrap();
            alice.sessions().decrypt(&bob.address(), &reply, None).unwrap();
            let address = alice.address();
            alice.db.close().unwrap();
            bob.sessions().encrypt(&address, b"while you were closed").unwrap()
        };
        let db = Database::open(&path, &[5; 32]).unwrap();
        let account = Account::load(&db).unwrap().unwrap();
        let alice = Device { db, account };
        assert_eq!(alice.sessions().decrypt(&bob.address(), &sealed, None).unwrap(), b"while you were closed");
        let out = alice.sessions().encrypt(&bob.address(), b"back").unwrap();
        assert_eq!(bob.sessions().decrypt(&alice.address(), &out, None).unwrap(), b"back");
    }
}
