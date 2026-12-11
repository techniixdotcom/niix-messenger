use std::sync::atomic::Ordering;

use prost::Message as _;
use rusqlite::Connection;

use super::{Contact, Content, Engine, EngineError, Event, Id, Sender, content, now_millis, proto, store, to_own};
use crate::transport::Transport;

pub(super) fn take_nomination(
    conn: &Connection,
    contact: Option<&Contact>,
    nomination: &proto::WipeNomination,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(contact) = contact.filter(|c| c.accepted && !c.blocked) else { return Ok(()) };
    store::set_can_wipe(conn, contact.id, nomination.allowed)?;
    events.push(Event::ContactsChanged);
    Ok(())
}

pub(super) fn honoured(from: &Sender, contact: Option<&Contact>) -> bool {
    from.own || contact.is_some_and(|c| c.may_wipe && c.accepted && !c.blocked)
}

// ---- Engine ----
impl<T: Transport> Engine<T> {
    pub fn set_may_wipe(&self, contact: Id, allowed: bool) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            let found = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
            if allowed && (!found.accepted || found.blocked) {
                return Err(EngineError::Invalid("only accepted contacts can wipe"));
            }
            store::set_may_wipe(conn, contact, allowed)?;
            let payload = Content::of(content::Kind::WipeNomination(proto::WipeNomination { allowed })).encode_to_vec();
            for target in store::contact_targets(conn, &found)? {
                store::enqueue(conn, None, &target, &payload, now_millis())?;
            }
            Ok::<_, EngineError>(())
        })?;
        self.inner.wake.notify_one();
        self.emit(Event::ContactsChanged);
        Ok(())
    }

    pub fn wipe_contact(&self, contact: Id) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            let found = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
            if !found.can_wipe || found.blocked {
                return Err(EngineError::Invalid("not allowed to wipe"));
            }
            let payload = Content::of(content::Kind::Wipe(proto::Wipe {})).encode_to_vec();
            for target in store::contact_targets(conn, &found)? {
                store::enqueue(conn, None, &target, &payload, now_millis())?;
            }
            Ok::<_, EngineError>(())
        })?;
        self.inner.wake.notify_one();
        Ok(())
    }

    pub async fn wipe_own_devices(&self, within: std::time::Duration) -> bool {
        let others = self.with(|s| {
            let conn = s.db.connection();
            let payload = Content::of(content::Kind::Wipe(proto::Wipe {})).encode_to_vec();
            to_own(conn, &s.me, &payload, now_millis()).map(|()| s.me.others())
        });
        let Ok(others) = others else { return false };
        if others.is_empty() {
            return true;
        }
        let deadline = tokio::time::Instant::now().checked_add(within);
        loop {
            self.flush().await;
            let waiting = self
                .with(|s| store::due_recipients(s.db.connection(), i64::MAX))
                .map(|due| others.iter().any(|o| due.contains(o)))
                .unwrap_or(true);
            if !waiting {
                return true;
            }
            if deadline.is_none_or(|d| tokio::time::Instant::now() >= d) {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    pub fn wipe_requested(&self) -> bool {
        self.inner.wipe_requested.load(Ordering::Relaxed)
    }
}
