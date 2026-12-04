//! Contacts, chats, messages and the outbox, as rows.
//!
//! Plain functions over a connection, so the engine can combine several in one transaction.

use rusqlite::{Connection, OptionalExtension, params};

use crate::onion::OnionAddress;

/// A row id.
pub type Id = i64;

/// Someone this device knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    /// Row id.
    pub id: Id,
    /// Where they are reached.
    pub address: OnionAddress,
    /// What the user calls them.
    pub name: String,
    /// The identity key they were added with, if they were added by code.
    pub pinned_key: Option<Vec<u8>>,
    /// True if the user has compared safety numbers.
    pub verified: bool,
    /// True if their messages are dropped.
    pub blocked: bool,
    /// False while they are only a request the user hasn't answered.
    pub accepted: bool,
    /// True if the user allows calls with them. Only for a verified contact.
    pub calls: bool,
    /// True if they said they allow calls with this account.
    pub they_allow_calls: bool,
    /// True if the user lets them erase this device from afar.
    pub may_wipe: bool,
    /// True if they let this account erase their devices from afar.
    pub can_wipe: bool,
    /// True if they have a profile picture (see [`picture`]).
    pub has_picture: bool,
}

/// Where a message is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum MessageState {
    /// Written here, not yet on the other device.
    Queued = 0,
    /// Stored on the other device.
    Sent = 1,
    /// Read on the other device.
    Read = 2,
    /// Came from the other device, not yet read here.
    Received = 3,
    /// Came from the other device and has been read here.
    Seen = 4,
    /// Refused by the other device; it won't be sent again.
    Failed = 5,
    /// Left on Nostr relays for the other device to fetch; not yet confirmed there.
    Relayed = 6,
}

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

/// A message in a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Row id.
    pub id: Id,
    /// The chat it is in.
    pub conversation: Id,
    /// Its name on the wire.
    pub wire_id: [u8; 16],
    /// True if this device wrote it.
    pub outgoing: bool,
    /// The text.
    pub body: String,
    /// When it was written, in milliseconds since 1970.
    pub sent_at: i64,
    /// Where it is in its life.
    pub state: MessageState,
    /// When it disappears, if it does.
    pub expires_at: Option<i64>,
    /// The file it carries, if it carries one. `body` is then its caption.
    pub attachment: Option<Attachment>,
    /// For a received message, what its sender is called. In a group, that is who wrote it.
    pub sender_name: Option<String>,
    /// For a line about a change to the chat rather than a message, what changed. `body` is
    /// then empty, and `sender_name` is who changed it (`None` for this device).
    pub notice: Option<Notice>,
    /// The message this one answers, if it is a reply.
    pub reply: Option<Quoted>,
}

/// The message a reply answers, as it is here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quoted {
    /// Its row, or `None` if it isn't on this device (deleted, or never here).
    pub id: Option<Id>,
    /// Its text, or the file's name.
    pub body: String,
    /// Who wrote it: `None` for this device.
    pub sender_name: Option<String>,
}

/// The largest profile picture taken in.
pub const MAX_PICTURE_BYTES: usize = 64 * 1024;

/// True for what a profile picture may be: a JPEG or a PNG, small enough.
pub fn is_picture(image: &[u8]) -> bool {
    image.len() <= MAX_PICTURE_BYTES
        && (image.starts_with(&[0xff, 0xd8, 0xff]) || image.starts_with(b"\x89PNG\r\n\x1a\n"))
}

/// What a message is, as the `kind` column holds it.
const KIND_TEXT: i64 = 0;
const KIND_FILE: i64 = 1;
const KIND_NOTICE: i64 = 2;

/// A change to a chat that the chat shows as a line of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NoticeKind {
    /// The group was made; `text` is its name.
    Created = 0,
    /// The group was renamed; `text` is its new name.
    Renamed = 1,
    /// People were added; `text` is their names.
    Added = 2,
    /// People were removed; `text` is their names.
    Removed = 3,
    /// Someone left.
    Left = 4,
    /// This device was added back.
    AddedYou = 5,
    /// This device was removed.
    RemovedYou = 6,
    /// A call this side made; `text` is how many seconds it lasted, empty if unanswered.
    CallOutgoing = 7,
    /// A call this side answered; `text` is how many seconds it lasted.
    CallIncoming = 8,
    /// A call that rang here unanswered.
    CallMissed = 9,
    /// A call turned down here.
    CallDeclined = 10,
    /// The admin role passed on; `text` is the new admin's name, empty for this account.
    AdminChanged = 11,
}

