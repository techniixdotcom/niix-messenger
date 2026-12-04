//! Receiving while locked.
//!
//! With a passcode, the database is only open after unlocking, and with it the Signal sessions
//! that decrypt messages. So that messages still arrive while NiiX is locked (after the phone
//! restarts, or Android ends the app), a small part is kept outside the database:
//!
//! - **The locked state**: the onion service's key, and the mailboxes this device listens on
//!   with its relays. Sealed with a key from the device secret alone (the phone's keystore, the
//!   desktop keyring), not the passcode, so it can be used while locked. Someone who can run code
//!   as the app could take it without the passcode, though not read any message: messages need
//!   the Signal sessions, which are in the database. "Disconnect when locked" deletes it.
//! - **The locked inbox**: what arrives while locked, still Signal-encrypted, each record sealed
//!   again with the same key. On unlocking it is taken in as if it had just arrived, and deleted.
//!
//! While locked, a direct delivery is acknowledged as soon as it is in the inbox: the sender
//! counts it as delivered. Files wait until NiiX is unlocked; so does anyone with no session
//! yet, since starting one needs the keys in the database. A call can't be read while locked,
//! but it can ring: a contact allowed to call sends a token made with the ring key this device
//! gave them (see [`crate::ring`]), and the device shows only that a call is coming in. The
//! caller tries the offer again until the device is unlocked and it comes through.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use prost::Message as _;
use sha2::Sha256;
use tokio::sync::{Notify, watch};
use zeroize::Zeroizing;

use crate::nostr::{self, Filter, RelaySaid, RelayUrl, client};
use crate::onion::OnionAddress;
use crate::proto::{self, AckStatus, Frame, frame};
use crate::random;
use crate::ring;
use crate::transport::{RelayConnection, Transport};
use crate::wire;

/// The locked state's file, in the data directory.
pub const STATE_FILE: &str = "locked";
/// The locked inbox's file, in the data directory.
pub const INBOX_FILE: &str = "inbox";
/// The most the inbox holds; past this, deliveries are turned away to be tried again later.
pub const MAX_INBOX_BYTES: u64 = 64 * 1024 * 1024;
/// The largest single record.
const MAX_RECORD: usize = 512 * 1024;
const NONCE_LEN: usize = 24;
const KEY_LABEL: &[u8] = b"niix-locked-v1";
const RECORD_LABEL: &[u8] = b"niix-locked-record-v1";
const STATE_LABEL: &[u8] = b"niix-locked-state-v1";
/// How long a direct connection may stay quiet while locked.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const LOOK_BACK_SECS: u64 = 6 * 60 * 60;
const RECONNECT_FIRST: Duration = Duration::from_secs(5);
const RECONNECT_MOST: Duration = Duration::from_secs(5 * 60);
const QUIET_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The longest a locked device rings for one ring.
const RING_FOR: Duration = Duration::from_secs(70);
/// How many ring nonces are remembered, to refuse one used again.
const SEEN_RINGS: usize = 1024;

/// What can go wrong with the locked files.
#[derive(Debug, thiserror::Error)]
pub enum LockedError {
    /// The file can't be read or written.
    #[error("storage error: {0}")]
    Io(#[from] std::io::Error),
    /// The file isn't one this device sealed.
    #[error("the locked state can't be opened")]
    Damaged,
}

/// The key the locked files are sealed with, from the device secret.
pub fn locked_key(device_secret: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(Some(KEY_LABEL), device_secret);
    let mut key = Zeroizing::new([0u8; 32]);
    let _ = hk.expand(b"key", key.as_mut());
    key
}

fn seal(key: &[u8; 32], label: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).ok()?;
    let nonce: [u8; NONCE_LEN] = random::array().ok()?;
    let sealed = cipher.encrypt(&XNonce::from(nonce), Payload { msg: plain, aad: label }).ok()?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Some(out)
}

