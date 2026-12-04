//! Offline delivery: the engine's side of the Nostr mailboxes (see [`crate::nostr`]).
//!
//! - **Giving out mailboxes.** This device gives each device that may write to it (an accepted
//!   contact's, or another of its own) a mailbox: a secret and the relays it listens on, sent
//!   inside their Signal session. It is sent again when the relays change, and withdrawn (an
//!   empty secret) when offline delivery is turned off.
//! - **Leaving envelopes.** When a device can't be reached directly within a few seconds, what is
//!   waiting for it is also sealed into its mailbox and left on its relays, while the direct
//!   attempt carries on. Whichever copy arrives second is dropped as one already received. A
//!   message left this way shows as relayed until the other device confirms it; it stays queued
//!   for direct delivery, and is left on the relays again at most every twelve hours.
//! - **Fetching.** This device keeps a subscription on each of its relays, for the buckets of its
//!   mailboxes (this week, the two before and the next) padded with decoys. An envelope that one
//!   of its mailbox keys opens goes the same way as a direct delivery: Signal decryption
//!   authenticates the sender, and every check applies.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use prost::Message as _;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::{Engine, EngineError, Stop, now_millis};
use crate::locked::LockedState;
use crate::nostr::{self, Event as NostrEvent, Filter, RelaySaid, RelayUrl, client};
use crate::onion::OnionAddress;
use crate::proto::{self, AckStatus, Content, content};
use crate::random;
use crate::session::Sessions;
use crate::store::{self, MessageState};
use crate::transport::{RelayConnection, Transport};

/// How long a direct delivery has before what is waiting is left on relays as well.
pub(super) const RELAY_AFTER: Duration = Duration::from_secs(5);
/// The soonest the same item is left on relays again.
const REPUBLISH_MILLIS: i64 = 12 * 60 * 60 * 1000;
/// How long a relay has to say it took an event.
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a relay may stay silent before the connection is made again.
const QUIET_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How many handled event ids are remembered.
const SEEN_KEPT: i64 = 512;
/// How far back a subscription reaches past its last caught-up time, for senders whose clocks
/// run behind.
const LOOK_BACK_SECS: u64 = 6 * 60 * 60;
/// The first and the longest pause before reconnecting to a relay.
const RECONNECT_FIRST: Duration = Duration::from_secs(5);
const RECONNECT_MOST: Duration = Duration::from_secs(5 * 60);
/// The most stored events held before they are handled, while a relay sends what it has.
const MAX_BUFFERED: usize = 2000;

const SETTING_ON: &str = "relay.on";
const SETTING_LIST: &str = "relay.list";
const SETTING_REVISION: &str = "relay.revision";
const SETTING_DECOY_SEED: &str = "relay.decoy_seed";
const SETTING_CLOCK: &str = "relay.clock";
const SETTING_CAUGHT_UP: &str = "relay.caught_up:";

fn setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()
}

fn setting_u64(conn: &Connection, key: &str) -> rusqlite::Result<Option<u64>> {
    Ok(setting(conn, key)?.and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok()).map(u64::from_be_bytes))
}

fn put(conn: &Connection, key: &str, value: &[u8]) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map(|_| ())
}

/// True unless offline delivery has been turned off.
fn is_on(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(setting(conn, SETTING_ON)?.is_none_or(|v| v.first() != Some(&0)))
}

/// The relays this device listens on: its own choice, or the defaults.
fn my_relays(conn: &Connection) -> rusqlite::Result<Vec<RelayUrl>> {
    Ok(match setting(conn, SETTING_LIST)? {
        Some(text) => nostr::parse_relays(&String::from_utf8_lossy(&text)),
        None => nostr::default_relays(),
    })
}

/// Counts up whenever the relays or offline delivery change, so mailboxes are offered again.
fn revision(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(setting_u64(conn, SETTING_REVISION)?.and_then(|r| i64::try_from(r).ok()).unwrap_or(1))
}

