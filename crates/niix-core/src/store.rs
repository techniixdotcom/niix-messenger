use rusqlite::{Connection, OptionalExtension, params};

use crate::onion::OnionAddress;

pub type Id = i64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub id: Id,
    pub address: OnionAddress,
    pub name: String,
    pub pinned_key: Option<Vec<u8>>,
    pub verified: bool,
    pub blocked: bool,
    pub accepted: bool,
    pub calls: bool,
    pub they_allow_calls: bool,
    pub may_wipe: bool,
    pub can_wipe: bool,
    pub has_picture: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum MessageState {
    Queued = 0,
    Sent = 1,
    Read = 2,
    Received = 3,
    Seen = 4,
    Failed = 5,
    Relayed = 6,
}

// ---- MessageState ----
impl MessageState {
    fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Sent,
            2 => Self::Read,
            3 => Self::Received,
            4 => Self::Seen,
            5 => Self::Failed,
            6 => Self::Relayed,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: Id,
    pub conversation: Id,
    pub wire_id: [u8; 16],
    pub outgoing: bool,
    pub body: String,
    pub sent_at: i64,
    pub state: MessageState,
    pub expires_at: Option<i64>,
    pub attachment: Option<Attachment>,
    pub sender_name: Option<String>,
    pub notice: Option<Notice>,
    pub reply: Option<Quoted>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quoted {
    pub id: Option<Id>,
    pub body: String,
    pub sender_name: Option<String>,
}

// ---- Quoted ----
impl Quoted {
    fn missing() -> Self {
        Self { id: None, body: String::new(), sender_name: None }
    }
}

pub const MAX_PICTURE_BYTES: usize = 64 * 1024;

pub fn is_picture(image: &[u8]) -> bool {
    image.len() <= MAX_PICTURE_BYTES
        && (image.starts_with(&[0xff, 0xd8, 0xff]) || image.starts_with(b"\x89PNG\r\n\x1a\n"))
}

const KIND_TEXT: i64 = 0;
const KIND_FILE: i64 = 1;
const KIND_NOTICE: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NoticeKind {
    Created = 0,
    Renamed = 1,
    Added = 2,
    Removed = 3,
    Left = 4,
    AddedYou = 5,
    RemovedYou = 6,
    CallOutgoing = 7,
    CallIncoming = 8,
    CallMissed = 9,
    CallDeclined = 10,
    AdminChanged = 11,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
}

// ---- Notice ----
impl Notice {
    const KINDS: [NoticeKind; 12] = [
        NoticeKind::Created,
        NoticeKind::Renamed,
        NoticeKind::Added,
        NoticeKind::Removed,
        NoticeKind::Left,
        NoticeKind::AddedYou,
        NoticeKind::RemovedYou,
        NoticeKind::CallOutgoing,
        NoticeKind::CallIncoming,
        NoticeKind::CallMissed,
        NoticeKind::CallDeclined,
        NoticeKind::AdminChanged,
    ];
    const CODES: &'static str = "0123456789ab";

    fn encode(&self) -> String {
        let code = Self::CODES.chars().nth(self.kind as usize).unwrap_or('0');
        format!("{code}{}", self.text)
    }

