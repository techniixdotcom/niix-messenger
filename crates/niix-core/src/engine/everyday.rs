//! Replies, deleting, searching, muting, profile pictures and handing on a group.
//!
//! A reply carries only the id of the message it answers; each side shows what it has under
//! that id, or that the message isn't there. Deleting for everyone sends the message's id to
//! everyone it went to, and to this account's other devices; it is honoured only from whoever
//! wrote the message. A profile picture is a small square image sent to every accepted contact,
//! and to this account's other devices, when it changes and when someone new is accepted.

use prost::Message as _;
use rusqlite::{Connection, OptionalExtension};

use super::{Contact, Content, Engine, EngineError, Event, Id, content, now_millis, proto, recipients, store, to_own};
use crate::store::{MessageState, NoticeKind};
use crate::transport::Transport;

const SETTING_PICTURE: &str = "profile.picture";

/// This account's own picture.
pub(super) fn own_picture(conn: &Connection) -> Option<Vec<u8>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [SETTING_PICTURE], |r| r.get::<_, Vec<u8>>(0))
        .optional()
        .ok()
        .flatten()
        .filter(|p| !p.is_empty())
}

fn set_own_picture(conn: &Connection, image: Option<&[u8]>) -> Result<(), EngineError> {
    match image {
        Some(image) => super::put_setting(conn, SETTING_PICTURE, image),
        None => {
            conn.execute("DELETE FROM settings WHERE key = ?1", [SETTING_PICTURE])?;
            Ok(())
        }
    }
}

/// Sends this account's picture, if it has one, to a contact's devices.
pub(super) fn share_picture(conn: &Connection, contact: &Contact, now: i64) -> Result<(), EngineError> {
    let Some(image) = own_picture(conn) else { return Ok(()) };
    let payload = Content::of(content::Kind::Picture(proto::Picture { image })).encode_to_vec();
    for target in store::contact_targets(conn, contact)? {
        store::enqueue(conn, None, &target, &payload, now)?;
    }
    Ok(())
}

/// Takes in a contact's picture.
pub(super) fn take_picture(
    conn: &Connection,
    contact: Option<&Contact>,
    picture: &proto::Picture,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(contact) = contact.filter(|c| c.accepted && !c.blocked) else { return Ok(()) };
    if picture.image.is_empty() {
        store::set_picture(conn, contact.id, None)?;
    } else if store::is_picture(&picture.image) {
        store::set_picture(conn, contact.id, Some(&picture.image))?;
    } else {
        return Ok(());
    }
    events.push(Event::ContactsChanged);
    Ok(())
}

/// This account's picture, from another of its devices.
pub(super) fn take_own_picture(
    conn: &Connection,
    picture: &proto::Picture,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    if picture.image.is_empty() {
        set_own_picture(conn, None)?;
    } else if store::is_picture(&picture.image) {
        set_own_picture(conn, Some(&picture.image))?;
    } else {
        return Ok(());
    }
    events.push(Event::ContactsChanged);
    Ok(())
}

/// Takes in a group's picture from one of its members, or from another device of this account.
pub(super) fn take_group_picture(
    conn: &Connection,
    own: bool,
    contact: Option<&Contact>,
    picture: &proto::GroupPicture,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(group) = store::group_by_wire_id(conn, &picture.group_id)? else { return Ok(()) };
    let member = match contact {
        _ if own => true,
        Some(contact) => !contact.blocked && store::is_group_member(conn, group.conversation, contact.id)?,
        None => false,
    };
    if !member || group.left {
        return Ok(());
    }
    if picture.image.is_empty() {
        store::set_group_picture(conn, group.conversation, None)?;
    } else if store::is_picture(&picture.image) {
        store::set_group_picture(conn, group.conversation, Some(&picture.image))?;
    } else {
        return Ok(());
    }
    events.push(Event::GroupChanged { conversation: group.conversation });
    Ok(())
}

/// Deletes the message named in `delete`, if `writer` wrote it: a contact's id, or `None` for
/// this account.
pub(super) fn take_delete(
    conn: &Connection,
    writer: Option<Id>,
    delete: &proto::Delete,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(message) = store::message_by_wire_id(conn, &delete.id)? else { return Ok(()) };
    if message.notice.is_some() || store::message_sender(conn, message.id)? != writer {
        return Ok(());
    }
    store::delete_message(conn, message.id)?;
    events.push(Event::MessageDeleted { conversation: message.conversation });
    Ok(())
}

impl<T: Transport> Engine<T> {
    /// Sends a text that answers the message `reply_to` in the same chat.
    pub fn send_reply(&self, conversation: Id, body: &str, reply_to: Id) -> Result<Id, EngineError> {
        let wire = self.with(|s| {
            let found = store::message(s.db.connection(), reply_to)?.ok_or(EngineError::NotFound)?;
            if found.conversation != conversation || found.notice.is_some() {
                return Err(EngineError::Invalid("not in this chat"));
            }
            Ok::<_, EngineError>(found.wire_id)
        })?;
        self.send_text_answering(conversation, body, Some(wire))
    }

