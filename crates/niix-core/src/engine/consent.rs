//! Calls only between people who allowed them.
//!
//! Calls are off for every contact until the user turns them on, and they can only be turned on
//! for a verified contact. Each of this account's devices tells each of the contact's devices,
//! in a [`proto::CallPermission`] inside the Signal session, with a ring key for ringing it while
//! locked (see [`crate::ring`]). The other devices of the account learn the setting in the
//! contact's [`proto::ContactSync`], and send their own.
//!
//! The rule that matters is the callee's: an offer from someone this device hasn't allowed, or
//! who isn't verified, is answered "not permitted" before anything rings. Turning calls off,
//! unverifying, blocking, or accepting a changed safety number turns them off, and ends a call
//! in progress with that contact.

use prost::Message as _;
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use super::{Contact, Content, Engine, EngineError, Event, Id, Sender, content, now_millis, proto, store};
use crate::onion::OnionAddress;
use crate::ring;
use crate::transport::Transport;

const SETTING_RING_ROOT: &str = "ring.root";

/// This device's ring root, made the first time it is needed.
fn ring_root(conn: &Connection) -> Result<Zeroizing<[u8; 32]>, EngineError> {
    let found: Option<Vec<u8>> =
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [SETTING_RING_ROOT], |r| r.get(0)).optional()?;
    if let Some(root) = found.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
        return Ok(Zeroizing::new(root));
    }
    let root: [u8; 32] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SETTING_RING_ROOT, root.as_slice()],
    )?;
    Ok(Zeroizing::new(root))
}

/// True if calls with `contact` may ring here and be placed from here.
pub(super) fn allowed(contact: &Contact) -> bool {
    contact.calls && contact.verified && contact.accepted && !contact.blocked
}

/// Queues this device's permission, or its withdrawal, for each of the contact's devices.
pub(super) fn tell(conn: &Connection, contact: &Contact, now: i64) -> Result<(), EngineError> {
    let on = allowed(contact);
    let ring_key = if on { ring::ring_key(&*ring_root(conn)?, &contact.address).to_vec() } else { Vec::new() };
    let payload =
        Content::of(content::Kind::CallPermission(proto::CallPermission { allowed: on, ring_key })).encode_to_vec();
    for target in store::contact_targets(conn, contact)? {
        store::enqueue(conn, None, &target, &payload, now)?;
    }
    Ok(())
}

/// Takes in a contact device's permission.
pub(super) fn take(
    conn: &Connection,
    from: &Sender,
    contact: Option<&Contact>,
    permission: &proto::CallPermission,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(contact) = contact.filter(|c| c.accepted && !c.blocked) else { return Ok(()) };
    store::set_they_allow_calls(conn, contact.id, permission.allowed)?;
    let device = from.device.to_base32();
    match <[u8; 32]>::try_from(permission.ring_key.as_slice()) {
        Ok(key) if permission.allowed => {
            conn.execute(
                "INSERT INTO ring_keys_out (device, key) VALUES (?1, ?2)
                 ON CONFLICT(device) DO UPDATE SET key = excluded.key",
                params![device, key.as_slice()],
            )?;
        }
        _ => {
            conn.execute("DELETE FROM ring_keys_out WHERE device = ?1", [device])?;
        }
    }
    events.push(Event::ContactsChanged);
    Ok(())
}

/// Forgets what a contact's devices gave for ringing them.
pub(super) fn forget(conn: &Connection, devices: &[OnionAddress]) -> rusqlite::Result<()> {
    for device in devices {
        conn.execute("DELETE FROM ring_keys_out WHERE device = ?1", [device.to_base32()])?;
    }
    Ok(())
}

/// The key one of a contact's devices gave for ringing it while locked.
pub(super) fn ring_key_for(conn: &Connection, device: &OnionAddress) -> Option<Zeroizing<[u8; 32]>> {
    let key: Vec<u8> = conn
        .query_row("SELECT key FROM ring_keys_out WHERE device = ?1", [device.to_base32()], |r| r.get(0))
        .optional()
        .ok()??;
    <[u8; 32]>::try_from(key.as_slice()).ok().map(Zeroizing::new)
}

/// The ring keys this device gave out, to keep while locked.
pub(super) fn ring_keys(conn: &Connection) -> Result<Vec<Zeroizing<[u8; 32]>>, EngineError> {
    let root = ring_root(conn)?;
    Ok(store::contacts(conn)?.iter().filter(|c| allowed(c)).map(|c| ring::ring_key(&root, &c.address)).collect())
}

/// Turns calls off with a contact: their devices are told. Returns true if they were on.
pub(super) fn turn_off(conn: &Connection, contact: Id, now: i64) -> Result<bool, EngineError> {
    let Some(found) = store::contact(conn, contact)? else { return Ok(false) };
    if !found.calls {
        return Ok(false);
    }
    store::set_calls(conn, contact, false)?;
    let found = Contact { calls: false, ..found };
    tell(conn, &found, now)?;
    Ok(true)
}

impl<T: Transport> Engine<T> {
    /// Allows calls with a contact, or stops. Only a verified contact can be allowed. They are
    /// told; turning calls off ends a call with them in progress.
    pub fn set_calls_allowed(&self, contact: Id, allowed: bool) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            let found = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
            if allowed && !(found.verified && found.accepted && !found.blocked) {
                return Err(EngineError::Invalid("verify before allowing calls"));
            }
            store::set_calls(conn, contact, allowed)?;
            tell(conn, &Contact { calls: allowed, ..found }, now_millis())
        })?;
        if !allowed {
            self.end_calls_with(contact);
        }
        self.sync_contact(contact);
        self.inner.wake.notify_one();
        self.emit(Event::ContactsChanged);
        Ok(())
    }
}