/// A change to a chat, as shown in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// What changed.
    pub kind: NoticeKind,
    /// The name or names it concerns, if any.
    pub text: String,
}

impl Notice {
    /// Every kind, in the order of the one-character codes they are stored under.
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

/// What kind of file an attachment is, which decides how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum AttachmentKind {
    /// Any file: shown by name, to be saved.
    File = 0,
    /// A picture: shown in the chat.
    Image = 1,
    /// A voice message: played in the chat.
    Voice = 2,
}

impl AttachmentKind {
    /// The kind for a number from the wire or the database; anything unknown is a plain file.
    pub fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Image,
            2 => Self::Voice,
            _ => Self::File,
        }
    }
}

/// Whether an attachment's bytes are on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum AttachmentState {
    /// Not all here yet: being received, or waiting for the sender to come online.
    Transferring = 0,
    /// Here, and can be opened.
    Here = 1,
    /// Not here and not coming: refused, or its sender gave up.
    Unavailable = 2,
}

impl AttachmentState {
    fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Here,
            2 => Self::Unavailable,
            _ => Self::Transferring,
        }
    }
}

/// A file carried by a message.
#[derive(Clone, PartialEq, Eq)]
pub struct Attachment {
    /// How it is shown.
    pub kind: AttachmentKind,
    /// Its file name, without any path.
    pub name: String,
    /// Its media type.
    pub mime: String,
    /// The size of the file.
    pub size: u64,
    /// The size of its ciphertext.
    pub cipher_size: u64,
    /// The key it is encrypted with.
    pub key: [u8; 32],
    /// The SHA-256 of its ciphertext.
    pub digest: [u8; 32],
    /// For a voice message, how long it is.
    pub duration_ms: u32,
    /// Whether its bytes are on this device.
    pub state: AttachmentState,
}

impl std::fmt::Debug for Attachment {
    /// Without the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Attachment({:?}, {} bytes, {:?})", self.kind, self.size, self.state)
    }
}

/// An outbox item that is a message, receipt or timer change: encrypted and delivered.
pub const OUTBOX_CONTENT: i64 = 0;
/// An outbox item that is an attachment's ciphertext: uploaded as it is.
pub const OUTBOX_BLOB: i64 = 1;
/// An outbox item worth sending only now: cover traffic, or "back online". Never left on
/// relays, and dropped if it can't go within a few minutes.
pub const OUTBOX_TRANSIENT: i64 = 2;

/// Something waiting to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    /// Row id in the outbox.
    pub id: Id,
    /// The message it is, if it is one (receipts and timer changes aren't).
    pub message: Option<Id>,
    /// The content, not yet encrypted: encryption happens at the moment of sending. For a blob,
    /// its digest followed by its size.
    pub payload: Vec<u8>,
    /// [`OUTBOX_CONTENT`] or [`OUTBOX_BLOB`].
    pub kind: i64,
}

const CONTACT_COLUMNS: &str = "id, address, name, identity_key, verified, blocked, accepted, calls, they_allow_calls, may_wipe, can_wipe, picture IS NOT NULL";

/// How many columns [`CONTACT_COLUMNS`] has.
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

/// The contact at `address`, if there is one.
pub fn contact_by_address(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(
        &format!("SELECT {CONTACT_COLUMNS} FROM contacts WHERE address = ?1"),
        [address.to_base32()],
        contact_from,
    )
    .optional()
}

/// The contact with this id, if there is one.
pub fn contact(conn: &Connection, id: Id) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(&format!("SELECT {CONTACT_COLUMNS} FROM contacts WHERE id = ?1"), [id], contact_from).optional()
}