    /// Deletes a message from this device only.
    pub fn delete_message(&self, message: Id) -> Result<(), EngineError> {
        let conversation = self.with(|s| {
            let conn = s.db.connection();
            let found = store::message(conn, message)?.ok_or(EngineError::NotFound)?;
            store::delete_message(conn, message)?;
            Ok::<_, EngineError>(found.conversation)
        })?;
        self.collect_garbage();
        self.emit(Event::MessageDeleted { conversation });
        Ok(())
    }

    /// Deletes a message this account wrote, here and for everyone it went to. Their devices
    /// delete it when the request reaches them.
    pub fn delete_for_everyone(&self, message: Id) -> Result<(), EngineError> {
        let conversation = self.with(|s| {
            super::sendable(&s.me)?;
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let found = store::message(&tx, message)?.ok_or(EngineError::NotFound)?;
            if !found.outgoing || found.notice.is_some() {
                return Err(EngineError::Invalid("only your own messages"));
            }
            let (targets, group) = recipients(&tx, &s.me, found.conversation)?;
            let payload =
                Content::of(content::Kind::Delete(proto::Delete { id: found.wire_id.to_vec() })).encode_to_vec();
            let _ = group;
            for target in &targets {
                super::deliver_to(&tx, &s.me, target, None, &payload, now)?;
            }
            to_own(&tx, &s.me, &payload, now)?;
            // Not sent yet: nothing more to send.
            tx.execute("DELETE FROM outbox WHERE message_id = ?1", [message])?;
            store::delete_message(&tx, message)?;
            tx.commit()?;
            Ok::<_, EngineError>(found.conversation)
        })?;
        self.collect_garbage();
        self.inner.wake.notify_one();
        self.emit(Event::MessageDeleted { conversation });
        Ok(())
    }

    /// Sends a failed text again, as a new message, and removes the failed one.
    pub fn send_again(&self, message: Id) -> Result<Id, EngineError> {
        let found = self.with(|s| store::message(s.db.connection(), message))?.ok_or(EngineError::NotFound)?;
        if !found.outgoing || found.state != MessageState::Failed || found.notice.is_some() {
            return Err(EngineError::Invalid("not a failed message"));
        }
        if found.attachment.is_some() {
            return Err(EngineError::Invalid("send the file again"));
        }
        let reply = found.reply.as_ref().and_then(|q| q.id);
        let sent = match reply {
            Some(to) => self.send_reply(found.conversation, &found.body, to)?,
            None => self.send_text(found.conversation, &found.body)?,
        };
        self.with(|s| store::delete_message(s.db.connection(), message))?;
        self.emit(Event::MessageDeleted { conversation: found.conversation });
        Ok(sent)
    }