fn open(key: &[u8; 32], label: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, body) = sealed.split_at_checked(NONCE_LEN)?;
    let nonce: [u8; NONCE_LEN] = nonce.try_into().ok()?;
    let cipher = XChaCha20Poly1305::new_from_slice(key).ok()?;
    cipher.decrypt(&XNonce::from(nonce), Payload { msg: body, aad: label }).ok()
}

/// What the locked service needs: the onion key, the mailboxes, the relays.
#[derive(Clone, PartialEq, Eq)]
pub struct LockedState {
    /// The onion service's key seed.
    pub onion_seed: Zeroizing<[u8; 32]>,
    /// The mailboxes this device listens on: the device each is for, and its secret.
    pub mailboxes: Vec<(OnionAddress, Zeroizing<[u8; 32]>)>,
    /// The relays it listens on; none if offline delivery is off.
    pub relays: Vec<RelayUrl>,
    /// The seed its decoy buckets come from.
    pub decoy_seed: Zeroizing<[u8; 32]>,
    /// For each relay, when it last sent everything it had.
    pub caught_up: HashMap<String, u64>,
    /// The ring keys of the contacts allowed to call, without saying whose.
    pub ring_keys: Vec<Zeroizing<[u8; 32]>>,
}

impl std::fmt::Debug for LockedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockedState")
            .field("mailboxes", &self.mailboxes.len())
            .field("relays", &self.relays)
            .field("ring_keys", &self.ring_keys.len())
            .finish()
    }
}

impl LockedState {
    fn to_proto(&self) -> proto::LockedState {
        proto::LockedState {
            onion_seed: self.onion_seed.to_vec(),
            mailboxes: self
                .mailboxes
                .iter()
                .map(|(device, secret)| proto::LockedMailbox { device: device.to_base32(), secret: secret.to_vec() })
                .collect(),
            relays: self.relays.iter().map(|r| r.as_str().to_owned()).collect(),
            decoy_seed: self.decoy_seed.to_vec(),
            caught_up: self
                .caught_up
                .iter()
                .map(|(relay, at)| proto::LockedCaughtUp { relay: relay.clone(), at: *at })
                .collect(),
            ring_keys: self.ring_keys.iter().map(|k| k.to_vec()).collect(),
        }
    }

    fn from_proto(p: &proto::LockedState) -> Option<Self> {
        let seed = |b: &[u8]| <[u8; 32]>::try_from(b).ok().map(Zeroizing::new);
        Some(Self {
            onion_seed: seed(&p.onion_seed)?,
            mailboxes: p
                .mailboxes
                .iter()
                .filter_map(|m| Some((OnionAddress::parse(&m.device).ok()?, seed(&m.secret)?)))
                .collect(),
            relays: p.relays.iter().filter_map(|r| RelayUrl::parse(r)).collect(),
            decoy_seed: seed(&p.decoy_seed)?,
            caught_up: p.caught_up.iter().map(|c| (c.relay.clone(), c.at)).collect(),
            ring_keys: p.ring_keys.iter().filter_map(|k| seed(k)).collect(),
        })
    }

    /// Writes the state to `dir`, sealed, replacing the old one in one step.
    pub fn save(&self, dir: &Path, key: &[u8; 32]) -> Result<(), LockedError> {
        let plain = Zeroizing::new(self.to_proto().encode_to_vec());
        let sealed = seal(key, STATE_LABEL, &plain).ok_or(LockedError::Damaged)?;
        write_private(&dir.join(STATE_FILE), &sealed)?;
        Ok(())
    }