    fn decode(body: &[u8]) -> Self {
        let body = String::from_utf8_lossy(body);
        let mut chars = body.chars();
        let kind = chars
            .next()
            .and_then(|c| Self::CODES.find(c))
            .and_then(|at| Self::KINDS.get(at).copied())
            .unwrap_or(NoticeKind::Created);
        Self { kind, text: chars.as_str().to_owned() }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod notice_tests {
    use super::*;

    #[test]
    fn every_notice_kind_is_stored_and_read_back() {
        for kind in Notice::KINDS {
            let notice = Notice { kind, text: "12".into() };
            assert_eq!(Notice::decode(notice.encode().as_bytes()), notice);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum AttachmentKind {
    File = 0,
    Image = 1,
    Voice = 2,
}

// ---- AttachmentKind ----
impl AttachmentKind {
    pub fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Image,
            2 => Self::Voice,
            _ => Self::File,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum AttachmentState {
    Transferring = 0,
    Here = 1,
    Unavailable = 2,
}

// ---- AttachmentState ----
impl AttachmentState {
    fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Here,
            2 => Self::Unavailable,
            _ => Self::Transferring,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Attachment {
    pub kind: AttachmentKind,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub cipher_size: u64,
    pub key: [u8; 32],
    pub digest: [u8; 32],
    pub duration_ms: u32,
    pub state: AttachmentState,
}

// ---- Attachment ----
impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Attachment({:?}, {} bytes, {:?})", self.kind, self.size, self.state)
    }
}

pub const OUTBOX_CONTENT: i64 = 0;
pub const OUTBOX_BLOB: i64 = 1;
pub const OUTBOX_TRANSIENT: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: Id,
    pub message: Option<Id>,
    pub payload: Vec<u8>,
    pub kind: i64,
}

const CONTACT_COLUMNS: &str = "id, address, name, identity_key, verified, blocked, accepted, calls, they_allow_calls, may_wipe, can_wipe, picture IS NOT NULL";
const CONTACT_COLUMNS_C: &str = "c.id, c.address, c.name, c.identity_key, c.verified, c.blocked, c.accepted, c.calls, c.they_allow_calls, c.may_wipe, c.can_wipe, c.picture IS NOT NULL";

pub fn contact_for_sender(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Contact>> {
    match contact_by_address(conn, address)? {
        Some(contact) => Ok(Some(contact)),
        None => contact_by_device(conn, address),
    }
}

const CONTACT_COLUMN_COUNT: usize = 12;

fn contact_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
    let address: String = row.get(1)?;
    let address = OnionAddress::parse(&address)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Contact {
        id: row.get(0)?,
        address,
        name: row.get(2)?,
        pinned_key: row.get(3)?,
        verified: row.get(4)?,
        blocked: row.get(5)?,
        accepted: row.get(6)?,
        calls: row.get(7)?,
        they_allow_calls: row.get(8)?,
        may_wipe: row.get(9)?,
        can_wipe: row.get(10)?,
        has_picture: row.get(11)?,
    })
}

pub fn contact_by_address(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(
        &format!("SELECT {CONTACT_COLUMNS} FROM contacts WHERE address = ?1"),
        [address.to_base32()],
        contact_from,
    )
    .optional()
}

pub fn contact(conn: &Connection, id: Id) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(&format!("SELECT {CONTACT_COLUMNS} FROM contacts WHERE id = ?1"), [id], contact_from).optional()
}

pub fn contacts(conn: &Connection) -> rusqlite::Result<Vec<Contact>> {
    conn.prepare(&format!("SELECT {CONTACT_COLUMNS} FROM contacts ORDER BY name COLLATE NOCASE, id"))?
        .query_map([], contact_from)?
        .collect()
}

pub fn insert_contact(
    conn: &Connection,
    address: &OnionAddress,
    name: &str,
    pinned_key: Option<&[u8]>,
    accepted: bool,
    now: i64,
) -> rusqlite::Result<Id> {
    conn.execute(
        "INSERT INTO contacts (address, name, identity_key, accepted, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![address.to_base32(), name, pinned_key, accepted, now],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO conversations (kind, contact_id, title, last_activity) VALUES (0, ?1, ?2, ?3)",
        params![id, name, now],
    )?;
    Ok(id)
}

pub fn rename_contact(conn: &Connection, id: Id, name: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET name = ?2 WHERE id = ?1", params![id, name])?;
    conn.execute("UPDATE conversations SET title = ?2 WHERE contact_id = ?1", params![id, name])?;
    Ok(())
}

fn set_contact_flag(conn: &Connection, id: Id, column: &'static str, value: bool) -> rusqlite::Result<()> {
    conn.execute(&format!("UPDATE contacts SET {column} = ?2 WHERE id = ?1"), params![id, value]).map(|_| ())
}

pub fn set_calls(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "calls", allowed)
}

pub fn set_they_allow_calls(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "they_allow_calls", allowed)
}

pub fn set_may_wipe(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "may_wipe", allowed)
}

pub fn set_can_wipe(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "can_wipe", allowed)
}

pub fn set_blocked(conn: &Connection, id: Id, blocked: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "blocked", blocked)
}

pub fn set_accepted(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "accepted", true)
}

pub fn set_verified(conn: &Connection, id: Id, verified: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "verified", verified)
}

pub fn delete_contact(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM contacts WHERE id = ?1", [id]).map(|_| ())
}

pub fn conversation_of(conn: &Connection, contact: Id) -> rusqlite::Result<Id> {
    conn.query_row("SELECT id FROM conversations WHERE contact_id = ?1", [contact], |r| r.get(0))
}