/// Every contact, by name.
pub fn contacts(conn: &Connection) -> rusqlite::Result<Vec<Contact>> {
    conn.prepare(&format!("SELECT {CONTACT_COLUMNS} FROM contacts ORDER BY name COLLATE NOCASE, id"))?
        .query_map([], contact_from)?
        .collect()
}

/// Adds a contact and their chat. Returns the contact's id.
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

/// Changes what a contact is called.
pub fn rename_contact(conn: &Connection, id: Id, name: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET name = ?2 WHERE id = ?1", params![id, name])?;
    conn.execute("UPDATE conversations SET title = ?2 WHERE contact_id = ?1", params![id, name])?;
    Ok(())
}

/// Sets one of a contact's yes/no columns. `column` is never user input.
fn set_contact_flag(conn: &Connection, id: Id, column: &'static str, value: bool) -> rusqlite::Result<()> {
    conn.execute(&format!("UPDATE contacts SET {column} = ?2 WHERE id = ?1"), params![id, value]).map(|_| ())
}

/// Allows calls with a contact, or stops allowing them.
pub fn set_calls(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "calls", allowed)
}

/// Records whether a contact said they allow calls.
pub fn set_they_allow_calls(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "they_allow_calls", allowed)
}

/// Lets a contact erase this device from afar, or stops.
pub fn set_may_wipe(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "may_wipe", allowed)
}

/// Records whether a contact lets this account erase their devices.
pub fn set_can_wipe(conn: &Connection, id: Id, allowed: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "can_wipe", allowed)
}

/// Blocks or unblocks a contact.
pub fn set_blocked(conn: &Connection, id: Id, blocked: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "blocked", blocked)
}

/// Accepts a contact request.
pub fn set_accepted(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "accepted", true)
}

/// Records that the user compared safety numbers, or takes that back.
pub fn set_verified(conn: &Connection, id: Id, verified: bool) -> rusqlite::Result<()> {
    set_contact_flag(conn, id, "verified", verified)
}

/// Removes a contact with their chat and messages.
pub fn delete_contact(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM contacts WHERE id = ?1", [id]).map(|_| ())
}

/// The chat with a contact.
pub fn conversation_of(conn: &Connection, contact: Id) -> rusqlite::Result<Id> {
    conn.query_row("SELECT id FROM conversations WHERE contact_id = ?1", [contact], |r| r.get(0))
}

/// The contact a chat is with, if it is a one-to-one chat.
pub fn contact_of(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Id>> {
    conn.query_row("SELECT contact_id FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

/// The disappearing-message timer of a chat, in seconds; 0 is off.
pub fn disappear_secs(conn: &Connection, conversation: Id) -> rusqlite::Result<u32> {
    conn.query_row("SELECT disappear_secs FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
}

/// Sets the disappearing-message timer of a chat.
pub fn set_disappear_secs(conn: &Connection, conversation: Id, secs: u32) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET disappear_secs = ?2 WHERE id = ?1", params![conversation, secs]).map(|_| ())
}

/// A message about to be stored.
#[derive(Debug)]
pub struct NewMessage<'a> {
    /// The chat.
    pub conversation: Id,
    /// Its name on the wire.
    pub wire_id: &'a [u8; 16],
    /// Who wrote it, or `None` for this device.
    pub sender: Option<Id>,
    /// The text.
    pub body: &'a str,
    /// When it was written.
    pub sent_at: i64,
    /// When it arrived, for incoming messages.
    pub received_at: Option<i64>,
    /// Where it starts its life.
    pub state: MessageState,
    /// Seconds after reading that it disappears; 0 for never.
    pub expire_secs: u32,
    /// True if the message carries a file (stored separately, with [`insert_attachment`]).
    pub has_attachment: bool,
}

/// Stores a message. Returns `None`, storing nothing, if one with the same wire id is already
/// there: the same message arriving twice is one message.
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

/// Stores a line about a change to a chat, already read. `sender` is who made the change, or
/// `None` for this device.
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
        // Filled in by `quote_replies`.
        reply: None,
    })
}

const MESSAGE_COLUMNS: &str = "id, conversation_id, wire_id, sender_id, body, sent_at, state, expires_at, \
     (SELECT name FROM contacts WHERE contacts.id = messages.sender_id), kind";

