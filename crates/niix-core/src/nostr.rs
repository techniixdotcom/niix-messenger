//! Offline delivery through Nostr relays: the mailbox.
//!
//! When a device can't be reached directly, the same Signal ciphertext is also left on public
//! Nostr relays, which keep it until the device comes back and fetches it. Nostr is only a
//! transport here: none of its messaging conventions are used, and no Nostr identity lasts beyond
//! one event.
//!
//! - **Mailboxes.** Each device gives each device that writes to it a random 32-byte secret,
//!   inside their Signal session. Every week (epoch) the secret yields an AES-256-GCM key and one
//!   of [`BUCKETS`] buckets.
//! - **Buckets.** The relay files an event under its bucket's tag, which is the same for every
//!   mailbox in that bucket that week, whoever's it is. So a relay can't tell mailboxes apart or
//!   count the traffic between two people. A device listens to its own buckets padded out with
//!   decoy buckets, so the number it asks for says little about how many contacts it has.
//! - **Events.** Each is signed with a fresh secp256k1 key (BIP-340), thrown away after signing.
//!
//! This is the old app's design (its PROTOCOL.md, section 5), kept byte for byte where it is
//! visible to relays.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hkdf::Hkdf;
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};
use zeroize::Zeroizing;

use crate::random;

/// The secret a device gives another, for that other one's envelopes to it.
pub const SECRET_LEN: usize = 32;
/// Seconds in an epoch: a week.
pub const EPOCH_SECONDS: u64 = 7 * 24 * 60 * 60;
/// How many buckets there are. Part of the protocol: changing it changes every tag.
pub const BUCKETS: u16 = 1024;
/// The event kind used. Regular, so relays store it.
pub const KIND: u64 = 4459;
/// How long relays are asked to keep an event (NIP-40).
pub const KEEP_SECONDS: u64 = 14 * 24 * 60 * 60;
/// The largest envelope published; most relays refuse events near 64 KiB.
pub const MAX_ENVELOPE: usize = 40 * 1024;
/// The most relays a device listens on, or publishes to for one recipient.
pub const MAX_RELAYS: usize = 6;
/// Buckets asked for are padded to a multiple of this, and never fewer.
pub const DECOY_STEP: usize = 16;
/// The longest relay address accepted.
pub const MAX_URL_LEN: usize = 256;

/// The relays used until someone chooses their own. Two are reached at their operators' onion
/// addresses, so nothing leaves Tor through an exit for them; the other two are a fallback.
pub const DEFAULT_RELAYS: [&str; 4] = [
    "ws://nostrnetl6yd5whkldj3vqsxyyaq3tkuspy23a3qgx7cdepb4564qgqd.onion",
    "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion",
    "wss://relay.damus.io",
    "wss://nos.lol",
];

const SALT: &[u8] = b"niix-nostr-mailbox-v1";
const BUCKET_LABEL: &[u8] = b"niix-nostr-bucket-v1";
const NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;

/// A relay's address, checked: `wss://` anywhere, plain `ws://` only for an onion service (whose
/// connection Tor already encrypts end to end; on the open Internet a Tor exit could read it).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelayUrl {
    url: String,
    host: String,
    port: u16,
    path: String,
    tls: bool,
}

impl RelayUrl {
    /// Parses and checks a relay address. Host names are lower-cased; a trailing slash goes.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_URL_LEN || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        let (tls, rest) = match text.strip_prefix("wss://") {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix("ws://")?),
        };
        let (authority, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        if authority.is_empty() || authority.contains('@') || path.contains(['?', '#']) {
            return None;
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().ok().filter(|p| *p != 0)?),
            None => (authority, if tls { 443 } else { 80 }),
        };
        let host = host.to_ascii_lowercase();
        let valid_host = !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            });
        if !valid_host {
            return None;
        }
        let onion = host.ends_with(".onion");
        if !tls && !onion {
            return None;
        }
        let path = path.trim_end_matches('/').to_owned();
        let default_port = if tls { 443 } else { 80 };
        let shown_port = if port == default_port { String::new() } else { format!(":{port}") };
        let url = format!("{}://{host}{shown_port}{path}", if tls { "wss" } else { "ws" });
        Some(Self { url, host, port, path, tls })
    }

    /// The address as text.
    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// The host to connect to.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port to connect to.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The path to ask for, `/` at least.
    pub fn path(&self) -> &str {
        if self.path.is_empty() { "/" } else { &self.path }
    }

    /// True for `wss://`.
    pub fn tls(&self) -> bool {
        self.tls
    }

    /// True for an onion service.
    pub fn is_onion(&self) -> bool {
        self.host.ends_with(".onion")
    }
}