pub fn contact_of(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Id>> {
    conn.query_row("SELECT contact_id FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

pub fn disappear_secs(conn: &Connection, conversation: Id) -> rusqlite::Result<u32> {
    conn.query_row("SELECT disappear_secs FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
}

pub fn set_disappear_secs(conn: &Connection, conversation: Id, secs: u32) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET disappear_secs = ?2 WHERE id = ?1", params![conversation, secs]).map(|_| ())
}

#[derive(Debug)]
pub struct NewMessage<'a> {
    pub conversation: Id,
    pub wire_id: &'a [u8; 16],
    pub sender: Option<Id>,
    pub body: &'a str,
    pub sent_at: i64,
    pub received_at: Option<i64>,
    pub state: MessageState,
    pub expire_secs: u32,
    pub has_attachment: bool,
}

pub fn insert_message(conn: &Connection, m: &NewMessage<'_>) -> rusqlite::Result<Option<Id>> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO messages
            (conversation_id, wire_id, sender_id, kind, body, sent_at, received_at, state, expire_secs)
         VALUES (?1, ?2, ?3, ?9, ?4, ?5, ?6, ?7, ?8)",
        params![
            m.conversation,
            m.wire_id.as_slice(),
            m.sender,
            m.body.as_bytes(),
            m.sent_at,
            m.received_at,
            m.state as i64,
            m.expire_secs,
            if m.has_attachment { KIND_FILE } else { KIND_TEXT }
        ],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    let id = conn.last_insert_rowid();
    conn.execute(
        "UPDATE conversations SET last_activity = max(last_activity, ?2) WHERE id = ?1",
        params![m.conversation, m.received_at.unwrap_or(m.sent_at)],
    )?;
    Ok(Some(id))
}

pub fn insert_notice(
    conn: &Connection,
    conversation: Id,
    wire_id: &[u8; 16],
    sender: Option<Id>,
    notice: &Notice,
    now: i64,
) -> rusqlite::Result<Id> {
    conn.execute(
        "INSERT INTO messages (conversation_id, wire_id, sender_id, kind, body, sent_at, received_at, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
        params![
            conversation,
            wire_id.as_slice(),
            sender,
            KIND_NOTICE,
            notice.encode().as_bytes(),
            now,
            MessageState::Seen as i64
        ],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "UPDATE conversations SET last_activity = max(last_activity, ?2) WHERE id = ?1",
        params![conversation, now],
    )?;
    Ok(id)
}

fn message_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let wire_id: Vec<u8> = row.get(2)?;
    let body: Vec<u8> = row.get(4)?;
    let sender: Option<Id> = row.get(3)?;
    let notice = (row.get::<_, i64>(9)? == KIND_NOTICE).then(|| Notice::decode(&body));
    let body = if notice.is_some() { String::new() } else { String::from_utf8_lossy(&body).into_owned() };
    Ok(Message {
        id: row.get(0)?,
        conversation: row.get(1)?,
        wire_id: wire_id
            .as_slice()
            .try_into()
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Blob, Box::new(e)))?,
        outgoing: sender.is_none(),
        body,
        sent_at: row.get(5)?,
        state: MessageState::from_i64(row.get(6)?),
        expires_at: row.get(7)?,
        attachment: None,
        sender_name: row.get(8)?,
        notice,
        reply: row.get::<_, bool>(10)?.then(Quoted::missing),
    })
}

const MESSAGE_COLUMNS: &str = "id, conversation_id, wire_id, sender_id, body, sent_at, state, expires_at, \
     (SELECT name FROM contacts WHERE contacts.id = messages.sender_id), kind, reply_to IS NOT NULL";

fn quote_replies(conn: &Connection, messages: &mut [Message]) -> rusqlite::Result<()> {
    let mut find = conn.prepare(
        "SELECT r.id, r.body, r.kind, (SELECT name FROM contacts WHERE contacts.id = r.sender_id), r.sender_id IS NULL,
                (SELECT name FROM attachments WHERE attachments.message_id = r.id)
         FROM messages m JOIN messages r ON r.wire_id = m.reply_to AND r.conversation_id = m.conversation_id
         WHERE m.id = ?1",
    )?;
    for message in messages.iter_mut().filter(|m| m.reply.is_some()) {
        let found = find
            .query_row([message.id], |r| {
                let body: Vec<u8> = r.get(1)?;
                let kind: i64 = r.get(2)?;
                let file: Option<String> = r.get(5)?;
                let text = String::from_utf8_lossy(&body).into_owned();
                let shown = if kind == KIND_FILE && text.is_empty() { file.unwrap_or_default() } else { text };
                let outgoing: bool = r.get(4)?;
                Ok(Quoted { id: Some(r.get(0)?), body: shown, sender_name: if outgoing { None } else { r.get(3)? } })
            })
            .optional()?;
        message.reply = Some(found.unwrap_or_else(Quoted::missing));
    }
    Ok(())
}

pub fn set_reply_to(conn: &Connection, message: Id, wire_id: &[u8; 16]) -> rusqlite::Result<()> {
    conn.execute("UPDATE messages SET reply_to = ?2 WHERE id = ?1", params![message, wire_id.as_slice()]).map(|_| ())
}