/// Fills in what each reply answers.
fn quote_replies(conn: &Connection, messages: &mut [Message]) -> rusqlite::Result<()> {
    let mut find = conn.prepare(
        "SELECT r.id, r.body, r.kind, (SELECT name FROM contacts WHERE contacts.id = r.sender_id), r.sender_id IS NULL,
                (SELECT name FROM attachments WHERE attachments.message_id = r.id)
         FROM messages m JOIN messages r ON r.wire_id = m.reply_to AND r.conversation_id = m.conversation_id
         WHERE m.id = ?1",
    )?;
    let mut has_reply = conn.prepare("SELECT reply_to IS NOT NULL FROM messages WHERE id = ?1")?;
    for message in messages {
        if !has_reply.query_row([message.id], |r| r.get::<_, bool>(0))? {
            continue;
        }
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
        message.reply = Some(found.unwrap_or(Quoted { id: None, body: String::new(), sender_name: None }));
    }
    Ok(())
}

/// Marks a message as a reply to the one named `wire_id`.
pub fn set_reply_to(conn: &Connection, message: Id, wire_id: &[u8; 16]) -> rusqlite::Result<()> {
    conn.execute("UPDATE messages SET reply_to = ?2 WHERE id = ?1", params![message, wire_id.as_slice()]).map(|_| ())
}

/// The messages of a chat whose text, or file name, holds `query`, ignoring case; newest first.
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

/// A message by its id on the wire.
pub fn message_by_wire_id(conn: &Connection, wire_id: &[u8]) -> rusqlite::Result<Option<Message>> {
    let id: Option<Id> =
        conn.query_row("SELECT id FROM messages WHERE wire_id = ?1", [wire_id], |r| r.get(0)).optional()?;
    match id {
        Some(id) => message(conn, id),
        None => Ok(None),
    }
}

/// Who wrote a message: `None` for this account.
pub fn message_sender(conn: &Connection, id: Id) -> rusqlite::Result<Option<Id>> {
    conn.query_row("SELECT sender_id FROM messages WHERE id = ?1", [id], |r| r.get(0))
}

/// Deletes one message, and its file's record.
pub fn delete_message(conn: &Connection, id: Id) -> rusqlite::Result<bool> {
    Ok(conn.execute("DELETE FROM messages WHERE id = ?1", [id])? > 0)
}

/// Mutes a chat's notifications, or stops.
pub fn set_muted(conn: &Connection, conversation: Id, muted: bool) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET muted = ?2 WHERE id = ?1", params![conversation, muted]).map(|_| ())
}

/// True if a chat is muted.
pub fn is_muted(conn: &Connection, conversation: Id) -> rusqlite::Result<bool> {
    conn.query_row("SELECT muted FROM conversations WHERE id = ?1", [conversation], |r| r.get(0))
        .optional()
        .map(|m| m.unwrap_or(false))
}

/// Sets a group's picture; `None` takes it away.
pub fn set_group_picture(conn: &Connection, conversation: Id, image: Option<&[u8]>) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET picture = ?2 WHERE id = ?1 AND kind = 1", params![conversation, image])
        .map(|_| ())
}

/// A group's picture.
pub fn group_picture(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT picture FROM conversations WHERE id = ?1 AND kind = 1", [conversation], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

/// Sets a contact's profile picture; `None` takes it away.
pub fn set_picture(conn: &Connection, contact: Id, image: Option<&[u8]>) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET picture = ?2 WHERE id = ?1", params![contact, image]).map(|_| ())
}

/// A contact's profile picture.
pub fn picture(conn: &Connection, contact: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT picture FROM contacts WHERE id = ?1", [contact], |r| r.get(0))
        .optional()
        .map(Option::flatten)
}

/// The messages of a chat, oldest first.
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

/// A size as SQLite holds it. Sizes here are far below the limit of a signed 64-bit number.
fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A size read back from SQLite.
fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// Stores the file a message carries.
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

/// The file a message carries, if it carries one.
pub fn attachment_of(conn: &Connection, message: Id) -> rusqlite::Result<Option<Attachment>> {
    conn.query_row(
        &format!("SELECT {ATTACHMENT_COLUMNS} FROM attachments a WHERE a.message_id = ?1"),
        [message],
        |row| attachment_from(row, 0),
    )
    .optional()
}