impl std::fmt::Display for RelayUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url)
    }
}

/// Reads a list of relays, one per line, keeping the valid ones, without repeats, at most
/// [`MAX_RELAYS`].
pub fn parse_relays(text: &str) -> Vec<RelayUrl> {
    let mut seen = HashSet::new();
    text.lines().filter_map(RelayUrl::parse).filter(|r| seen.insert(r.clone())).take(MAX_RELAYS).collect()
}

/// A list of relays as text, one per line.
pub fn relays_text(relays: &[RelayUrl]) -> String {
    relays.iter().map(RelayUrl::as_str).collect::<Vec<_>>().join("\n")
}

/// The default relays.
pub fn default_relays() -> Vec<RelayUrl> {
    DEFAULT_RELAYS.iter().filter_map(|r| RelayUrl::parse(r)).collect()
}

// ── Mailbox cryptography ─────────────────────────────────────────────────────────────────────

/// The epoch a moment falls in.
pub fn epoch_of(unix_seconds: u64) -> u64 {
    unix_seconds / EPOCH_SECONDS
}

/// HKDF-SHA256 with the mailbox salt: 32 bytes for `label ‖ epoch`.
fn derive(secret: &[u8; SECRET_LEN], label: &[u8], epoch: u64) -> Zeroizing<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(Some(SALT), secret);
    let mut info = Vec::with_capacity(label.len().saturating_add(8));
    info.extend_from_slice(label);
    info.extend_from_slice(&epoch.to_be_bytes());
    let mut out = Zeroizing::new([0u8; 32]);
    // 32 bytes is always a valid HKDF-SHA256 output length.
    let _ = hk.expand(&info, out.as_mut());
    out
}

fn bucket_of(derived: &[u8; 32]) -> u16 {
    u16::from_be_bytes([derived[0], derived[1]]) % BUCKETS
}

/// A bucket's tag in an epoch: the same for everyone. 64 hex characters.
pub fn bucket_tag(epoch: u64, bucket: u16) -> String {
    let mut hash = Sha256::new();
    hash.update(BUCKET_LABEL);
    hash.update(epoch.to_be_bytes());
    hash.update((bucket % BUCKETS).to_be_bytes());
    hex(&hash.finalize())
}

/// The tag a mailbox's envelopes carry in `epoch`: its bucket's.
pub fn tag(secret: &[u8; SECRET_LEN], epoch: u64) -> String {
    bucket_tag(epoch, bucket_of(&derive(secret, b"bucket", epoch)))
}

/// The mailbox's key in `epoch`.
pub fn key(secret: &[u8; SECRET_LEN], epoch: u64) -> Zeroizing<[u8; 32]> {
    derive(secret, b"key", epoch)
}

/// `count` tags of other buckets to listen to as well, none in `exclude`. They come from `seed`,
/// a secret of this device, so they stay the same all epoch: decoys that changed from one
/// connection to the next would give the real ones away.
pub fn decoy_tags(seed: &[u8; SECRET_LEN], epoch: u64, count: usize, exclude: &BTreeSet<String>) -> Vec<String> {
    let mut decoys = Vec::new();
    let mut seen = HashSet::new();
    let limit = count.saturating_mul(8).saturating_add(64);
    let mut i = 0usize;
    while decoys.len() < count && i < limit {
        let label = format!("decoy{i}");
        let tag = bucket_tag(epoch, bucket_of(&derive(seed, label.as_bytes(), epoch)));
        if !exclude.contains(&tag) && seen.insert(tag.clone()) {
            decoys.push(tag);
        }
        i = i.saturating_add(1);
    }
    decoys
}

/// How many tags to ask for in all, for `real` real ones: a multiple of [`DECOY_STEP`], at least
/// one step.
pub fn padded_count(real: usize) -> usize {
    real.div_ceil(DECOY_STEP).max(1).saturating_mul(DECOY_STEP)
}

fn aad(tag: &str) -> Vec<u8> {
    let mut aad = SALT.to_vec();
    aad.extend_from_slice(tag.as_bytes());
    aad
}