pub fn search(conn: &Connection, conversation: Id, query: &str) -> rusqlite::Result<Vec<Id>> {
    let pattern = format!("%{}%", query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    conn.prepare(
        "SELECT m.id FROM messages m LEFT JOIN attachments a ON a.message_id = m.id
         WHERE m.conversation_id = ?1 AND m.kind != ?3
           AND (CAST(m.body AS TEXT) LIKE ?2 ESCAPE '\\' OR a.name LIKE ?2 ESCAPE '\\')
         ORDER BY m.sent_at DESC, m.id DESC",
    )?
    .query_map(params![conversation, pattern, KIND_NOTICE], |r| r.get(0))?
    .collect()
}

pub fn message_by_wire_id(conn: &Connection, wire_id: &[u8]) -> rusqlite::Result<Option<Message>> {
    let id: Option<Id> =
        conn.query_row("SELECT id FROM messages WHERE wire_id = ?1", [wire_id], |r| r.get(0)).optional()?;
    match id {
        Some(id) => message(conn, id),
        None => Ok(None),
    }
}

pub fn message_sender(conn: &Connection, id: Id) -> rusqlite::Result<Option<Id>> {
    conn.query_row("SELECT sender_id FROM messages WHERE id = ?1", [id], |r| r.get(0))
}

pub fn delete_message(conn: &Connection, id: Id) -> rusqlite::Result<bool> {
    Ok(conn.execute("DELETE FROM messages WHERE id = ?1", [id])? > 0)
}

pub fn set_muted(conn: &Connection, conversation: Id, muted: bool) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET muted = ?2 WHERE id = ?1", params![conversation, muted]).map(|_| ())
}

pub fn is_muted(conn: &Connection, conversation: Id) -> rusqlite::Result<bool> {
    conn.query_row("SELECT muted FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
        .optional()
        .map(|m| m.unwrap_or(false))
}

pub fn set_group_picture(conn: &Connection, conversation: Id, image: Option<&[u8]>) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET picture = ?2 WHERE id = ?1 AND kind = 1", params![conversation, image])
        .map(|_| ())
}

pub fn group_picture(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT picture FROM conversations WHERE id = ?1 AND kind = 1", [conversation], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

pub fn set_picture(conn: &Connection, contact: Id, image: Option<&[u8]>) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET picture = ?2 WHERE id = ?1", params![contact, image]).map(|_| ())
}

