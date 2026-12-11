use std::time::Duration;

use prost::Message as _;
use rusqlite::{Connection, params};

use super::{Contact, Content, Engine, EngineError, content, now_millis, proto, put_setting, sendable, store};
use crate::db::get_setting;
use crate::onion::OnionAddress;
use crate::transport::Transport;

const SETTING_ALLOWLIST: &str = "allowlist.on";
const SETTING_ANNOUNCE: &str = "announce.on";
const SETTING_COVER: &str = "cover.on";
const COVER_MIN_SECS: u64 = 20;
const COVER_MAX_SECS: u64 = 180;
const TRANSIENT_FOR_MILLIS: i64 = 5 * 60 * 1000;
const MAX_COVER_PADDING: usize = 900;
const ANNOUNCE_EVERY_MILLIS: i64 = 10 * 60 * 1000;

pub(super) fn flag(conn: &Connection, key: &str, default: bool) -> bool {
    get_setting(conn, key).ok().flatten().map_or(default, |v| v.first() == Some(&1))
}

pub(super) fn allowlist_on(conn: &Connection) -> bool {
    flag(conn, SETTING_ALLOWLIST, false)
}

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

pub(super) fn take_online(conn: &Connection, contact: &Contact, now: i64) -> rusqlite::Result<()> {
    for device in store::contact_targets(conn, contact)? {
        conn.execute(
            "UPDATE outbox SET next_try_at = ?2 WHERE recipient = ?1 AND next_try_at > ?2",
            params![device.to_base32(), now],
        )?;
    }
    Ok(())
}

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

// ---- Engine ----
impl<T: Transport> Engine<T> {
    pub fn allowlist_only(&self) -> bool {
        self.with(|s| allowlist_on(s.db.connection()))
    }

    pub fn set_allowlist_only(&self, on: bool) -> Result<(), EngineError> {
        Ok(self.with(|s| put_setting(s.db.connection(), SETTING_ALLOWLIST, &[u8::from(on)]))?)
    }

    pub fn announce_online(&self) -> bool {
        self.with(|s| flag(s.db.connection(), SETTING_ANNOUNCE, false))
    }

    pub fn set_announce_online(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), SETTING_ANNOUNCE, &[u8::from(on)]))?;
        if on {
            self.announce();
        }
        Ok(())
    }

    pub fn cover_traffic(&self) -> bool {
        self.with(|s| flag(s.db.connection(), SETTING_COVER, false))
    }

    pub fn set_cover_traffic(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), SETTING_COVER, &[u8::from(on)]))?;
        self.inner.cover_change.notify_one();
        Ok(())
    }

    pub(super) fn announce(&self) {
        let now = now_millis();
        let sent = self.with(|s| {
            let conn = s.db.connection();
            if sendable(&s.me).is_err() || !flag(conn, SETTING_ANNOUNCE, false) {
                return Ok::<_, EngineError>(false);
            }
            let last: i64 = get_setting(conn, "announce.last")?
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