/// Says whether a message's file is on this device.
pub fn set_attachment_state(conn: &Connection, message: Id, state: AttachmentState) -> rusqlite::Result<()> {
    conn.execute("UPDATE attachments SET state = ?2 WHERE message_id = ?1", params![message, state as i64]).map(|_| ())
}

/// A received message's file that hasn't arrived yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// The message it belongs to.
    pub message: Id,
    /// How large its ciphertext must be.
    pub cipher_size: u64,
    /// True if its sender may send files here: an accepted contact, or a member of the group
    /// the message is in, and not blocked.
    pub welcome: bool,
}

/// The messages still waiting for the ciphertext named `digest`: received ones, and copies of
/// ones this account sent from another of its devices.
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

/// The names of every ciphertext a message still refers to.
pub fn referenced_digests(conn: &Connection) -> rusqlite::Result<std::collections::HashSet<[u8; 32]>> {
    let all: Vec<Vec<u8>> = conn
        .prepare("SELECT DISTINCT digest FROM attachments")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(all.iter().filter_map(|d| <[u8; 32]>::try_from(d.as_slice()).ok()).collect())
}

/// One message.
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

/// Moves a message to `state`. Returns false if there is no such message.
pub fn set_message_state(conn: &Connection, id: Id, state: MessageState) -> rusqlite::Result<bool> {
    Ok(conn.execute("UPDATE messages SET state = ?2 WHERE id = ?1", params![id, state as i64])? > 0)
}

/// Starts the clock on a message that disappears: from `now`, it has its timer left to live.
/// Does nothing to messages without a timer or whose clock is already running.
pub fn start_expiry(conn: &Connection, id: Id, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE messages SET expires_at = ?2 + expire_secs * 1000
         WHERE id = ?1 AND expire_secs > 0 AND expires_at IS NULL",
        params![id, now],
    )
    .map(|_| ())
}

/// Deletes every message whose time has come. Returns how many.
pub fn purge_expired(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM messages WHERE expires_at IS NOT NULL AND expires_at <= ?1", [now])
}

/// Puts something in the outbox for `recipient`, due at once.
pub fn enqueue(
    conn: &Connection,
    message: Option<Id>,
    recipient: &OnionAddress,
    payload: &[u8],
    now: i64,
) -> rusqlite::Result<Id> {
    enqueue_kind(conn, OUTBOX_CONTENT, message, recipient, payload, now)
}

/// Puts something in the outbox that is worth sending only now (see [`OUTBOX_TRANSIENT`]).
pub fn enqueue_transient(
    conn: &Connection,
    recipient: &OnionAddress,
    payload: &[u8],
    now: i64,
) -> rusqlite::Result<Id> {
    enqueue_kind(conn, OUTBOX_TRANSIENT, None, recipient, payload, now)
}

/// Puts an attachment's ciphertext in the outbox for `recipient`, behind the message it
/// belongs to.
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

/// The recipients with something due at `now`.
pub fn due_recipients(conn: &Connection, now: i64) -> rusqlite::Result<Vec<OnionAddress>> {
    let names: Vec<String> = conn
        .prepare("SELECT recipient FROM outbox GROUP BY recipient HAVING min(next_try_at) <= ?1 ORDER BY min(id)")?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names.iter().filter_map(|n| OnionAddress::parse(n).ok()).collect())
}

/// The oldest thing waiting for `recipient`.
pub fn next_outgoing(conn: &Connection, recipient: &OnionAddress) -> rusqlite::Result<Option<Outgoing>> {
    conn.query_row(
        "SELECT id, message_id, payload, kind FROM outbox WHERE recipient = ?1 ORDER BY id LIMIT 1",
        [recipient.to_base32()],
        |r| Ok(Outgoing { id: r.get(0)?, message: r.get(1)?, payload: r.get(2)?, kind: r.get(3)? }),
    )
    .optional()
}

/// Takes something out of the outbox: it was delivered, or never will be.
pub fn dequeue(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM outbox WHERE id = ?1", [id]).map(|_| ())
}