pub fn picture(conn: &Connection, contact: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT picture FROM contacts WHERE id = ?1", [contact], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

pub fn messages(conn: &Connection, conversation: Id) -> rusqlite::Result<Vec<Message>> {
    let mut messages: Vec<Message> = conn
        .prepare(&format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE conversation_id = ?1 ORDER BY sent_at, id"))?
        .query_map([conversation], message_from)?
        .collect::<rusqlite::Result<_>>()?;
    let mut files: std::collections::HashMap<Id, Attachment> = conn
        .prepare(&format!(
            "SELECT a.message_id, {ATTACHMENT_COLUMNS} FROM attachments a
             JOIN messages m ON m.id = a.message_id WHERE m.conversation_id = ?1"
        ))?
        .query_map([conversation], |row| Ok((row.get(0)?, attachment_from(row, 1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for message in &mut messages {
        message.attachment = files.remove(&message.id);
    }
    quote_replies(conn, &mut messages)?;
    Ok(messages)
}

const ATTACHMENT_COLUMNS: &str =
    "a.kind, a.name, a.mime, a.size, a.cipher_size, a.key, a.digest, a.duration_ms, a.state";

fn attachment_from(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Attachment> {
    let blob = |index: usize| -> rusqlite::Result<[u8; 32]> {
        let bytes: Vec<u8> = row.get(index)?;
        bytes
            .as_slice()
            .try_into()
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Blob, Box::new(e)))
    };
    Ok(Attachment {
        kind: AttachmentKind::from_i64(row.get(at)?),
        name: row.get(at.saturating_add(1))?,
        mime: row.get(at.saturating_add(2))?,
        size: unsigned(row.get(at.saturating_add(3))?),
        cipher_size: unsigned(row.get(at.saturating_add(4))?),
        key: blob(at.saturating_add(5))?,
        digest: blob(at.saturating_add(6))?,
        duration_ms: row.get(at.saturating_add(7))?,
        state: AttachmentState::from_i64(row.get(at.saturating_add(8))?),
    })
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub fn insert_attachment(conn: &Connection, message: Id, a: &Attachment) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO attachments (message_id, kind, name, mime, size, cipher_size, key, digest, duration_ms, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            message,
            a.kind as i64,
            a.name,
            a.mime,
            signed(a.size),
            signed(a.cipher_size),
            a.key.as_slice(),
            a.digest.as_slice(),
            a.duration_ms,
            a.state as i64
        ],
    )
    .map(|_| ())
}

pub fn attachment_of(conn: &Connection, message: Id) -> rusqlite::Result<Option<Attachment>> {
    conn.query_row(
        &format!("SELECT {ATTACHMENT_COLUMNS} FROM attachments a WHERE a.message_id = ?1"),
        [message],
        |row| attachment_from(row, 0),
    )
    .optional()
}

pub fn set_attachment_state(conn: &Connection, message: Id, state: AttachmentState) -> rusqlite::Result<()> {
    conn.execute("UPDATE attachments SET state = ?2 WHERE message_id = ?1", params![message, state as i64]).map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub message: Id,
    pub cipher_size: u64,
    pub welcome: bool,
}

pub fn expected_blobs(conn: &Connection, digest: &[u8]) -> rusqlite::Result<Vec<Expected>> {
    conn.prepare(
        "SELECT a.message_id, a.cipher_size, m.sender_id IS NULL OR NOT c.blocked AND (CASE WHEN v.kind = 1
             THEN v.accepted AND NOT v.left AND EXISTS (SELECT 1 FROM group_members g
                  WHERE g.conversation_id = v.id AND g.contact_id = c.id)
             ELSE c.accepted END)
         FROM attachments a JOIN messages m ON m.id = a.message_id LEFT JOIN contacts c ON c.id = m.sender_id
              JOIN conversations v ON v.id = m.conversation_id
         WHERE a.digest = ?1 AND a.state = ?2",
    )?
    .query_map(params![digest, AttachmentState::Transferring as i64], |row| {
        Ok(Expected { message: row.get(0)?, cipher_size: unsigned(row.get(1)?), welcome: row.get(2)? })
    })?
    .collect()
}

pub fn referenced_digests(conn: &Connection) -> rusqlite::Result<std::collections::HashSet<[u8; 32]>> {
    let all: Vec<Vec<u8>> = conn
        .prepare("SELECT DISTINCT digest FROM attachments")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(all.iter().filter_map(|d| <[u8; 32]>::try_from(d.as_slice()).ok()).collect())
}

pub fn message(conn: &Connection, id: Id) -> rusqlite::Result<Option<Message>> {
    let Some(mut message) = conn
        .query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1"), [id], message_from)
        .optional()?
    else {
        return Ok(None);
    };
    message.attachment = attachment_of(conn, id)?;
    quote_replies(conn, std::slice::from_mut(&mut message))?;
    Ok(Some(message))
}

pub fn set_message_state(conn: &Connection, id: Id, state: MessageState) -> rusqlite::Result<bool> {
    Ok(conn.execute("UPDATE messages SET state = ?2 WHERE id = ?1", params![id, state as i64])? > 0)
}

pub fn start_expiry(conn: &Connection, id: Id, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE messages SET expires_at = ?2 + expire_secs * 1000
         WHERE id = ?1 AND expire_secs > 0 AND expires_at IS NULL",
        params![id, now],
    )
    .map(|_| ())
}

pub fn purge_expired(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM messages WHERE expires_at IS NOT NULL AND expires_at <= ?1", [now])
}

pub fn enqueue(
    conn: &Connection,
    message: Option<Id>,
    recipient: &OnionAddress,
    payload: &[u8],
    now: i64,
) -> rusqlite::Result<Id> {
    enqueue_kind(conn, OUTBOX_CONTENT, message, recipient, payload, now)
}

pub fn enqueue_transient(
    conn: &Connection,
    recipient: &OnionAddress,
    payload: &[u8],
    now: i64,
) -> rusqlite::Result<Id> {
    enqueue_kind(conn, OUTBOX_TRANSIENT, None, recipient, payload, now)
}

pub fn enqueue_blob(
    conn: &Connection,
    message: Id,
    recipient: &OnionAddress,
    digest: &[u8; 32],
    cipher_size: u64,
    now: i64,
) -> rusqlite::Result<Id> {
    let mut payload = digest.to_vec();
    payload.extend_from_slice(&cipher_size.to_be_bytes());
    enqueue_kind(conn, OUTBOX_BLOB, Some(message), recipient, &payload, now)
}

fn enqueue_kind(
    conn: &Connection,
    kind: i64,
    message: Option<Id>,
    recipient: &OnionAddress,
    payload: &[u8],
    now: i64,
) -> rusqlite::Result<Id> {
    conn.execute(
        "INSERT INTO outbox (kind, message_id, recipient, payload, next_try_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![kind, message, recipient.to_base32(), payload, now],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn due_recipients(conn: &Connection, now: i64) -> rusqlite::Result<Vec<OnionAddress>> {
    let names: Vec<String> = conn
        .prepare("SELECT recipient FROM outbox GROUP BY recipient HAVING min(next_try_at) <= ?1 ORDER BY min(id)")?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names.iter().filter_map(|n| OnionAddress::parse(n).ok()).collect())
}

pub fn next_outgoing(conn: &Connection, recipient: &OnionAddress) -> rusqlite::Result<Option<Outgoing>> {
    conn.query_row(
        "SELECT id, message_id, payload, kind FROM outbox WHERE recipient = ?1 ORDER BY id LIMIT 1",
        [recipient.to_base32()],
        |r| Ok(Outgoing { id: r.get(0)?, message: r.get(1)?, payload: r.get(2)?, kind: r.get(3)? }),
    )
    .optional()
}

pub fn dequeue(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM outbox WHERE id = ?1", [id]).map(|_| ())
}

pub fn postpone(conn: &Connection, recipient: &OnionAddress, next_try_at: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE outbox SET attempts = attempts + 1, next_try_at = ?2 WHERE recipient = ?1",
        params![recipient.to_base32(), next_try_at],
    )
    .map(|_| ())
}

pub fn attempts(conn: &Connection, recipient: &OnionAddress) -> rusqlite::Result<u32> {
    Ok(conn
        .query_row("SELECT max(attempts) FROM outbox WHERE recipient = ?1", [recipient.to_base32()], |r| {
            r.get::<_, Option<u32>>(0)
        })?
        .unwrap_or(0))
}

pub fn make_all_due(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE outbox SET next_try_at = ?1 WHERE next_try_at > ?1", [now]).map(|_| ())
}

pub fn next_due_at(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT min(next_try_at) FROM outbox", [], |r| r.get(0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub conversation: Id,
    pub title: String,
    pub contact: Option<Contact>,
    pub members: u32,
    pub left: bool,
    pub accepted: bool,
    pub last_body: Option<String>,
    pub last_outgoing: bool,
    pub last_at: i64,
    pub unread: u32,
    pub disappear_secs: u32,
    pub last_has_attachment: bool,
    pub muted: bool,
    pub has_picture: bool,
    pub last_notice: Option<Notice>,
    pub last_sender: Option<String>,
    pub last_voice: bool,
}

// ---- Chat ----
impl Chat {
    pub fn is_group(&self) -> bool {
        self.contact.is_none()
    }
}

const CHAT_TAIL: &str = "v.id, v.last_activity, v.disappear_secs,
    (SELECT body FROM messages m WHERE m.conversation_id = v.id ORDER BY m.sent_at DESC, m.id DESC LIMIT 1),
    (SELECT sender_id IS NULL FROM messages m WHERE m.conversation_id = v.id ORDER BY m.sent_at DESC, m.id DESC LIMIT 1),
    (SELECT count(*) FROM messages m WHERE m.conversation_id = v.id AND m.state = ?1),
    (SELECT kind FROM messages m WHERE m.conversation_id = v.id ORDER BY m.sent_at DESC, m.id DESC LIMIT 1),
    (SELECT (SELECT name FROM contacts c2 WHERE c2.id = m.sender_id) FROM messages m
     WHERE m.conversation_id = v.id ORDER BY m.sent_at DESC, m.id DESC LIMIT 1),
    (SELECT (SELECT kind FROM attachments a WHERE a.message_id = m.id) FROM messages m
     WHERE m.conversation_id = v.id ORDER BY m.sent_at DESC, m.id DESC LIMIT 1),
    v.muted, v.picture IS NOT NULL";

fn chat_from(row: &rusqlite::Row<'_>, at: usize, title: String, contact: Option<Contact>) -> rusqlite::Result<Chat> {
    let body: Option<Vec<u8>> = row.get(at.saturating_add(3))?;
    let kind = row.get::<_, Option<i64>>(at.saturating_add(6))?.unwrap_or(KIND_TEXT);
    let last_notice = if kind == KIND_NOTICE { body.as_deref().map(Notice::decode) } else { None };
    Ok(Chat {
        conversation: row.get(at)?,
        title,
        accepted: contact.as_ref().is_none_or(|c| c.accepted),
        contact,
        members: 0,
        left: false,
        last_at: row.get(at.saturating_add(1))?,
        disappear_secs: row.get(at.saturating_add(2))?,
        last_body: if last_notice.is_some() { None } else { body.map(|b| String::from_utf8_lossy(&b).into_owned()) },
        last_outgoing: row.get::<_, Option<bool>>(at.saturating_add(4))?.unwrap_or(false),
        unread: row.get(at.saturating_add(5))?,
        last_has_attachment: kind == KIND_FILE,
        last_notice,
        last_sender: row.get(at.saturating_add(7))?,
        last_voice: row.get::<_, Option<i64>>(at.saturating_add(8))? == Some(AttachmentKind::Voice as i64),
        muted: row.get(at.saturating_add(9))?,
        has_picture: row.get(at.saturating_add(10))?,
    })
}

pub fn chats(conn: &Connection) -> rusqlite::Result<Vec<Chat>> {
    let unread = [MessageState::Received as i64];
    let direct = format!(
        "SELECT {CONTACT_COLUMNS_C}, {CHAT_TAIL}
         FROM conversations v JOIN contacts c ON c.id = v.contact_id
         WHERE v.kind = 0 AND (c.accepted OR EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = v.id))",
    );
    let mut all: Vec<Chat> = conn
        .prepare(&direct)?
        .query_map(unread, |row| {
            let contact = contact_from(row)?;
            chat_from(row, CONTACT_COLUMN_COUNT, contact.name.clone(), Some(contact))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let groups = format!(
        "SELECT v.title, v.left, (SELECT count(*) FROM group_members g WHERE g.conversation_id = v.id), v.accepted,
         {CHAT_TAIL}
         FROM conversations v WHERE v.kind = 1"
    );
    let groups: Vec<Chat> = conn
        .prepare(&groups)?
        .query_map(unread, |row| {
            let mut chat = chat_from(row, 4, row.get(0)?, None)?;
            chat.left = row.get(1)?;
            chat.members = row.get(2)?;
            chat.accepted = row.get(3)?;
            Ok(chat)
        })?
        .collect::<rusqlite::Result<_>>()?;
    all.extend(groups);
    all.sort_by(|a, b| b.last_at.cmp(&a.last_at).then(b.conversation.cmp(&a.conversation)));
    Ok(all)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub conversation: Id,
    pub group_id: [u8; 16],
    pub title: String,
    pub revision: u64,
    pub left: bool,
    pub admin: Option<OnionAddress>,
    pub accepted: bool,
}

fn group_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Group> {
    let group_id: Vec<u8> = row.get(1)?;
    Ok(Group {
        conversation: row.get(0)?,
        group_id: group_id
            .as_slice()
            .try_into()
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Blob, Box::new(e)))?,
        title: row.get(2)?,
        revision: unsigned(row.get(3)?),
        left: row.get(4)?,
        admin: row.get::<_, Option<String>>(5)?.and_then(|a| OnionAddress::parse(&a).ok()),
        accepted: row.get(6)?,
    })
}