    /// Reads the state from `dir`; `None` if there is none.
    pub fn load(dir: &Path, key: &[u8; 32]) -> Result<Option<Self>, LockedError> {
        let sealed = match std::fs::read(dir.join(STATE_FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let plain = Zeroizing::new(open(key, STATE_LABEL, &sealed).ok_or(LockedError::Damaged)?);
        let parsed = proto::LockedState::decode(plain.as_slice()).map_err(|_| LockedError::Damaged)?;
        Self::from_proto(&parsed).map(Some).ok_or(LockedError::Damaged)
    }

    /// Deletes the state from `dir`: nothing can be received while locked any more.
    pub fn delete(dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(dir.join(STATE_FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The inbox of what arrived while locked: records of sealed deliveries, appended.
#[derive(Debug, Clone)]
pub struct LockedInbox {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    gate: Arc<Mutex<()>>,
}

impl LockedInbox {
    /// The inbox in `dir`.
    pub fn new(dir: &Path, key: &[u8; 32]) -> Self {
        Self { path: dir.join(INBOX_FILE), key: Zeroizing::new(*key), gate: Arc::new(Mutex::new(())) }
    }

    /// Adds a delivery. False if it couldn't be kept: the inbox is full, or the disk is.
    pub fn push(&self, deliver: &proto::Deliver) -> bool {
        let plain = deliver.encode_to_vec();
        if plain.len() > MAX_RECORD {
            return false;
        }
        let Some(sealed) = seal(&self.key, RECORD_LABEL, &plain) else { return false };
        let Ok(len) = u32::try_from(sealed.len()) else { return false };
        let _held = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size.saturating_add(u64::from(len)).saturating_add(4) > MAX_INBOX_BYTES {
            return false;
        }
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let written = options.open(&self.path).and_then(|mut file| {
            file.write_all(&len.to_be_bytes())?;
            file.write_all(&sealed)?;
            file.sync_all()
        });
        written.is_ok()
    }

    /// Everything in the inbox, oldest first, and empties it. Records that don't open (a torn
    /// write at the end) are skipped.
    pub fn take(&self) -> Vec<proto::Deliver> {
        let _held = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = self.read_all();
        let _ = std::fs::remove_file(&self.path);
        taken
    }

    /// How many deliveries are waiting.
    pub fn len(&self) -> usize {
        let _held = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_all().len()
    }

    fn read_all(&self) -> Vec<proto::Deliver> {
        let mut bytes = Vec::new();
        let Ok(file) = std::fs::File::open(&self.path) else { return Vec::new() };
        if file.take(MAX_INBOX_BYTES.saturating_add(MAX_RECORD as u64)).read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some((len, after)) = rest.split_at_checked(4) {
            let Ok(len) = <[u8; 4]>::try_from(len).map(u32::from_be_bytes) else { break };
            let Some((record, after)) = usize::try_from(len).ok().and_then(|l| after.split_at_checked(l)) else {
                break;
            };
            if let Some(plain) = open(&self.key, RECORD_LABEL, record)
                && let Ok(deliver) = proto::Deliver::decode(plain.as_slice())
            {
                out.push(deliver);
            }
            rest = after;
        }
        out
    }

    /// True if anything is waiting.
    pub fn is_empty(&self) -> bool {
        std::fs::metadata(&self.path).map(|m| m.len() == 0).unwrap_or(true)
    }

    /// Deletes the inbox.
    pub fn delete(dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(dir.join(INBOX_FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// How the locked service tells the app what happens, and hears back.
#[derive(Clone)]
pub struct LockedSignals {
    /// Told each time something arrives, for a notification that says nothing about it.
    pub arrived: Arc<Notify>,
    /// True while a call rings.
    pub ringing: watch::Sender<bool>,
    /// Told when the user turns the ringing call down.
    pub decline: Arc<Notify>,
}

impl Default for LockedSignals {
    fn default() -> Self {
        Self { arrived: Arc::new(Notify::new()), ringing: watch::Sender::new(false), decline: Arc::new(Notify::new()) }
    }
}

/// While locked: takes direct deliveries and mailbox envelopes into the locked inbox, and rings
/// for calls from contacts allowed to call.
pub struct LockedService<T: Transport> {
    transport: Arc<T>,
    state: Mutex<LockedState>,
    inbox: LockedInbox,
    dir: PathBuf,
    stop: watch::Sender<bool>,
    signals: LockedSignals,
    rings: Mutex<(usize, HashSet<[u8; 16]>)>,
}

impl<T: Transport> LockedService<T> {
    /// A service over a transport already serving this device's address.
    /// `signals` is how the app hears what happens.
    pub fn new(transport: T, state: LockedState, dir: &Path, key: &[u8; 32], signals: LockedSignals) -> Arc<Self> {
        Arc::new(Self {
            transport: Arc::new(transport),
            state: Mutex::new(state),
            inbox: LockedInbox::new(dir, key),
            dir: dir.to_path_buf(),
            stop: watch::channel(false).0,
            signals,
            rings: Mutex::new((0, HashSet::new())),
        })
    }

    /// The transport, to shut it down.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Starts taking deliveries, on the current Tokio runtime.
    pub fn start(self: &Arc<Self>) {
        let service = Arc::clone(self);
        tokio::spawn(async move { service.accept_loop().await });
        let relays = self.state.lock().unwrap_or_else(PoisonError::into_inner).relays.clone();
        for relay in relays {
            let service = Arc::clone(self);
            tokio::spawn(async move { service.listen(relay).await });
        }
    }

    /// Stops it.
    pub fn shutdown(&self) {
        self.stop.send_replace(true);
        self.signals.ringing.send_replace(false);
    }

    /// When each relay was last caught up with, for the engine to carry on from.
    pub fn caught_up(&self) -> HashMap<String, u64> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).caught_up.clone()
    }

    async fn accept_loop(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        loop {
            let stream = tokio::select! {
                accepted = self.transport.accept() => match accepted {
                    Ok(stream) => stream,
                    Err(_) => return,
                },
                _ = stop.changed() => return,
            };
            let service = Arc::clone(&self);
            tokio::spawn(async move { service.serve(stream).await });
        }
    }

    async fn serve(&self, mut stream: T::Stream) {
        let mut stop = self.stop.subscribe();
        loop {
            let bytes = tokio::select! {
                read = tokio::time::timeout(IDLE_TIMEOUT, wire::read_frame(&mut stream)) => match read {
                    Ok(Ok(bytes)) => bytes,
                    _ => return,
                },
                _ = stop.changed() => return,
            };
            let reply = match Frame::decode(bytes.as_slice()).ok().and_then(|f| f.kind) {
                Some(frame::Kind::Deliver(deliver)) => {
                    // Nothing can be checked while locked but that it claims a sender at all.
                    let status =
                        if OnionAddress::from_public_key_bytes(&deliver.sender).is_ok() && self.inbox.push(&deliver) {
                            self.signals.arrived.notify_one();
                            AckStatus::Stored
                        } else {
                            AckStatus::Unknown
                        };
                    frame::Kind::Ack(proto::Ack { status: status as i32 })
                }
                // Files wait until unlocked: "ask again later".
                Some(frame::Kind::BlobOffer(_)) => {
                    frame::Kind::BlobWant(proto::BlobWant { answer: proto::BlobAnswer::Unknown as i32, offset: 0 })
                }
                Some(frame::Kind::CallRing(ring)) => {
                    self.ring(stream, &ring.token).await;
                    return;
                }
                // A new session, a call offer: not while locked.
                _ => return,
            };
            let encoded = Frame { kind: Some(reply) }.encode_to_vec();
            if wire::write_frame(&mut stream, &encoded).await.is_err() {
                return;
            }
        }
    }

    /// Listens on one relay for mailbox envelopes, reconnecting when it goes away.
    async fn listen(self: Arc<Self>, relay: RelayUrl) {
        let mut stop = self.stop.subscribe();
        let mut pause = RECONNECT_FIRST;
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            tokio::select! {
                caught_up = self.listen_once(&relay, &mut seen) => {
                    if caught_up {
                        pause = RECONNECT_FIRST;
                    }
                }
                _ = stop.changed() => return,
            }
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                _ = stop.changed() => return,
            }
            pause = pause.saturating_mul(2).min(RECONNECT_MOST);
        }
    }

    async fn listen_once(&self, relay: &RelayUrl, seen: &mut HashSet<String>) -> bool {
        let now = now_secs();
        let (keys, tags, since) = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let (keys, tags) = listening(&state, now);
            let since = state
                .caught_up
                .get(relay.as_str())
                .map_or_else(|| now.saturating_sub(nostr::KEEP_SECONDS), |t| t.saturating_sub(LOOK_BACK_SECS));
            (keys, tags, since)
        };
        if tags.is_empty() {
            // Nothing to listen for: wait for the week to change.
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
            return true;
        }
        let Ok(mut connection) = self.transport.relay(relay).await else { return false };
        let Ok(id) = random::array::<8>() else { return false };
        let subscription = data_encoding::HEXLOWER.encode(&id);
        if connection.send(client::req(&subscription, &Filter { tags, since })).await.is_err() {
            return false;
        }
        let mut caught_up = false;
        loop {
            let Ok(Some(text)) = tokio::time::timeout(QUIET_TIMEOUT, connection.recv()).await else { return caught_up };
            match client::read(&text) {
                Some(RelaySaid::Event { subscription: s, event }) if s == subscription => {
                    if seen.insert(event.id.clone()) {
                        self.take_envelope(&keys, &event);
                    }
                }
                Some(RelaySaid::Eose { subscription: s }) if s == subscription => {
                    caught_up = true;
                    self.mark_caught_up(relay);
                }
                Some(RelaySaid::Closed { subscription: s }) if s == subscription => return caught_up,
                _ => {}
            }
        }
    }

    /// Rings for a call, if the token is good: until the caller lets go, the user turns it
    /// down, or it has rung long enough.
    async fn ring(&self, mut stream: T::Stream, token: &[u8]) {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let now = u64::try_from(now).unwrap_or(0);
        let fresh = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            ring::check(&state.ring_keys, &self.transport.address(), token, now)
        };
        let Some(nonce) = fresh else { return };
        {
            let mut rings = self.rings.lock().unwrap_or_else(PoisonError::into_inner);
            if rings.1.len() >= SEEN_RINGS {
                rings.1.clear();
            }
            if !rings.1.insert(nonce) {
                return;
            }
            rings.0 = rings.0.saturating_add(1);
        }
        let answer = |declined: bool| {
            Frame { kind: Some(frame::Kind::RingAnswer(proto::RingAnswer { ringing: !declined, declined })) }
                .encode_to_vec()
        };
        if wire::write_frame(&mut stream, &answer(false)).await.is_ok() {
            self.signals.ringing.send_replace(true);
            let mut stop = self.stop.subscribe();
            let declined = self.signals.decline.notified();
            tokio::pin!(declined);
            tokio::select! {
                // The caller let go, or said anything at all.
                _ = wire::read_frame(&mut stream) => {}
                () = &mut declined => {
                    let _ = tokio::time::timeout(IDLE_TIMEOUT, wire::write_frame(&mut stream, &answer(true))).await;
                }
                () = tokio::time::sleep(RING_FOR) => {}
                _ = stop.changed() => {}
            }
        }
        let still = {
            let mut rings = self.rings.lock().unwrap_or_else(PoisonError::into_inner);
            rings.0 = rings.0.saturating_sub(1);
            rings.0
        };
        if still == 0 {
            self.signals.ringing.send_replace(false);
        }
    }

    fn mark_caught_up(&self, relay: &RelayUrl) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.caught_up.insert(relay.as_str().to_owned(), now_secs());
        let _ = state.save(&self.dir, &self.inbox.key);
    }

    fn take_envelope(&self, keys: &Keys, event: &nostr::Event) {
        let Some(tag) = event.tag("z") else { return };
        let Some(candidates) = keys.get(tag) else { return };
        for (device, key) in candidates {
            let Some(plain) = nostr::open(key, tag, &event.content) else { continue };
            let Ok(deliver) = proto::Deliver::decode(plain.as_slice()) else { return };
            if OnionAddress::from_public_key_bytes(&deliver.sender).ok() == Some(*device) && self.inbox.push(&deliver) {
                self.signals.arrived.notify_one();
            }
            return;
        }
    }
}

/// For each bucket tag, the mailboxes in it: the device each is for, and its key then.
type Keys = HashMap<String, Vec<(OnionAddress, Zeroizing<[u8; 32]>)>>;

/// The tags to listen for and the keys for each, as the engine works them out.
fn listening(state: &LockedState, now_secs: u64) -> (Keys, Vec<String>) {
    let mut keys: HashMap<String, Vec<_>> = HashMap::new();
    let mut tags = Vec::new();
    if state.mailboxes.is_empty() {
        return (keys, tags);
    }
    let epoch = nostr::epoch_of(now_secs);
    for e in [epoch.saturating_sub(2), epoch.saturating_sub(1), epoch, epoch.saturating_add(1)] {
        let mut real = BTreeSet::new();
        for (device, secret) in &state.mailboxes {
            let tag = nostr::tag(secret, e);
            keys.entry(tag.clone()).or_default().push((*device, nostr::key(secret, e)));
            real.insert(tag);
        }
        let decoys = nostr::padded_count(real.len()).saturating_sub(real.len());
        let fake = nostr::decoy_tags(&state.decoy_seed, e, decoys, &real);
        tags.extend(real);
        tags.extend(fake);
    }
    tags.sort();
    tags.dedup();
    (keys, tags)
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn state() -> LockedState {
        LockedState {
            onion_seed: Zeroizing::new([3; 32]),
            mailboxes: vec![(test_address(), Zeroizing::new([4; 32]))],
            relays: nostr::default_relays(),
            decoy_seed: Zeroizing::new([5; 32]),
            caught_up: [("wss://nos.lol".to_owned(), 7)].into(),
            ring_keys: vec![Zeroizing::new([6; 32])],
        }
    }

    fn test_address() -> OnionAddress {
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]).verifying_key();
        OnionAddress::from_public_key(&key)
    }

    #[test]
    fn the_state_round_trips_and_needs_the_device_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = locked_key(&[1; 32]);
        let state = state();
        state.save(dir.path(), &key).unwrap();
        assert_eq!(LockedState::load(dir.path(), &key).unwrap().unwrap(), state);
        assert!(LockedState::load(dir.path(), &locked_key(&[2; 32])).is_err());
        LockedState::delete(dir.path()).unwrap();
        assert!(LockedState::load(dir.path(), &key).unwrap().is_none());
    }