fn bump_revision(conn: &Connection) -> rusqlite::Result<()> {
    let next = u64::try_from(revision(conn)?).unwrap_or(1).saturating_add(1);
    put(conn, SETTING_REVISION, &next.to_be_bytes())
}

fn decoy_seed(conn: &Connection) -> Result<[u8; nostr::SECRET_LEN], EngineError> {
    if let Some(seed) = setting(conn, SETTING_DECOY_SEED)?.and_then(|s| <[u8; 32]>::try_from(s.as_slice()).ok()) {
        return Ok(seed);
    }
    let seed: [u8; 32] = random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
    put(conn, SETTING_DECOY_SEED, &seed)?;
    Ok(seed)
}

/// A `created_at` for a new event: now, but always after the last one, so envelopes sort in the
/// order they were sent.
fn next_clock(conn: &Connection, now_secs: u64) -> rusqlite::Result<u64> {
    let last = setting_u64(conn, SETTING_CLOCK)?.unwrap_or(0);
    let next = now_secs.max(last.saturating_add(1));
    put(conn, SETTING_CLOCK, &next.to_be_bytes())?;
    Ok(next)
}

fn now_secs() -> u64 {
    u64::try_from(now_millis() / 1000).unwrap_or(0)
}

fn secret_from(bytes: &[u8]) -> Option<[u8; nostr::SECRET_LEN]> {
    <[u8; nostr::SECRET_LEN]>::try_from(bytes).ok()
}

/// True if `device` may be given a mailbox: another device of this account, or a device of an
/// accepted contact who isn't blocked.
fn may_write(conn: &Connection, me: &crate::devices::Me, device: &OnionAddress) -> Result<bool, EngineError> {
    if me.is_own(device) {
        return Ok(true);
    }
    let contact = match store::contact_by_address(conn, device)? {
        Some(contact) => Some(contact),
        None => store::contact_by_device(conn, device)?,
    };
    Ok(contact.is_some_and(|c| c.accepted && !c.blocked))
}

