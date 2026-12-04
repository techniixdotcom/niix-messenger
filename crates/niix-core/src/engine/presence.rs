//! Who can reach this device, and what an observer can learn from its traffic.
//!
//! - **Only contacts may write**: with it on, anything from someone who is neither an accepted
//!   contact nor in one of this device's groups is dropped unread. Their device is told it was
//!   stored, so it learns nothing.
//! - **Announcing when back online**: after starting, or when the network comes back, each
//!   accepted contact is sent a tiny [`proto::Online`] inside the Signal session, so their device
//!   sends what was waiting for this one at once instead of at its next retry. Off by default:
//!   it tells them when this device comes online.
//! - **Cover traffic**: at random moments, a [`proto::Cover`] of random length goes to a random
//!   contact, sealed like a message, so an observer can't tell real chatting from none. These
//!   are never left on relays, and are dropped if they can't go within a few minutes.

use std::time::Duration;

use prost::Message as _;
use rusqlite::{Connection, OptionalExtension, params};

use super::{Contact, Content, Engine, EngineError, content, now_millis, proto, put_setting, sendable, store};
use crate::onion::OnionAddress;
use crate::transport::Transport;

const SETTING_ALLOWLIST: &str = "allowlist.on";
const SETTING_ANNOUNCE: &str = "announce.on";
const SETTING_COVER: &str = "cover.on";
/// The shortest and longest wait between two pieces of cover traffic.
const COVER_MIN_SECS: u64 = 20;
const COVER_MAX_SECS: u64 = 180;
/// Cover traffic or an announcement that couldn't go within this long is dropped.
const TRANSIENT_FOR_MILLIS: i64 = 5 * 60 * 1000;
/// The longest padding a piece of cover traffic carries.
const MAX_COVER_PADDING: usize = 900;
/// The least time between two announcements.
const ANNOUNCE_EVERY_MILLIS: i64 = 10 * 60 * 1000;

fn flag(conn: &Connection, key: &str, default: bool) -> bool {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get::<_, Vec<u8>>(0))
        .optional()
        .ok()
        .flatten()
        .map_or(default, |v| v.first() == Some(&1))
}

/// True if only contacts may write.
pub(super) fn allowlist_on(conn: &Connection) -> bool {
    flag(conn, SETTING_ALLOWLIST, false)
}

/// True if `contact` may write while only contacts may: accepted, or in one of this device's
/// groups.
pub(super) fn may_write(conn: &Connection, contact: Option<&Contact>) -> rusqlite::Result<bool> {
    let Some(contact) = contact else { return Ok(false) };
    if contact.accepted {
        return Ok(true);
    }
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM group_members g JOIN conversations v ON v.id = g.conversation_id
                        WHERE g.contact_id = ?1 AND v.left = 0 AND v.accepted = 1)",
        [contact.id],
        |r| r.get(0),
    )
}

/// A contact said they are back online: what waits for their devices is sent now.
pub(super) fn take_online(conn: &Connection, contact: &Contact, now: i64) -> rusqlite::Result<()> {
    for device in store::contact_targets(conn, contact)? {
        conn.execute(
            "UPDATE outbox SET next_try_at = ?2 WHERE recipient = ?1 AND next_try_at > ?2",
            params![device.to_base32(), now],
        )?;
    }
    Ok(())
}

/// Drops cover traffic and announcements that couldn't go in time.
fn drop_stale(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM outbox WHERE kind = ?1 AND created_at < ?2",
        params![store::OUTBOX_TRANSIENT, now.saturating_sub(TRANSIENT_FOR_MILLIS)],
    )
    .map(|_| ())
}

fn random_below(limit: u64) -> u64 {
    crate::random::array::<8>().map_or(0, |b| u64::from_be_bytes(b).checked_rem(limit.max(1)).unwrap_or(0))
}

impl<T: Transport> Engine<T> {
    /// True if only contacts may write.
    pub fn allowlist_only(&self) -> bool {
        self.with(|s| allowlist_on(s.db.connection()))
    }