/// Puts off everything for `recipient` until `next_try_at`, counting the failed attempt.
/// Returns how many attempts the oldest item has now had.
pub fn postpone(conn: &Connection, recipient: &OnionAddress, next_try_at: i64) -> rusqlite::Result<u32> {
    let name = recipient.to_base32();
    conn.execute(
        "UPDATE outbox SET attempts = attempts + 1, next_try_at = ?2 WHERE recipient = ?1",
        params![name, next_try_at],
    )?;
    Ok(conn.query_row("SELECT max(attempts) FROM outbox WHERE recipient = ?1", [name], |r| r.get(0)).unwrap_or(0))
}

/// How many attempts the oldest item for `recipient` has had.
pub fn attempts(conn: &Connection, recipient: &OnionAddress) -> rusqlite::Result<u32> {
    Ok(conn
        .query_row("SELECT max(attempts) FROM outbox WHERE recipient = ?1", [recipient.to_base32()], |r| {
            r.get::<_, Option<u32>>(0)
        })?
        .unwrap_or(0))
}

/// Makes everything in the outbox due now.
pub fn make_all_due(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE outbox SET next_try_at = ?1 WHERE next_try_at > ?1", [now]).map(|_| ())
}

/// When the next thing in the outbox falls due, if anything is waiting.
pub fn next_due_at(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT min(next_try_at) FROM outbox", [], |r| r.get(0))
}

/// A chat as the chat list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    /// The chat.
    pub conversation: Id,
    /// What it is called: the contact's name, or the group's.
    pub title: String,
    /// Who it is with, for a one-to-one chat; `None` for a group.
    pub contact: Option<Contact>,
    /// For a group, how many others are in it.
    pub members: u32,
    /// For a group, true once this device has left it.
    pub left: bool,
    /// False while the chat is a request the user hasn't answered: someone new writing, or a
    /// group someone new added this device to.
    pub accepted: bool,
    /// The newest message's text, if there is a message.
    pub last_body: Option<String>,
    /// True if the newest message was written on this device.
    pub last_outgoing: bool,
    /// When the chat last had activity, in milliseconds since 1970.
    pub last_at: i64,
    /// How many received messages haven't been read.
    pub unread: u32,
    /// The disappearing-message timer in seconds; 0 is off.
    pub disappear_secs: u32,
    /// True if the newest message carries a file; `last_body` is then its caption.
    pub last_has_attachment: bool,
    /// True if its notifications are muted.
    pub muted: bool,
    /// For a group, true if it has a picture (see [`group_picture`]).
    pub has_picture: bool,
    /// If the newest message is a line about a change, what changed; `last_body` is then `None`.
    pub last_notice: Option<Notice>,
    /// Who wrote the newest message, if someone else did.
    pub last_sender: Option<String>,
    /// True if the newest message is a voice message.
    pub last_voice: bool,
}

impl Chat {
    /// True if this is a group.
    pub fn is_group(&self) -> bool {
        self.contact.is_none()
    }
}

/// What every chat row reads about its newest message and unread count, after its own columns.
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

/// Fills a chat from the [`CHAT_TAIL`] columns, which start at column `at`.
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