const GROUP_COLUMNS: &str = "id, group_id, title, revision, left, admin, accepted";

pub fn group_by_wire_id(conn: &Connection, group_id: &[u8]) -> rusqlite::Result<Option<Group>> {
    conn.query_row(
        &format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 AND group_id = ?1"),
        [group_id],
        group_from,
    )
    .optional()
}

pub fn all_groups(conn: &Connection) -> rusqlite::Result<Vec<Group>> {
    conn.prepare(&format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 ORDER BY id"))?
        .query_map([], group_from)?
        .collect()
}

pub fn group_of(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Group>> {
    conn.query_row(
        &format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 AND id = ?1"),
        [conversation],
        group_from,
    )
    .optional()
}

#[derive(Debug, Clone, Copy)]
pub struct GroupState<'a> {
    pub title: &'a str,
    pub revision: u64,
    pub admin: Option<&'a OnionAddress>,
}

pub fn insert_group(
    conn: &Connection,
    group_id: &[u8; 16],
    state: GroupState<'_>,
    accepted: bool,
    now: i64,
) -> rusqlite::Result<Id> {
    conn.execute(
        "INSERT INTO conversations (kind, group_id, title, revision, admin, accepted, last_activity)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            group_id.as_slice(),
            state.title,
            signed(state.revision),
            state.admin.map(OnionAddress::to_base32),
            accepted,
            now
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update_group(conn: &Connection, conversation: Id, state: GroupState<'_>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE conversations SET title = ?2, revision = ?3, admin = ?4 WHERE id = ?1 AND kind = 1",
        params![conversation, state.title, signed(state.revision), state.admin.map(OnionAddress::to_base32)],
    )
    .map(|_| ())
}

pub fn set_group_accepted(conn: &Connection, conversation: Id) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET accepted = 1 WHERE id = ?1 AND kind = 1", [conversation]).map(|_| ())
}

pub fn set_group_admin(conn: &Connection, conversation: Id, admin: Option<&OnionAddress>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE conversations SET admin = ?2 WHERE id = ?1 AND kind = 1",
        params![conversation, admin.map(OnionAddress::to_base32)],
    )
    .map(|_| ())
}