    #[test]
    fn the_inbox_keeps_records_until_taken() {
        let dir = tempfile::tempdir().unwrap();
        let key = locked_key(&[1; 32]);
        let inbox = LockedInbox::new(dir.path(), &key);
        assert!(inbox.is_empty());
        for i in 0..3u8 {
            assert!(inbox.push(&proto::Deliver {
                sender: vec![i; 32],
                handshake: false,
                ciphertext: vec![i; 100],
                certificate: vec![]
            }));
        }
        // A torn write at the end is skipped, not fatal.
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(INBOX_FILE))
            .unwrap()
            .write_all(&[0, 0, 1])
            .unwrap();
        let taken = inbox.take();
        assert_eq!(taken.len(), 3);
        assert_eq!(taken[2].ciphertext, vec![2; 100]);
        assert!(inbox.take().is_empty());
        // Sealed: the ciphertext isn't in the file as it is.
        inbox.push(&proto::Deliver {
            sender: vec![1; 32],
            handshake: false,
            ciphertext: b"plainly".to_vec(),
            certificate: vec![],
        });
        let raw = std::fs::read(dir.path().join(INBOX_FILE)).unwrap();
        assert!(!raw.windows(7).any(|w| w == b"plainly"));
        // Another device's key opens nothing.
        assert!(LockedInbox::new(dir.path(), &locked_key(&[2; 32])).take().is_empty());
    }
}