/// Every chat, most recently active first. One-to-one chats with people who are only known
/// through a group, and have never written directly, are left out.
pub fn chats(conn: &Connection) -> rusqlite::Result<Vec<Chat>> {
    let unread = [MessageState::Received as i64];
    let direct = format!(
        "SELECT {columns}, {CHAT_TAIL}
         FROM conversations v JOIN contacts c ON c.id = v.contact_id
         WHERE v.kind = 0 AND (c.accepted OR EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = v.id))",
        columns = CONTACT_COLUMNS.split(", ").map(|c| format!("c.{c}")).collect::<Vec<_>>().join(", ")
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

/// A group, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Its chat.
    pub conversation: Id,
    /// Its name on the wire.
    pub group_id: [u8; 16],
    /// What it is called.
    pub title: String,
    /// The revision of its name and membership this device has.
    pub revision: u64,
    /// True once this device has left it or been left out of it.
    pub left: bool,
    /// The member who may remove others; `None` if nobody may.
    pub admin: Option<OnionAddress>,
    /// False while the group is a request: someone new added this device to it.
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

/// The group named `group_id` on the wire, if this device knows it.
pub fn group_by_wire_id(conn: &Connection, group_id: &[u8]) -> rusqlite::Result<Option<Group>> {
    conn.query_row(
        &format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 AND group_id = ?1"),
        [group_id],
        group_from,
    )
    .optional()
}

/// Every group, oldest first.
pub fn all_groups(conn: &Connection) -> rusqlite::Result<Vec<Group>> {
    conn.prepare(&format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 ORDER BY id"))?
        .query_map([], group_from)?
        .collect()
}

/// The group a chat is, if it is one.
pub fn group_of(conn: &Connection, conversation: Id) -> rusqlite::Result<Option<Group>> {
    conn.query_row(
        &format!("SELECT {GROUP_COLUMNS} FROM conversations WHERE kind = 1 AND id = ?1"),
        [conversation],
        group_from,
    )
    .optional()
}

/// The state of a group as it is written.
#[derive(Debug, Clone, Copy)]
pub struct GroupState<'a> {
    /// What it is called.
    pub title: &'a str,
    /// The revision this is.
    pub revision: u64,
    /// The member who may remove others.
    pub admin: Option<&'a OnionAddress>,
}

/// Makes a group's chat. Returns its id.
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

/// Sets a group's name, revision and admin.
pub fn update_group(conn: &Connection, conversation: Id, state: GroupState<'_>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE conversations SET title = ?2, revision = ?3, admin = ?4 WHERE id = ?1 AND kind = 1",
        params![conversation, state.title, signed(state.revision), state.admin.map(OnionAddress::to_base32)],
    )
    .map(|_| ())
}

/// Records that the user has taken a group up.
pub fn set_group_accepted(conn: &Connection, conversation: Id) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET accepted = 1 WHERE id = ?1 AND kind = 1", [conversation]).map(|_| ())
}

/// Sets who may remove members, without a new revision: what every member works out by itself
/// when the admin leaves.
pub fn set_group_admin(conn: &Connection, conversation: Id, admin: Option<&OnionAddress>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE conversations SET admin = ?2 WHERE id = ?1 AND kind = 1",
        params![conversation, admin.map(OnionAddress::to_base32)],
    )
    .map(|_| ())
}

/// True if a contact is in any group, or has written in one: deleting them would leave their
/// group messages looking like this device's own.
pub fn known_from_groups(conn: &Connection, contact: Id) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM group_members WHERE contact_id = ?1)
             OR EXISTS (SELECT 1 FROM messages m JOIN conversations v ON v.id = m.conversation_id
                        WHERE m.sender_id = ?1 AND v.kind = 1)",
        [contact],
        |r| r.get(0),
    )
}

/// Renames a contact who isn't accepted to what they call themselves: until the user takes
/// them up, the only name there is for them is their own.
pub fn follow_own_name(conn: &Connection, contact: Id, name: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET name = ?2 WHERE id = ?1 AND accepted = 0", params![contact, name]).map(|_| ())
}

/// Records whether this device is out of a group.
pub fn set_group_left(conn: &Connection, conversation: Id, left: bool) -> rusqlite::Result<()> {
    conn.execute("UPDATE conversations SET left = ?2 WHERE id = ?1 AND kind = 1", params![conversation, left])
        .map(|_| ())
}

/// The other members of a group, by name.
pub fn group_members(conn: &Connection, conversation: Id) -> rusqlite::Result<Vec<Contact>> {
    conn.prepare(&format!(
        "SELECT {columns} FROM group_members g JOIN contacts c ON c.id = g.contact_id
         WHERE g.conversation_id = ?1 ORDER BY c.name COLLATE NOCASE, c.id",
        columns = CONTACT_COLUMNS.split(", ").map(|c| format!("c.{c}")).collect::<Vec<_>>().join(", ")
    ))?
    .query_map([conversation], contact_from)?
    .collect()
}

/// Replaces a group's membership.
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