/// Gives `device` a mailbox, or withdraws it, if it hasn't been told of the current settings.
/// Returns true if something was queued for it.
pub(super) fn offer(
    conn: &Connection,
    me: &crate::devices::Me,
    device: &OnionAddress,
    now: i64,
) -> Result<bool, EngineError> {
    let on = is_on(conn)? && may_write(conn, me, device)?;
    let current = revision(conn)?;
    let held: Option<(Vec<u8>, i64)> = conn
        .query_row("SELECT secret, revision FROM mailboxes_in WHERE device = ?1", [device.to_base32()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let inbox = match (on, held) {
        (true, Some((_, given))) if given == current => return Ok(false),
        (true, held) => {
            let secret = match held.and_then(|(s, _)| secret_from(&s)) {
                Some(secret) => secret,
                None => random::array().map_err(|_| EngineError::Invalid("no randomness"))?,
            };
            conn.execute(
                "INSERT INTO mailboxes_in (device, secret, revision) VALUES (?1, ?2, ?3)
                 ON CONFLICT(device) DO UPDATE SET secret = excluded.secret, revision = excluded.revision",
                params![device.to_base32(), secret.as_slice(), current],
            )?;
            let relays = my_relays(conn)?.iter().map(|r| r.as_str().to_owned()).collect();
            proto::NostrInbox { secret: secret.to_vec(), relays }
        }
        (false, Some(_)) => {
            conn.execute("DELETE FROM mailboxes_in WHERE device = ?1", [device.to_base32()])?;
            proto::NostrInbox { secret: Vec::new(), relays: Vec::new() }
        }
        (false, None) => return Ok(false),
    };
    let payload = Content::of(content::Kind::NostrInbox(inbox)).encode_to_vec();
    store::enqueue(conn, None, device, &payload, now)?;
    Ok(true)
}

/// Takes in the mailbox a device gave this one, or its withdrawal.
pub(super) fn take_inbox(
    conn: &Connection,
    device: &OnionAddress,
    inbox: &proto::NostrInbox,
) -> Result<(), EngineError> {
    let relays: Vec<RelayUrl> =
        inbox.relays.iter().filter_map(|r| RelayUrl::parse(r)).take(nostr::MAX_RELAYS).collect();
    match secret_from(&inbox.secret) {
        Some(secret) if !relays.is_empty() => {
            conn.execute(
                "INSERT INTO mailboxes_out (device, secret, relays) VALUES (?1, ?2, ?3)
                 ON CONFLICT(device) DO UPDATE SET secret = excluded.secret, relays = excluded.relays",
                params![device.to_base32(), secret.as_slice(), nostr::relays_text(&relays)],
            )?;
        }
        _ => {
            conn.execute("DELETE FROM mailboxes_out WHERE device = ?1", [device.to_base32()])?;
        }
    }
    Ok(())
}

/// Forgets the mailboxes shared with these devices: a contact was deleted.
pub(super) fn forget(conn: &Connection, devices: &[OnionAddress]) -> rusqlite::Result<()> {
    for device in devices {
        conn.execute("DELETE FROM mailboxes_in WHERE device = ?1", [device.to_base32()])?;
        conn.execute("DELETE FROM mailboxes_out WHERE device = ?1", [device.to_base32()])?;
    }
    Ok(())
}

/// A mailbox this device listens on, in one epoch: the device it is for, and its key then.
type MailboxKey = (OnionAddress, Zeroizing<[u8; 32]>);

/// What a device listens for on its relays this week.
struct Plan {
    relays: Vec<RelayUrl>,
    tags: Vec<String>,
    /// For each tag, the mailboxes in its bucket: the device each is for and its key.
    keys: HashMap<String, Vec<MailboxKey>>,
    /// When the week ends, and the plan with it.
    until_secs: u64,
}

fn plan(conn: &Connection, now_secs: u64) -> Result<Option<Plan>, EngineError> {
    if !is_on(conn)? {
        return Ok(None);
    }
    let relays = my_relays(conn)?;
    let mailboxes: Vec<(OnionAddress, [u8; 32])> = conn
        .prepare("SELECT device, secret FROM mailboxes_in ORDER BY device")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?
        .filter_map(Result::ok)
        .filter_map(|(device, secret)| Some((OnionAddress::parse(&device).ok()?, secret_from(&secret)?)))
        .collect();
    if relays.is_empty() || mailboxes.is_empty() {
        return Ok(None);
    }
    let seed = decoy_seed(conn)?;
    let epoch = nostr::epoch_of(now_secs);
    let mut tags = Vec::new();
    let mut keys: HashMap<String, Vec<_>> = HashMap::new();
    for e in [epoch.saturating_sub(2), epoch.saturating_sub(1), epoch, epoch.saturating_add(1)] {
        let mut real = BTreeSet::new();
        for (device, secret) in &mailboxes {
            let tag = nostr::tag(secret, e);
            keys.entry(tag.clone()).or_default().push((*device, nostr::key(secret, e)));
            real.insert(tag);
        }
        let decoys = nostr::padded_count(real.len()).saturating_sub(real.len());
        let fake = nostr::decoy_tags(&seed, e, decoys, &real);
        tags.extend(real);
        tags.extend(fake);
    }
    tags.sort();
    tags.dedup();
    let until_secs = epoch.saturating_add(1).saturating_mul(nostr::EPOCH_SECONDS);
    Ok(Some(Plan { relays, tags, keys, until_secs }))
}

impl<T: Transport> Engine<T> {
    /// True unless offline delivery through relays has been turned off.
    pub fn offline_delivery(&self) -> bool {
        self.with(|s| is_on(s.db.connection())).unwrap_or(true)
    }

    /// Turns offline delivery on or off. Everyone who has a mailbox here is told.
    pub fn set_offline_delivery(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            put(conn, SETTING_ON, &[u8::from(on)])?;
            self.reoffer(conn, &s.me)
        })?;
        self.inner.relay_change.notify_one();
        self.inner.wake.notify_one();
        Ok(())
    }

    /// The relays this device listens on.
    pub fn relays(&self) -> Vec<RelayUrl> {
        self.with(|s| my_relays(s.db.connection())).unwrap_or_default()
    }

    /// Chooses the relays this device listens on; none means the defaults. Everyone who has a
    /// mailbox here is told.
    pub fn set_relays(&self, relays: &[RelayUrl]) -> Result<(), EngineError> {
        let mut chosen: Vec<RelayUrl> = Vec::new();
        for relay in relays {
            if !chosen.contains(relay) && chosen.len() < nostr::MAX_RELAYS {
                chosen.push(relay.clone());
            }
        }
        self.with(|s| {
            let conn = s.db.connection();
            if chosen.is_empty() {
                conn.execute("DELETE FROM settings WHERE key = ?1", [SETTING_LIST])?;
            } else {
                put(conn, SETTING_LIST, nostr::relays_text(&chosen).as_bytes())?;
            }
            self.reoffer(conn, &s.me)
        })?;
        self.inner.relay_change.notify_one();
        self.inner.wake.notify_one();
        Ok(())
    }

    /// After a change of settings: offers every device that has a mailbox here the new ones.
    fn reoffer(&self, conn: &Connection, me: &crate::devices::Me) -> Result<(), EngineError> {
        let tx = conn.unchecked_transaction()?;
        bump_revision(&tx)?;
        // Everyone who has a mailbox here, and everyone who may have one: when offline delivery
        // comes back on, nobody has.
        let mut devices: BTreeSet<String> = tx
            .prepare("SELECT device FROM mailboxes_in")?
            .query_map([], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        for contact in store::contacts(&tx)? {
            if contact.accepted && !contact.blocked {
                devices.extend(store::contact_targets(&tx, &contact)?.iter().map(OnionAddress::to_base32));
            }
        }
        devices.extend(me.others().iter().filter(|d| **d != me.device).map(OnionAddress::to_base32));
        let now = now_millis();
        for device in devices.iter().filter_map(|d| OnionAddress::parse(d).ok()) {
            offer(&tx, me, &device, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Offers `device` a mailbox if it is due one, and sends it. For after something arrived
    /// from it, or a contact was accepted.
    pub(super) fn offer_to(&self, device: &OnionAddress) {
        let offered = self.with(|s| offer(s.db.connection(), &s.me, device, now_millis())).unwrap_or(false);
        if offered {
            self.inner.wake.notify_one();
            self.inner.relay_change.notify_one();
        }
    }

    /// Leaves what is waiting for `recipient` on its relays, if it has given this device a
    /// mailbox and a session with it exists. Items left there in the last twelve hours aren't
    /// left again; files aren't relayed.
    pub(super) async fn publish_waiting(&self, recipient: OnionAddress) {
        let now = now_millis();
        let found = self.with(|s| {
            let conn = s.db.connection();
            if !is_on(conn)? || !Sessions::new(&s.db, &s.account).has_session(&recipient).unwrap_or(false) {
                return Ok::<_, EngineError>(None);
            }
            let mailbox: Option<(Vec<u8>, String)> = conn
                .query_row("SELECT secret, relays FROM mailboxes_out WHERE device = ?1", [recipient.to_base32()], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((secret, relays)) = mailbox else { return Ok(None) };
            let Some(secret) = secret_from(&secret) else { return Ok(None) };
            let items: Vec<store::Outgoing> = conn
                .prepare(
                    "SELECT id, message_id, payload, kind FROM outbox
                     WHERE recipient = ?1 AND kind = ?2 AND relayed_at <= ?3 ORDER BY id",
                )?
                .query_map(
                    params![recipient.to_base32(), store::OUTBOX_CONTENT, now.saturating_sub(REPUBLISH_MILLIS)],
                    |r| Ok(store::Outgoing { id: r.get(0)?, message: r.get(1)?, payload: r.get(2)?, kind: r.get(3)? }),
                )?
                .filter_map(Result::ok)
                .collect();
            Ok(Some((zeroize::Zeroizing::new(secret), nostr::parse_relays(&relays), items)))
        });
        let Ok(Some((secret, relays, items))) = found else { return };
        if relays.is_empty() {
            return;
        }
        for item in items {
            let Ok(deliver) = self.seal(&recipient, &item) else { return };
            let epoch = nostr::epoch_of(now_secs());
            let Some(content) = nostr::seal(&secret, epoch, &deliver.encode_to_vec()) else { return };
            if content.len() > nostr::MAX_ENVELOPE {
                continue;
            }
            let Ok(created_at) = self.with(|s| next_clock(s.db.connection(), now_secs())) else { return };
            let Some(event) = NostrEvent::envelope(&nostr::tag(&secret, epoch), content, created_at) else { return };
            if !self.publish(&relays, &event).await {
                // No relay took it: nothing after it would fare better now.
                return;
            }
            let changed = self.with(|s| {
                let conn = s.db.connection();
                conn.execute("UPDATE outbox SET relayed_at = ?2 WHERE id = ?1", params![item.id, now_millis()])?;
                let Some(message) = item.message else { return Ok::<_, rusqlite::Error>(None) };
                let moved = conn.execute(
                    "UPDATE messages SET state = ?2 WHERE id = ?1 AND state = ?3",
                    params![message, MessageState::Relayed as i64, MessageState::Queued as i64],
                )?;
                Ok((moved > 0).then_some(message))
            });
            if let Ok(Some(message)) = changed {
                self.emit(super::Event::MessageChanged { message, state: MessageState::Relayed });
            }
        }
    }

    /// Publishes an event to every relay at once; true as soon as one has taken it. The rest
    /// finish in the background.
    async fn publish(&self, relays: &[RelayUrl], event: &NostrEvent) -> bool {
        let (tx, mut rx) = mpsc::channel::<bool>(relays.len().max(1));
        for relay in relays.iter().take(nostr::MAX_RELAYS) {
            let (engine, relay, event, tx) = (self.clone(), relay.clone(), event.clone(), tx.clone());
            tokio::spawn(async move {
                let taken =
                    tokio::time::timeout(PUBLISH_TIMEOUT, engine.publish_one(&relay, &event)).await.unwrap_or(false);
                let _ = tx.send(taken).await;
            });
        }
        drop(tx);
        while let Some(taken) = rx.recv().await {
            if taken {
                return true;
            }
        }
        false
    }

    async fn publish_one(&self, relay: &RelayUrl, event: &NostrEvent) -> bool {
        let Ok(mut connection) = self.inner.transport.relay(relay).await else {
            crate::diag::note(format!("Relay {relay} couldn't be reached"));
            return false;
        };
        if connection.send(client::event(event)).await.is_err() {
            return false;
        }
        while let Some(text) = connection.recv().await {
            if let Some(RelaySaid::Ok { id, accepted }) = client::read(&text)
                && id == event.id
            {
                return accepted;
            }
        }
        false
    }

    /// Keeps a subscription on every relay this device listens on, for as long as the engine
    /// runs, starting again whenever the mailboxes, the relays or the week change.
    pub(super) async fn relay_loop(&self) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            if *stop.borrow() {
                return;
            }
            let plan = self.with(|s| plan(s.db.connection(), now_secs())).ok().flatten();
            let mut listeners = Vec::new();
            let mut until = Duration::from_secs(24 * 60 * 60);
            if let Some(plan) = plan {
                until = Duration::from_secs(plan.until_secs.saturating_sub(now_secs()).max(1));
                let plan = Arc::new(plan);
                for relay in &plan.relays {
                    let (engine, relay, plan) = (self.clone(), relay.clone(), Arc::clone(&plan));
                    listeners.push(tokio::spawn(async move { engine.listen(&relay, &plan).await }));
                }
            }
            tokio::select! {
                () = self.inner.relay_change.notified() => {}
                () = tokio::time::sleep(until) => {}
                _ = stop.changed() => {}
            }
            for listener in listeners {
                listener.abort();
            }
        }
    }

    /// Listens on one relay, reconnecting with a growing pause when it goes away.
    async fn listen(&self, relay: &RelayUrl, plan: &Plan) {
        let mut pause = RECONNECT_FIRST;
        loop {
            if self.listen_once(relay, plan).await {
                pause = RECONNECT_FIRST;
            }
            tokio::time::sleep(pause).await;
            pause = pause.saturating_mul(2).min(RECONNECT_MOST);
        }
    }

    /// One connection to a relay, until it closes. True if it got as far as being caught up.
    async fn listen_once(&self, relay: &RelayUrl, plan: &Plan) -> bool {
        let key = format!("{SETTING_CAUGHT_UP}{relay}");
        let since = self
            .with(|s| setting_u64(s.db.connection(), &key))
            .ok()
            .flatten()
            .map_or_else(|| now_secs().saturating_sub(nostr::KEEP_SECONDS), |t| t.saturating_sub(LOOK_BACK_SECS));
        let Ok(mut connection) = self.inner.transport.relay(relay).await else {
            crate::diag::note(format!("Relay {relay} couldn't be reached"));
            return false;
        };
        let Ok(id) = random::array::<8>() else { return false };
        let subscription = data_encoding::HEXLOWER.encode(&id);
        let filter = Filter { tags: plan.tags.clone(), since };
        if connection.send(client::req(&subscription, &filter)).await.is_err() {
            return false;
        }
        let mut stored: Vec<NostrEvent> = Vec::new();
        let mut caught_up = false;
        loop {
            let Ok(Some(text)) = tokio::time::timeout(QUIET_TIMEOUT, connection.recv()).await else {
                return caught_up;
            };
            match client::read(&text) {
                Some(RelaySaid::Event { subscription: s, event }) if s == subscription => {
                    if caught_up {
                        self.take_envelope(plan, &event);
                        let _ = self.with(|s| put(s.db.connection(), &key, &now_secs().to_be_bytes()));
                    } else {
                        stored.push(event);
                        if stored.len() >= MAX_BUFFERED {
                            self.take_in_order(plan, &mut stored);
                        }
                    }
                }
                Some(RelaySaid::Eose { subscription: s }) if s == subscription => {
                    self.take_in_order(plan, &mut stored);
                    caught_up = true;
                    let _ = self.with(|s| put(s.db.connection(), &key, &now_secs().to_be_bytes()));
                }
                Some(RelaySaid::Closed { subscription: s }) if s == subscription => return caught_up,
                _ => {}
            }
        }
    }

    fn take_in_order(&self, plan: &Plan, events: &mut Vec<NostrEvent>) {
        events.sort_by_key(|e| e.created_at);
        for event in events.drain(..) {
            self.take_envelope(plan, &event);
        }
    }

    /// Opens an envelope with whichever mailbox of this device it is for, and takes it in as a
    /// direct delivery would be. Envelopes that aren't for this device are left alone.
    fn take_envelope(&self, plan: &Plan, event: &NostrEvent) {
        if event.kind != nostr::KIND || event.id.len() != 64 {
            return;
        }
        let Some(tag) = event.tag("z") else { return };
        let Some(candidates) = plan.keys.get(tag) else { return };
        let seen = self
            .with(|s| {
                s.db.connection()
                    .query_row("SELECT 1 FROM relay_seen WHERE id = ?1", [&event.id], |_| Ok(()))
                    .optional()
                    .map(|found| found.is_some())
            })
            .unwrap_or(false);
        if seen {
            return;
        }
        for (device, key) in candidates {
            let Some(plain) = nostr::open(key, tag, &event.content) else { continue };
            let Ok(deliver) = proto::Deliver::decode(plain.as_slice()) else { return };
            // A mailbox is for one device's envelopes only.
            if OnionAddress::from_public_key_bytes(&deliver.sender).ok() != Some(*device) {
                return;
            }
            let status = self.receive(&deliver);
            if status != AckStatus::Unknown {
                let _ = self.with(|s| {
                    let conn = s.db.connection();
                    conn.execute(
                        "INSERT OR IGNORE INTO relay_seen (id, at) VALUES (?1, ?2)",
                        params![event.id, now_millis()],
                    )?;
                    conn.execute(
                        "DELETE FROM relay_seen WHERE id NOT IN (SELECT id FROM relay_seen ORDER BY at DESC LIMIT ?1)",
                        [SEEN_KEPT],
                    )
                });
            }
            return;
        }
    }

    /// Delivers directly, and leaves what is waiting on relays too if that takes more than a few
    /// seconds or fails.
    pub(super) async fn deliver_or_relay(&self, recipient: OnionAddress) -> Result<(), Stop> {
        let delivering = self.deliver_all(recipient);
        tokio::pin!(delivering);
        let relaying = async {
            tokio::time::sleep(RELAY_AFTER).await;
            self.publish_waiting(recipient).await;
        };
        tokio::pin!(relaying);
        let mut relayed = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut delivering => break outcome,
                () = &mut relaying, if !relayed => relayed = true,
            }
        };
        if !relayed && matches!(outcome, Err(Stop::Later)) {
            self.publish_waiting(recipient).await;
        }
        outcome
    }
}

/// Receiving while locked (see [`crate::locked`]): what the locked service needs, and taking in
/// what it kept.
impl<T: Transport> Engine<T> {
    /// What the locked service needs to go on receiving once this engine has stopped.
    pub fn locked_state(&self) -> Result<LockedState, EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            let on = is_on(conn)?;
            let relays = if on { my_relays(conn)? } else { Vec::new() };
            let mailboxes = if on && !relays.is_empty() {
                conn.prepare("SELECT device, secret FROM mailboxes_in ORDER BY device")?
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                    .filter_map(Result::ok)
                    .filter_map(|(device, secret)| {
                        Some((OnionAddress::parse(&device).ok()?, Zeroizing::new(secret_from(&secret)?)))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let mut caught_up = HashMap::new();
            for relay in &relays {
                if let Some(at) = setting_u64(conn, &format!("{SETTING_CAUGHT_UP}{relay}"))? {
                    caught_up.insert(relay.as_str().to_owned(), at);
                }
            }
            Ok(LockedState {
                onion_seed: Zeroizing::new(s.account.onion_key().to_bytes()),
                mailboxes,
                relays,
                decoy_seed: Zeroizing::new(decoy_seed(conn)?),
                caught_up,
                ring_keys: super::consent::ring_keys(conn)?,
            })
        })
    }

    /// Carries on from where the locked service got to on each relay.
    pub fn adopt_caught_up(&self, caught_up: &HashMap<String, u64>) {
        let _ = self.with(|s| {
            let conn = s.db.connection();
            for (relay, at) in caught_up {
                let key = format!("{SETTING_CAUGHT_UP}{relay}");
                if setting_u64(conn, &key)?.is_none_or(|known| known < *at) {
                    put(conn, &key, &at.to_be_bytes())?;
                }
            }
            Ok::<(), rusqlite::Error>(())
        });
        self.inner.relay_change.notify_one();
    }

    /// Takes in what arrived while locked, oldest first, as if it had just arrived. Returns what
    /// couldn't be stored yet, to keep for next time.
    pub fn take_locked(&self, delivered: Vec<proto::Deliver>) -> Vec<proto::Deliver> {
        delivered.into_iter().filter(|deliver| self.receive(deliver) == AckStatus::Unknown).collect()
    }
}