pub fn known_from_groups(conn: &Connection, contact: Id) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM group_members WHERE contact_id = ?1)
             OR EXISTS (SELECT 1 FROM messages m JOIN conversations v ON v.id = m.conversation_id
                        WHERE m.sender_id = ?1 AND v.kind = 1)",
        [contact],
        |r| r.get(0),
    )
}

pub fn follow_own_name(conn: &Connection, contact: Id, name: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET name = ?2 WHERE id = ?1 AND accepted = 0", params![contact, name]).map(|_| ())
}

pub fn set_group_left(conn: &Connection, conversation: Id, left: bool) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET left = ?2 WHERE id = ?1 AND kind = 1", params![conversation, left])
        .map(|_| ())
}

pub fn group_members(conn: &Connection, conversation: Id) -> rusqlite::Result<Vec<Contact>> {
    conn.prepare(&format!(
        "SELECT {CONTACT_COLUMNS_C} FROM group_members g JOIN contacts c ON c.id = g.contact_id
         WHERE g.conversation_id = ?1 ORDER BY c.name COLLATE NOCASE, c.id",
    ))?
    .query_map([conversation], contact_from)?
    .collect()
}

pub fn set_group_members(conn: &Connection, conversation: Id, members: &[Id]) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM group_members WHERE conversation_id = ?1", [conversation])?;
    for member in members {
        conn.execute(
            "INSERT OR IGNORE INTO group_members (conversation_id, contact_id) VALUES (?1, ?2)",
            params![conversation, member],
        )?;
    }
    Ok(())
}