/// Takes one member out of a group.
pub fn remove_group_member(conn: &Connection, conversation: Id, contact: Id) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM group_members WHERE conversation_id = ?1 AND contact_id = ?2",
        params![conversation, contact],
    )
    .map(|_| ())
}

/// True if `contact` is in the group.
pub fn is_group_member(conn: &Connection, conversation: Id, contact: Id) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM group_members WHERE conversation_id = ?1 AND contact_id = ?2)",
        params![conversation, contact],
        |r| r.get(0),
    )
}

/// Deletes a group's chat, with its messages and membership.
pub fn delete_group(conn: &Connection, conversation: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM conversations WHERE id = ?1 AND kind = 1", [conversation]).map(|_| ())
}

/// The contact at `address`, made if it isn't there: someone met through a group. They are not
/// accepted, so they stay out of the chat list until they write directly, and then show up as a
/// request like anyone new.
pub fn ensure_contact(conn: &Connection, address: &OnionAddress, name: &str, now: i64) -> rusqlite::Result<Id> {
    match contact_by_address(conn, address)? {
        Some(known) => Ok(known.id),
        None => insert_contact(conn, address, name, None, false, now),
    }
}

/// The contact one of whose linked devices is at `address`.
pub fn contact_by_device(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Contact>> {
    conn.query_row(
        &format!(
            "SELECT {columns} FROM contact_devices d JOIN contacts c ON c.id = d.contact_id WHERE d.address = ?1",
            columns = CONTACT_COLUMNS.split(", ").map(|c| format!("c.{c}")).collect::<Vec<_>>().join(", ")
        ),
        [address.to_base32()],
        contact_from,
    )
    .optional()
}

/// Every device a contact is reached at: their account address first, then their linked
/// devices.
pub fn contact_targets(conn: &Connection, contact: &Contact) -> rusqlite::Result<Vec<OnionAddress>> {
    let linked: Vec<String> = conn
        .prepare("SELECT address FROM contact_devices WHERE contact_id = ?1 ORDER BY address")?
        .query_map([contact.id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut all = vec![contact.address];
    all.extend(linked.iter().filter_map(|a| OnionAddress::parse(a).ok()));
    Ok(all)
}

/// The revision of a contact's device list this device has, 0 for none.
pub fn devices_revision(conn: &Connection, contact: Id) -> rusqlite::Result<u64> {
    conn.query_row("SELECT devices_revision FROM contacts WHERE id = ?1", [contact], |r| r.get(0)).map(unsigned)
}

/// A contact's signed device list as received, if they have sent one.
pub fn contact_device_list(conn: &Connection, contact: Id) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT device_list FROM contacts WHERE id = ?1", [contact], |r| r.get(0))
}

/// Replaces a contact's linked devices with a newer list. Anything waiting for a device no
/// longer on it is dropped.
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

/// The revision of this account's own device list a contact has been sent.
pub fn devices_sent(conn: &Connection, contact: Id) -> rusqlite::Result<u64> {
    conn.query_row("SELECT devices_sent FROM contacts WHERE id = ?1", [contact], |r| r.get(0)).map(unsigned)
}

/// Records that a contact has been sent this revision of this account's device list.
pub fn set_devices_sent(conn: &Connection, contact: Id, revision: u64) -> rusqlite::Result<()> {
    conn.execute("UPDATE contacts SET devices_sent = ?2 WHERE id = ?1", params![contact, signed(revision)]).map(|_| ())
}

/// The identity key this device holds for an address, from a session or a contact code.
pub fn known_identity(conn: &Connection, address: &OnionAddress) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT identity_key FROM signal_identities WHERE address = ?1", [address.to_base32()], |r| r.get(0))
        .optional()
}

/// Records the identity key for an address, unless one is already known: a key learnt here
/// never replaces one learnt first-hand.
pub fn pin_identity_if_unknown(conn: &Connection, address: &OnionAddress, key: &[u8]) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO signal_identities (address, identity_key) VALUES (?1, ?2)",
        params![address.to_base32(), key],
    )
    .map(|_| ())
}

/// Deletes every message of a chat, keeping the chat and the contact.
pub fn clear_messages(conn: &Connection, conversation: Id) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM messages WHERE conversation_id = ?1", [conversation])
}
