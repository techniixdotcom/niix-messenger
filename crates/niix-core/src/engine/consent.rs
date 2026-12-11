use prost::Message as _;
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use super::{Contact, Content, Engine, EngineError, Event, Id, Sender, content, now_millis, proto, store};
use crate::db::{get_setting, put_setting};
use crate::onion::OnionAddress;
use crate::ring;
use crate::transport::Transport;

const SETTING_RING_ROOT: &str = "ring.root";

fn ring_root(conn: &Connection) -> Result<Zeroizing<[u8; 32]>, EngineError> {
    if let Some(root) = get_setting(conn, SETTING_RING_ROOT)?.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
        return Ok(Zeroizing::new(root));
    }
    let root: [u8; 32] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
    put_setting(conn, SETTING_RING_ROOT, &root)?;
    Ok(Zeroizing::new(root))
}

pub(super) fn allowed(contact: &Contact) -> bool {
    contact.calls && contact.verified && contact.accepted && !contact.blocked
}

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

pub(super) fn forget(conn: &Connection, devices: &[OnionAddress]) -> rusqlite::Result<()> {
    for device in devices {
        conn.execute("DELETE FROM ring_keys_out WHERE device = ?1", [device.to_base32()])?;
    }
    Ok(())
}

pub(super) fn ring_key_for(conn: &Connection, device: &OnionAddress) -> Option<Zeroizing<[u8; 32]>> {
    let key: Vec<u8> = conn
        .query_row("SELECT key FROM ring_keys_out WHERE device = ?1", [device.to_base32()], |r| r.get(0))
        .optional()
        .ok()??;
    <[u8; 32]>::try_from(key.as_slice()).ok().map(Zeroizing::new)
}

pub(super) fn ring_keys(conn: &Connection) -> Result<Vec<Zeroizing<[u8; 32]>>, EngineError> {
    let root = ring_root(conn)?;
    Ok(store::contacts(conn)?.iter().filter(|c| allowed(c)).map(|c| ring::ring_key(&root, &c.address)).collect())
}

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

// ---- Engine ----
impl<T: Transport> Engine<T> {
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