pub fn remove_group_member(conn: &Connection, conversation: Id, contact: Id) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM group_members WHERE conversation_id = ?1 AND contact_id = ?2",
        params![conversation, contact],
    )
    .map(|_| ())
}

pub fn is_group_member(conn: &Connection, conversation: Id, contact: Id) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM group_members WHERE conversation_id = ?1 AND contact_id = ?2)",
        params![conversation, contact],
        |r| r.get(0),
    )
}

pub fn delete_group(conn: &Connection, conversation: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM conversations WHERE id = ?1 AND kind = 1", [conversation]).map(|_| ())
}

pub fn ensure_contact(conn: &Connection, address: &OnionAddress, name: &str, now: i64) -> rusqlite::Result<Id> {
    match contact_by_address(conn, address)? {
        Some(known) => Ok(known.id),
        None => insert_contact(conn, address, name, None, false, now),
    }
}

pub fn contact_by_device(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(
        &format!(
            "SELECT {CONTACT_COLUMNS_C} FROM contact_devices d JOIN contacts c ON c.id = d.contact_id WHERE d.address = ?1",
        ),
        [address.to_base32()],
        contact_from,
    )
    .optional()
}

pub fn contact_targets(conn: &Connection, contact: &Contact) -> rusqlite::Result<Vec<OnionAddress>> {
    let linked: Vec<String> = conn
        .prepare("SELECT address FROM contact_devices WHERE contact_id = ?1 ORDER BY address")?
        .query_map([contact.id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut all = vec![contact.address];
    all.extend(linked.iter().filter_map(|a| OnionAddress::parse(a).ok()));
    Ok(all)
}

pub fn devices_revision(conn: &Connection, contact: Id) -> rusqlite::Result<u64> {
    conn.query_row("SELECT devices_revision FROM contacts WHERE id = ?1", [contact], |r| r.get(0)).map(unsigned)
}

pub fn contact_device_list(conn: &Connection, contact: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT device_list FROM contacts WHERE id = ?1", [contact], |r| r.get(0))
}

pub fn set_contact_devices(
    conn: &Connection,
    contact: Id,
    revision: u64,
    list: &[u8],
    devices: &[OnionAddress],
) -> rusqlite::Result<()> {
    let before: Vec<String> = conn
        .prepare("SELECT address FROM contact_devices WHERE contact_id = ?1")?
        .query_map([contact], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let now: Vec<String> = devices.iter().map(OnionAddress::to_base32).collect();
    for gone in before.iter().filter(|b| !now.contains(b)) {
        conn.execute("DELETE FROM outbox WHERE recipient = ?1", [gone])?;
    }
    conn.execute("DELETE FROM contact_devices WHERE contact_id = ?1", [contact])?;
    for address in &now {
        conn.execute(
            "INSERT OR REPLACE INTO contact_devices (address, contact_id) VALUES (?1, ?2)",
            params![address, contact],
        )?;
    }
    conn.execute(
        "UPDATE contacts SET device_list = ?2, devices_revision = ?3 WHERE id = ?1",
        params![contact, list, signed(revision)],
    )
    .map(|_| ())
}

pub fn devices_sent(conn: &Connection, contact: Id) -> rusqlite::Result<u64> {
    conn.query_row("SELECT devices_sent FROM contacts WHERE id = ?1", [contact], |r| r.get(0)).map(unsigned)
}

pub fn set_devices_sent(conn: &Connection, contact: Id, revision: u64) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET devices_sent = ?2 WHERE id = ?1", params![contact, signed(revision)]).map(|_| ())
}

pub fn known_identity(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT identity_key FROM signal_identities WHERE address = ?1", [address.to_base32()], |r| r.get(0))
        .optional()
}

pub fn pin_identity_if_unknown(conn: &Connection, address: &OnionAddress, key: &[u8]) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO signal_identities (address, identity_key) VALUES (?1, ?2)",
        params![address.to_base32(), key],
    )
    .map(|_| ())
}

pub fn clear_messages(conn: &Connection, conversation: Id) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM messages WHERE conversation_id = ?1", [conversation])
}