/// Seals `plain` for a mailbox in `epoch`: base64 of nonce ‖ AES-256-GCM, bound to the tag.
pub fn seal(secret: &[u8; SECRET_LEN], epoch: u64, plain: &[u8]) -> Option<String> {
    let key = key(secret, epoch);
    let tag = tag(secret, epoch);
    let nonce: [u8; NONCE_LEN] = random::array().ok()?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).ok()?;
    let aad = aad(&tag);
    let sealed = cipher.encrypt(&Nonce::from(nonce), Payload { msg: plain, aad: &aad }).ok()?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Some(BASE64.encode(out))
}

/// Opens an envelope with a mailbox's key and the tag it was filed under; `None` if it isn't
/// that mailbox's, or is damaged.
pub fn open(key: &[u8; 32], tag: &str, content: &str) -> Option<Vec<u8>> {
    let raw = BASE64.decode(content).ok()?;
    if raw.len() <= NONCE_LEN.saturating_add(GCM_TAG_LEN) {
        return None;
    }
    let (nonce, sealed) = raw.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().ok()?;
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let aad = aad(tag);
    cipher.decrypt(&Nonce::from(nonce), Payload { msg: sealed, aad: &aad }).ok()
}

fn hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    data_encoding::HEXLOWER.decode(text.as_bytes()).ok()
}

// ── Events ───────────────────────────────────────────────────────────────────────────────────

/// A Nostr event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// SHA-256 of the serialized event, hex.
    pub id: String,
    /// The signing key, x-only, hex.
    pub pubkey: String,
    /// Seconds since 1970.
    pub created_at: u64,
    /// Its kind.
    pub kind: u64,
    /// Its tags.
    pub tags: Vec<Vec<String>>,
    /// Its content.
    pub content: String,
    /// BIP-340 signature of the id, hex.
    pub sig: String,
}

fn event_id(pubkey: &str, created_at: u64, kind: u64, tags: &[Vec<String>], content: &str) -> [u8; 32] {
    let serialized = json!([0, pubkey, created_at, kind, tags, content]).to_string();
    Sha256::digest(serialized.as_bytes()).into()
}

impl Event {
    /// A mailbox envelope: `content` filed under `tag`, kept by relays for two weeks, signed with
    /// a key made for it alone.
    pub fn envelope(tag: &str, content: String, created_at: u64) -> Option<Self> {
        let tags = vec![
            vec!["z".to_owned(), tag.to_owned()],
            vec!["expiration".to_owned(), created_at.saturating_add(KEEP_SECONDS).to_string()],
        ];
        Self::sign(KIND, tags, content, created_at)
    }

    /// Signs an event with a fresh key, which is then forgotten.
    pub fn sign(kind: u64, tags: Vec<Vec<String>>, content: String, created_at: u64) -> Option<Self> {
        let key = loop {
            let bytes: Zeroizing<[u8; 32]> = Zeroizing::new(random::array().ok()?);
            if let Ok(key) = SigningKey::from_slice(bytes.as_ref()) {
                break key;
            }
        };
        let pubkey = hex(&key.verifying_key().to_bytes());
        let id = event_id(&pubkey, created_at, kind, &tags, &content);
        let aux: [u8; 32] = random::array().ok()?;
        let sig = key.sign_raw(&id, &aux).ok()?;
        Some(Self { id: hex(&id), pubkey, created_at, kind, tags, content, sig: hex(&sig.to_bytes()) })
    }

    /// True if the id is the event's hash and the signature is good.
    pub fn verify(&self) -> bool {
        let id = event_id(&self.pubkey, self.created_at, self.kind, &self.tags, &self.content);
        if hex(&id) != self.id {
            return false;
        }
        let (Some(key), Some(sig)) = (unhex(&self.pubkey), unhex(&self.sig)) else { return false };
        let Ok(key) = VerifyingKey::from_slice(&key) else { return false };
        let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return false };
        let Ok(sig) = Signature::from_bytes(&sig) else { return false };
        key.verify_raw(&id, &sig).is_ok()
    }

    /// The first value of the tag named `name`.
    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags.iter().find(|t| t.first().is_some_and(|n| n == name)).and_then(|t| t.get(1)).map(String::as_str)
    }

    /// As JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "pubkey": self.pubkey,
            "created_at": self.created_at,
            "kind": self.kind,
            "tags": self.tags,
            "content": self.content,
            "sig": self.sig,
        })
    }

    /// From JSON; `None` if any field is missing or of the wrong type.
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |name: &str| value.get(name)?.as_str().map(str::to_owned);
        let tags = value
            .get("tags")?
            .as_array()?
            .iter()
            .map(|t| t.as_array()?.iter().map(|s| s.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            id: text("id")?,
            pubkey: text("pubkey")?,
            created_at: value.get("created_at")?.as_u64()?,
            kind: value.get("kind")?.as_u64()?,
            tags,
            content: text("content")?,
            sig: text("sig")?,
        })
    }
}

