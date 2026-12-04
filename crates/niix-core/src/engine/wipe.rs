//! Wiping from afar.
//!
//! Off by default. The user can nominate contacts who may erase this device: each is told with
//! a [`proto::WipeNomination`], so their device knows it may ask, and told again when it is
//! taken back. A [`proto::Wipe`] is honoured only from a nominated, unblocked contact, over the
//! Signal session, or from another device of this account: wiping one device can wipe the
//! others too. Nothing is sent back: a refusal would let anyone guess, and a confirmation would
//! prove the device exists. The app does the wiping when it hears [`Event::WipeRequested`], or on
//! unlocking if the request waited in the locked inbox.

use std::sync::atomic::Ordering;

use prost::Message as _;
use rusqlite::Connection;

use super::{Contact, Content, Engine, EngineError, Event, Id, Sender, content, now_millis, proto, store, to_own};
use crate::transport::Transport;

/// Takes in a nomination from a contact: whether they let this account wipe their device.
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

/// True if a wipe from `from` is to be honoured.
pub(super) fn honoured(from: &Sender, contact: Option<&Contact>) -> bool {
    from.own || contact.is_some_and(|c| c.may_wipe && c.accepted && !c.blocked)
}

impl<T: Transport> Engine<T> {
    /// Lets a contact erase this device from afar, or stops letting them. They are told.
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

    /// Erases a contact's devices, if they nominated this account to.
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

    /// Asks this account's other devices to erase themselves, and tries for up to `within` to
    /// reach them. Returns true if none is left waiting.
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

    /// True once a wipe from afar has been honoured: the app is to erase everything.
    pub fn wipe_requested(&self) -> bool {
        self.inner.wipe_requested.load(Ordering::Relaxed)
    }
}