    /// The messages of a chat that hold `query`, newest first.
    pub fn search(&self, conversation: Id, query: &str) -> Result<Vec<Id>, EngineError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        self.with(|s| Ok(store::search(s.db.connection(), conversation, query)?))
    }

    /// Mutes a chat's notifications, or stops.
    pub fn set_muted(&self, conversation: Id, muted: bool) -> Result<(), EngineError> {
        self.with(|s| store::set_muted(s.db.connection(), conversation, muted))?;
        self.emit(Event::ContactsChanged);
        Ok(())
    }

    /// True if a chat is muted.
    pub fn is_muted(&self, conversation: Id) -> bool {
        self.with(|s| store::is_muted(s.db.connection(), conversation)).unwrap_or(false)
    }

    /// Sets this account's profile picture, a small square JPEG or PNG; `None` takes it away.
    /// Every accepted contact, and this account's other devices, are sent it.
    pub fn set_picture(&self, image: Option<&[u8]>) -> Result<(), EngineError> {
        if image.is_some_and(|i| !store::is_picture(i)) {
            return Err(EngineError::Invalid("not a picture"));
        }
        self.with(|s| {
            super::sendable(&s.me)?;
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            set_own_picture(&tx, image)?;
            let payload =
                Content::of(content::Kind::Picture(proto::Picture { image: image.unwrap_or_default().to_vec() }))
                    .encode_to_vec();
            for contact in store::contacts(&tx)?.iter().filter(|c| c.accepted && !c.blocked) {
                for target in store::contact_targets(&tx, contact)? {
                    store::enqueue(&tx, None, &target, &payload, now)?;
                }
            }
            to_own(&tx, &s.me, &payload, now)?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.inner.wake.notify_one();
        self.emit(Event::ContactsChanged);
        Ok(())
    }

    /// This account's profile picture.
    pub fn picture(&self) -> Option<Vec<u8>> {
        self.with(|s| own_picture(s.db.connection()))
    }

    /// A contact's profile picture.
    pub fn contact_picture(&self, contact: Id) -> Option<Vec<u8>> {
        self.with(|s| store::picture(s.db.connection(), contact)).ok().flatten()
    }

    /// Sets a group's picture, a small square JPEG or PNG; `None` takes it away. Anyone in the
    /// group may, as anyone may rename it.
    pub fn set_group_picture(&self, conversation: Id, image: Option<&[u8]>) -> Result<(), EngineError> {
        if image.is_some_and(|i| !store::is_picture(i)) {
            return Err(EngineError::Invalid("not a picture"));
        }
        self.with(|s| {
            super::sendable(&s.me)?;
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            if group.left {
                return Err(EngineError::Invalid("not in this group"));
            }
            store::set_group_picture(&tx, conversation, image)?;
            let payload = Content::of(content::Kind::GroupPicture(proto::GroupPicture {
                group_id: group.group_id.to_vec(),
                image: image.unwrap_or_default().to_vec(),
            }))
            .encode_to_vec();
            let (targets, _) = recipients(&tx, &s.me, conversation)?;
            for target in &targets {
                super::deliver_to(&tx, &s.me, target, None, &payload, now)?;
            }
            to_own(&tx, &s.me, &payload, now)?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.inner.wake.notify_one();
        self.emit(Event::GroupChanged { conversation });
        Ok(())
    }

    /// A group's picture.
    pub fn group_picture(&self, conversation: Id) -> Option<Vec<u8>> {
        self.with(|s| store::group_picture(s.db.connection(), conversation)).ok().flatten()
    }

    /// Hands the admin role of a group to another member. Only the admin may.
    pub fn make_admin(&self, conversation: Id, contact: Id) -> Result<(), EngineError> {
        let me = self.account();
        self.with(|s| {
            super::sendable(&s.me)?;
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            if group.left || group.admin != Some(me) {
                return Err(EngineError::Invalid("only the admin can do that"));
            }
            let members = store::group_members(&tx, conversation)?;
            let chosen = members.iter().find(|m| m.id == contact).ok_or(EngineError::NotFound)?;
            let revision = group.revision.saturating_add(1);
            store::update_group(
                &tx,
                conversation,
                store::GroupState { title: &group.title, revision, admin: Some(&chosen.address) },
            )?;
            super::notice(&tx, conversation, None, NoticeKind::AdminChanged, chosen.name.clone(), now)?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            super::publish_group(&tx, &s.me, &group, &members, &[], now)?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.emit(Event::GroupChanged { conversation });
        self.inner.wake.notify_one();
        Ok(())
    }
}

/// A chat for a decoy account: who it is with, and its lines (true for the account's own),
/// oldest first.
pub struct DecoyChat<'a> {
    /// The other person's name.
    pub name: &'a str,
    /// The lines, oldest first; `true` for one this account wrote.
    pub lines: &'a [(bool, &'a str)],
}

impl<T: Transport> Engine<T> {
    /// Fills a new account with ordinary-looking chats, for the duress passcode: contacts at
    /// addresses nobody holds, and messages that were never sent, dated over the past days.
    pub fn seed_decoy(&self, chats: &[DecoyChat<'_>]) -> Result<(), EngineError> {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        self.with(|s| {
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            for (n, chat) in chats.iter().enumerate() {
                let seed: [u8; 32] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
                let address = crate::onion::OnionAddress::from_public_key(
                    &ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key(),
                );
                let contact = store::insert_contact(&tx, &address, chat.name, None, true, now)?;
                let conversation = store::conversation_of(&tx, contact)?;
                let days = i64::try_from(n).unwrap_or(0).saturating_add(1);
                let mut at = now.saturating_sub(days.saturating_mul(DAY));
                for (mine, line) in chat.lines {
                    at = at.saturating_add(7 * 60 * 1000);
                    let wire_id: [u8; 16] =
                        crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
                    store::insert_message(
                        &tx,
                        &store::NewMessage {
                            conversation,
                            wire_id: &wire_id,
                            sender: if *mine { None } else { Some(contact) },
                            body: line,
                            sent_at: at,
                            received_at: if *mine { None } else { Some(at) },
                            state: if *mine { MessageState::Read } else { MessageState::Seen },
                            expire_secs: 0,
                            has_attachment: false,
                        },
                    )?;
                }
                tx.execute(
                    "UPDATE conversations SET last_activity = ?2 WHERE id = ?1",
                    rusqlite::params![conversation, at],
                )?;
            }
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.emit(Event::ContactsChanged);
        Ok(())
    }
}