/// What a device asks a relay for: mailbox envelopes in these buckets, since then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// Bucket tags.
    pub tags: Vec<String>,
    /// Seconds since 1970.
    pub since: u64,
}

impl Filter {
    /// As the JSON a relay expects.
    pub fn to_json(&self) -> Value {
        json!({ "kinds": [KIND], "#z": self.tags, "since": self.since })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let kinds = value.get("kinds")?.as_array()?;
        if !kinds.iter().any(|k| k.as_u64() == Some(KIND)) {
            return None;
        }
        let tags = value.get("#z")?.as_array()?.iter().map(|t| t.as_str().map(str::to_owned)).collect::<Option<_>>()?;
        Some(Self { tags, since: value.get("since").and_then(Value::as_u64).unwrap_or(0) })
    }

    fn matches(&self, event: &Event) -> bool {
        event.kind == KIND
            && event.created_at >= self.since
            && event.tag("z").is_some_and(|z| self.tags.iter().any(|t| t == z))
    }
}

/// What a device says to a relay.
pub mod client {
    use super::{Event, Filter, Value, json};

    /// Publish an event.
    pub fn event(event: &Event) -> String {
        json!(["EVENT", event.to_json()]).to_string()
    }

    /// Subscribe.
    pub fn req(id: &str, filter: &Filter) -> String {
        json!(["REQ", id, filter.to_json()]).to_string()
    }

    /// End a subscription.
    pub fn close(id: &str) -> String {
        json!(["CLOSE", id]).to_string()
    }

    /// Reads what a relay said.
    pub fn read(text: &str) -> Option<super::RelaySaid> {
        let value: Value = serde_json::from_str(text).ok()?;
        let parts = value.as_array()?;
        match parts.first()?.as_str()? {
            "EVENT" => Some(super::RelaySaid::Event {
                subscription: parts.get(1)?.as_str()?.to_owned(),
                event: Event::from_json(parts.get(2)?)?,
            }),
            "EOSE" => Some(super::RelaySaid::Eose { subscription: parts.get(1)?.as_str()?.to_owned() }),
            "OK" => Some(super::RelaySaid::Ok {
                id: parts.get(1)?.as_str()?.to_owned(),
                accepted: parts.get(2)?.as_bool()?,
            }),
            "CLOSED" => Some(super::RelaySaid::Closed { subscription: parts.get(1)?.as_str()?.to_owned() }),
            _ => None,
        }
    }
}

/// What a relay says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaySaid {
    /// An event for a subscription.
    Event {
        /// Which subscription.
        subscription: String,
        /// The event.
        event: Event,
    },
    /// The stored events for a subscription have all been sent; live ones follow.
    Eose {
        /// Which subscription.
        subscription: String,
    },
    /// Whether a published event was taken.
    Ok {
        /// The event's id.
        id: String,
        /// True if stored.
        accepted: bool,
    },
    /// The relay ended a subscription.
    Closed {
        /// Which subscription.
        subscription: String,
    },
}

// ── A relay in memory, for tests ─────────────────────────────────────────────────────────────

/// Nostr relays inside one process, for tests: they store events and answer subscriptions as a
/// real relay does, for this mailbox's kind of event.
#[derive(Debug, Clone, Default)]
pub struct MemoryRelays {
    relays: Arc<Mutex<HashMap<String, Arc<MemoryRelay>>>>,
}

#[derive(Debug)]
struct MemoryRelay {
    events: Mutex<Vec<Event>>,
    live: broadcast::Sender<Event>,
}

/// One connection to a [`MemoryRelays`] relay: text frames each way.
#[derive(Debug)]
pub struct MemorySocket {
    to_relay: mpsc::UnboundedSender<String>,
    from_relay: mpsc::UnboundedReceiver<String>,
}