    /// Lets only contacts write, or anyone (who then arrives as a request).
    pub fn set_allowlist_only(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), SETTING_ALLOWLIST, &[u8::from(on)]))
    }

    /// True if contacts are told when this device is back online.
    pub fn announce_online(&self) -> bool {
        self.with(|s| flag(s.db.connection(), SETTING_ANNOUNCE, false))
    }

    /// Tells contacts when this device is back online, or stops.
    pub fn set_announce_online(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), SETTING_ANNOUNCE, &[u8::from(on)]))?;
        if on {
            self.announce();
        }
        Ok(())
    }

    /// True if cover traffic is sent.
    pub fn cover_traffic(&self) -> bool {
        self.with(|s| flag(s.db.connection(), SETTING_COVER, false))
    }

    /// Sends cover traffic, or stops.
    pub fn set_cover_traffic(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), SETTING_COVER, &[u8::from(on)]))?;
        self.inner.cover_change.notify_one();
        Ok(())
    }

    /// If announcing is on and it wasn't done lately, tells every accepted contact this device
    /// is online.
    pub(super) fn announce(&self) {
        let now = now_millis();
        let sent = self.with(|s| {
            let conn = s.db.connection();
            if sendable(&s.me).is_err() || !flag(conn, SETTING_ANNOUNCE, false) {
                return Ok::<_, EngineError>(false);
            }
            let last: i64 = conn
                .query_row("SELECT value FROM settings WHERE key = 'announce.last'", [], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
                .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
                .map_or(0, i64::from_be_bytes);
            if now.saturating_sub(last) < ANNOUNCE_EVERY_MILLIS {
                return Ok(false);
            }
            put_setting(conn, "announce.last", &now.to_be_bytes())?;
            let payload = Content::of(content::Kind::Online(proto::Online {})).encode_to_vec();
            for contact in store::contacts(conn)?.iter().filter(|c| c.accepted && !c.blocked) {
                for target in store::contact_targets(conn, contact)? {
                    store::enqueue_transient(conn, &target, &payload, now)?;
                }
            }
            Ok(true)
        });
        if matches!(sent, Ok(true)) {
            crate::diag::note("Told contacts this device is online");
            self.inner.wake.notify_one();
        }
    }

    /// While cover traffic is on, sends a piece at random moments to a random contact device.
    pub(super) async fn cover_loop(&self) {
        let mut stop = self.stopped();
        loop {
            let wait =
                Duration::from_secs(COVER_MIN_SECS.saturating_add(random_below(COVER_MAX_SECS - COVER_MIN_SECS)));
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.inner.cover_change.notified() => continue,
                _ = stop.changed() => return,
            }
            if *stop.borrow() {
                return;
            }
            let now = now_millis();
            let chosen = self.with(|s| {
                let conn = s.db.connection();
                drop_stale(conn, now)?;
                if sendable(&s.me).is_err() || !flag(conn, SETTING_COVER, false) {
                    return Ok::<_, EngineError>(None);
                }
                let mut targets: Vec<OnionAddress> = Vec::new();
                for contact in store::contacts(conn)?.iter().filter(|c| c.accepted && !c.blocked) {
                    targets.extend(store::contact_targets(conn, contact)?);
                }
                if targets.is_empty() {
                    return Ok(None);
                }
                let at = usize::try_from(random_below(targets.len() as u64)).unwrap_or(0);
                let Some(target) = targets.get(at).copied() else { return Ok(None) };
                let length = usize::try_from(random_below(MAX_COVER_PADDING as u64)).unwrap_or(0);
                let mut padding = vec![0u8; length];
                crate::random::fill(&mut padding).map_err(|_| EngineError::Invalid("no randomness"))?;
                let payload = Content::of(content::Kind::Cover(proto::Cover { padding })).encode_to_vec();
                store::enqueue_transient(conn, &target, &payload, now)?;
                Ok(Some(target))
            });
            if matches!(chosen, Ok(Some(_))) {
                self.inner.wake.notify_one();
            }
        }
    }
}