impl MemorySocket {
    /// Sends a frame to the relay.
    pub fn send(&self, text: String) -> bool {
        self.to_relay.send(text).is_ok()
    }

    /// The relay's next frame; `None` once it has closed.
    pub async fn recv(&mut self) -> Option<String> {
        self.from_relay.recv().await
    }
}

impl MemoryRelays {
    /// No relays yet; each comes into being when first connected to.
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything a relay holds, for checking what it was told.
    pub fn stored(&self, url: &str) -> Vec<Event> {
        self.relay(url).events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn relay(&self, url: &str) -> Arc<MemoryRelay> {
        let mut relays = self.relays.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(relays.entry(url.to_owned()).or_insert_with(|| {
            Arc::new(MemoryRelay { events: Mutex::new(Vec::new()), live: broadcast::channel(1024).0 })
        }))
    }

    /// Opens a connection to the relay at `url`. Needs a Tokio runtime.
    pub fn connect(&self, url: &str) -> MemorySocket {
        let relay = self.relay(url);
        let (to_relay, mut incoming) = mpsc::unbounded_channel::<String>();
        let (outgoing, from_relay) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut live = relay.live.subscribe();
            let mut subscriptions: HashMap<String, Filter> = HashMap::new();
            loop {
                tokio::select! {
                    frame = incoming.recv() => {
                        let Some(frame) = frame else { return };
                        let Ok(value) = serde_json::from_str::<Value>(&frame) else { continue };
                        let Some(parts) = value.as_array() else { continue };
                        match parts.first().and_then(Value::as_str) {
                            Some("EVENT") => {
                                let Some(event) = parts.get(1).and_then(Event::from_json) else { continue };
                                let accepted = event.verify();
                                if accepted {
                                    relay.events.lock().unwrap_or_else(PoisonError::into_inner).push(event.clone());
                                    let _ = relay.live.send(event.clone());
                                }
                                let _ = outgoing.send(json!(["OK", event.id, accepted, ""]).to_string());
                            }
                            Some("REQ") => {
                                let (Some(id), Some(filter)) = (
                                    parts.get(1).and_then(Value::as_str),
                                    parts.get(2).and_then(Filter::from_json),
                                ) else { continue };
                                let stored = relay.events.lock().unwrap_or_else(PoisonError::into_inner).clone();
                                for event in stored.iter().filter(|e| filter.matches(e)) {
                                    let _ = outgoing.send(json!(["EVENT", id, event.to_json()]).to_string());
                                }
                                let _ = outgoing.send(json!(["EOSE", id]).to_string());
                                subscriptions.insert(id.to_owned(), filter);
                            }
                            Some("CLOSE") => {
                                if let Some(id) = parts.get(1).and_then(Value::as_str) {
                                    subscriptions.remove(id);
                                }
                            }
                            _ => {}
                        }
                    }
                    event = live.recv() => {
                        let Ok(event) = event else { continue };
                        for (id, filter) in &subscriptions {
                            if filter.matches(&event) {
                                let _ = outgoing.send(json!(["EVENT", id, event.to_json()]).to_string());
                            }
                        }
                    }
                }
            }
        });
        MemorySocket { to_relay, from_relay }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn relay_addresses_are_checked() {
        assert_eq!(RelayUrl::parse("wss://Relay.Damus.io/").unwrap().as_str(), "wss://relay.damus.io");
        assert_eq!(RelayUrl::parse("wss://nos.lol:443").unwrap().as_str(), "wss://nos.lol");
        assert_eq!(RelayUrl::parse("wss://example.org:8443/nostr").unwrap().port(), 8443);
        assert!(RelayUrl::parse(DEFAULT_RELAYS[0]).unwrap().is_onion());
        assert!(RelayUrl::parse("ws://relay.damus.io").is_none(), "plain ws only for onion services");
        assert!(RelayUrl::parse("https://relay.damus.io").is_none());
        assert!(RelayUrl::parse("wss://user@relay.damus.io").is_none());
        assert!(RelayUrl::parse("wss://relay..io").is_none());
        assert!(RelayUrl::parse("wss://relay.io/?x=1").is_none());
        assert!(RelayUrl::parse("wss://re lay.io").is_none());
        assert_eq!(default_relays().len(), 4);
        let list = parse_relays("wss://a.io\nnonsense\nwss://a.io/\nwss://b.io");
        assert_eq!(relays_text(&list), "wss://a.io\nwss://b.io");
    }

    #[test]
    fn a_sealed_envelope_opens_only_with_its_mailbox() {
        let secret = [7u8; SECRET_LEN];
        let other = [8u8; SECRET_LEN];
        let epoch = epoch_of(1_800_000_000);
        let content = seal(&secret, epoch, b"ciphertext").unwrap();
        let tag = tag(&secret, epoch);
        assert_eq!(open(&key(&secret, epoch), &tag, &content).unwrap(), b"ciphertext");
        assert!(open(&key(&other, epoch), &tag, &content).is_none());
        assert!(open(&key(&secret, epoch + 1), &tag, &content).is_none(), "keys change every week");
        assert!(open(&key(&secret, epoch), &bucket_tag(epoch, 1), &content).is_none(), "bound to its tag");
        assert_ne!(super::tag(&secret, epoch), super::tag(&secret, epoch + 1));
        assert_eq!(tag.len(), 64);
    }

    #[test]
    fn tags_match_the_old_app() {
        // The same derivation as the old app's MailboxCrypto, so relays see the same buckets.
        let mut hash = Sha256::new();
        hash.update(b"niix-nostr-bucket-v1");
        hash.update(5u64.to_be_bytes());
        hash.update(3u16.to_be_bytes());
        assert_eq!(bucket_tag(5, 3), hex(&hash.finalize()));
    }

    #[test]
    fn decoys_are_stable_and_pad_to_a_step() {
        let seed = [1u8; SECRET_LEN];
        let real: BTreeSet<String> = [tag(&[2u8; SECRET_LEN], 9)].into();
        let a = decoy_tags(&seed, 9, 15, &real);
        let b = decoy_tags(&seed, 9, 15, &real);
        assert_eq!(a, b);
        assert_eq!(a.len(), 15);
        assert!(a.iter().all(|t| !real.contains(t)));
        assert_ne!(decoy_tags(&seed, 10, 15, &real), a);
        assert_eq!(padded_count(0), 16);
        assert_eq!(padded_count(16), 16);
        assert_eq!(padded_count(17), 32);
    }

    #[test]
    fn events_are_signed_and_tampering_shows() {
        let event = Event::envelope(&bucket_tag(1, 2), "hello".into(), 1_800_000_000).unwrap();
        assert!(event.verify());
        assert_eq!(event.tag("z"), Some(bucket_tag(1, 2).as_str()));
        let again = Event::from_json(&event.to_json()).unwrap();
        assert_eq!(again, event);
        let mut changed = event.clone();
        changed.content = "hellp".into();
        assert!(!changed.verify());
        let other = Event::envelope(&bucket_tag(1, 2), "hello".into(), 1_800_000_000).unwrap();
        assert_ne!(other.pubkey, event.pubkey, "a fresh key every time");
    }

    #[tokio::test]
    async fn a_memory_relay_stores_and_delivers() {
        let relays = MemoryRelays::new();
        let mut reader = relays.connect("wss://r.io");
        let tag = bucket_tag(3, 4);
        let stored = Event::envelope(&tag, "first".into(), 100).unwrap();
        let mut writer = relays.connect("wss://r.io");
        assert!(writer.send(client::event(&stored)));
        assert_eq!(
            client::read(&writer.recv().await.unwrap()),
            Some(RelaySaid::Ok { id: stored.id.clone(), accepted: true })
        );
        reader.send(client::req("s", &Filter { tags: vec![tag.clone()], since: 0 }));
        assert!(
            matches!(client::read(&reader.recv().await.unwrap()), Some(RelaySaid::Event { event, .. }) if event == stored)
        );
        assert_eq!(client::read(&reader.recv().await.unwrap()), Some(RelaySaid::Eose { subscription: "s".into() }));
        let live = Event::envelope(&tag, "second".into(), 101).unwrap();
        writer.send(client::event(&live));
        assert!(matches!(client::read(&writer.recv().await.unwrap()), Some(RelaySaid::Ok { accepted: true, .. })));
        assert!(
            matches!(client::read(&reader.recv().await.unwrap()), Some(RelaySaid::Event { event, .. }) if event == live)
        );
        let elsewhere = Event::envelope(&bucket_tag(3, 5), "not mine".into(), 102).unwrap();
        writer.send(client::event(&elsewhere));
        let _ = writer.recv().await;
        assert_eq!(relays.stored("wss://r.io").len(), 3);
    }
}
