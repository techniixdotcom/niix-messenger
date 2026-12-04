//! Sending and receiving.
//!
//! The engine is what an app talks to. It owns the database, the account and the transport, and
//! does three things:
//!
//! - **Sending.** A message is written to the database and to the *outbox* in one step, then
//!   delivered when the other device can be reached. Until that device says it has stored the
//!   message, it stays in the outbox and is tried again, with growing pauses, for as long as it
//!   takes. Closing the app loses nothing.
//! - **Receiving.** Each connection from another device is served on its own task: its pre-key
//!   bundle requests are answered and its deliveries decrypted, stored and acknowledged, in that
//!   order, so an acknowledged message is always a stored one.
//! - **Telling the app.** Everything that changes is announced on a channel of [`Event`]s.
//!
//! The database lock is never held across an `await`: every piece of work on it is a short,
//! synchronous step.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use libsignal_protocol::IdentityKey;
use prost::Message as _;
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::timeout;

use crate::account::{Account, ContactCode};
use crate::blob::{self, BlobError, BlobStore};
use crate::db::Database;
use crate::devices::{self, LinkCode, Me, Standing, Verified};
use crate::onion::OnionAddress;
use crate::proto::{self, AckStatus, Content, Frame, content, frame};
use crate::session::{Sealed, SealedKind, SessionError, Sessions};
use crate::store::{
    self, Attachment, AttachmentKind, AttachmentState, Contact, Group, GroupState, Id, Message, MessageState,
    NewMessage, Notice, NoticeKind,
};
use crate::transport::{Transport, TransportError};
use crate::wire::{self, WireError};

mod calls;
mod consent;
mod everyday;
mod mailbox;
mod presence;
mod wipe;
pub use calls::{CallEnd, CallId, CallInfo, CallQuality, CallState};
pub use everyday::DecoyChat;

/// The longest text one message may carry, in bytes.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;
/// The longest name, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// The largest file one message may carry.
pub const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
/// The longest file name, in characters.
pub const MAX_FILE_NAME_CHARS: usize = 200;
/// How much ciphertext goes in one frame of an upload.
const UPLOAD_CHUNK: usize = 128 * 1024;
/// The longest disappearing-message timer: four weeks.
pub const MAX_EXPIRE_SECS: u32 = 4 * 7 * 24 * 60 * 60;
/// The longest voice message: fifteen minutes.
pub const MAX_VOICE_MS: u32 = 15 * 60 * 1000;
/// The most people a group may have, this device included. Every message goes to each of
/// them separately, over Tor.
pub const MAX_GROUP_MEMBERS: usize = 50;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
const IO_TIMEOUT: Duration = Duration::from_secs(90);
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const FIRST_RETRY_MILLIS: i64 = 5_000;
const MAX_RETRY_MILLIS: i64 = 15 * 60 * 1000;
/// While an identity change waits for the user, there is no point knocking often.
const HOLD_RETRY_MILLIS: i64 = 60 * 60 * 1000;
const MAX_IDLE_WAIT: Duration = Duration::from_secs(5 * 60);
const MAX_READ_IDS: usize = 500;
/// The most contacts and groups a device being linked is given; more would not fit in one
/// message.
const MAX_SNAPSHOT_CONTACTS: usize = 1000;
const MAX_SNAPSHOT_GROUPS: usize = 200;
const EVENT_BACKLOG: usize = 256;
const SETTING_NAME: &str = "profile.name";
const SETTING_READ_RECEIPTS: &str = "privacy.read_receipts";

/// Something that changed, for the app to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A message arrived.
    MessageReceived {
        /// The chat it is in.
        conversation: Id,
        /// The message.
        message: Id,
    },
    /// A message moved on in its life (sent, read, failed).
    MessageChanged {
        /// The message.
        message: Id,
        /// Where it is now.
        state: MessageState,
    },
    /// Someone new wrote. They are a request until the user accepts them.
    ContactRequest {
        /// The new contact.
        contact: Id,
    },
    /// A contact's identity key is not the one on record. Nothing more is exchanged with them
    /// until the user accepts the new key.
    IdentityChanged {
        /// The contact.
        contact: Id,
    },
    /// A chat's disappearing-message timer changed.
    TimerChanged {
        /// The chat.
        conversation: Id,
    },
    /// Messages reached the end of their timer and are gone.
    MessagesExpired,
    /// A group's name, members or standing changed, or a group appeared.
    GroupChanged {
        /// The group's chat.
        conversation: Id,
    },
    /// A message's file arrived, or turned out not to be coming.
    AttachmentChanged {
        /// The message.
        message: Id,
    },
    /// Something this account sent or read from another of its devices: shown, not announced.
    Synced {
        /// The chat it is in.
        conversation: Id,
    },
    /// This account's devices changed: one was linked or unlinked, this device was linked, or
    /// this device was unlinked.
    DevicesChanged,
    /// A contact was added, changed or deleted from another of this account's devices.
    ContactsChanged,
    /// A call started, changed or ended.
    Call(CallInfo),
    /// A wipe from afar was honoured: the app is to erase everything now.
    WipeRequested,
    /// A contact said they are back online; what waited for them is going now.
    ContactOnline,
    /// A message was deleted, here or by whoever wrote it.
    MessageDeleted {
        /// Its chat.
        conversation: Id,
    },
}

/// One of this account's devices, as the settings show them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Its address.
    pub address: OnionAddress,
    /// True for the main device.
    pub main: bool,
    /// True for this device.
    pub this: bool,
}

/// What the engine can refuse to do.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// No such contact, chat or message.
    #[error("not found")]
    NotFound,
    /// The request doesn't make sense: an empty message, your own code, a name too long.
    #[error("invalid: {0}")]
    Invalid(&'static str),
    /// The contact is already there with a different identity key than the code's.
    #[error("that address is already a contact with a different key")]
    KeyMismatch,
    /// The file is larger than [`MAX_ATTACHMENT_BYTES`].
    #[error("the file is too large")]
    TooLarge,
    /// The message's file isn't on this device (not received yet, or it never will be).
    #[error("the file isn't on this device")]
    NotHere,
    /// Encryption failed.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// The database failed.
    #[error("storage error: {0}")]
    Storage(String),
}

impl From<rusqlite::Error> for EngineError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

impl From<BlobError> for EngineError {
    fn from(e: BlobError) -> Self {
        match e {
            BlobError::Missing => Self::NotHere,
            BlobError::Io(io) if io.kind() == std::io::ErrorKind::FileTooLarge => Self::TooLarge,
            other => Self::Storage(other.to_string()),
        }
    }
}

/// A file about to be sent.
#[derive(Debug, Clone, Copy)]
pub struct NewFile<'a> {
    /// How it should be shown.
    pub kind: AttachmentKind,
    /// Its name. Any path in front is dropped.
    pub name: &'a str,
    /// Its media type, such as `image/jpeg`.
    pub mime: &'a str,
    /// For a voice message, its length.
    pub duration_ms: u32,
    /// Text to send with it; may be empty.
    pub caption: &'a str,
    /// The message in the same chat this answers, if it is a reply.
    pub reply_to: Option<Id>,
}

impl From<crate::db::DbError> for EngineError {
    fn from(e: crate::db::DbError) -> Self {
        Self::Storage(e.to_string())
    }
}

/// Why a delivery attempt stopped.
#[derive(Debug)]
enum Stop {
    /// The other device couldn't be reached or the connection failed: try again later.
    Later,
    /// Nothing can be sent until the user decides about a changed identity key.
    Hold,
}

impl From<TransportError> for Stop {
    fn from(_: TransportError) -> Self {
        Self::Later
    }
}

impl From<WireError> for Stop {
    fn from(_: WireError) -> Self {
        Self::Later
    }
}

impl From<EngineError> for Stop {
    fn from(_: EngineError) -> Self {
        Self::Later
    }
}

struct State {
    db: Database,
    account: Account,
    /// Where this device stands in its account, kept in step with the database.
    me: Me,
}

struct Inner<T> {
    transport: T,
    address: OnionAddress,
    state: Mutex<State>,
    events: broadcast::Sender<Event>,
    wake: Notify,
    busy: Mutex<HashSet<OnionAddress>>,
    stop: watch::Sender<bool>,
    blobs: BlobStore,
    /// Held while a file is being sealed and recorded, and while unreferenced files are being
    /// cleared out, so the clear-out can't take a file that is about to be referenced.
    blob_gate: Mutex<()>,
    /// The calls in progress.
    calls: calls::Calls,
    /// The runtime the engine was started on, for work started from outside it: calls.
    runtime: std::sync::OnceLock<tokio::runtime::Handle>,
    /// Told when what this device listens for on relays changes.
    relay_change: Notify,
    /// Told when cover traffic is turned on or off.
    cover_change: Notify,
    /// Set once a wipe from afar is honoured.
    wipe_requested: std::sync::atomic::AtomicBool,
}

/// A group, with who is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupDetails {
    /// The group.
    pub group: Group,
    /// Everyone in it but this device.
    pub members: Vec<Contact>,
    /// True if this device may remove members.
    pub admin_is_me: bool,
}

/// The messaging engine of one device.
pub struct Engine<T: Transport> {
    inner: Arc<Inner<T>>,
}

impl<T: Transport> Clone for Engine<T> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<T: Transport> Engine<T> {
    /// An engine over an unlocked database, its account, a transport, and where attachments are
    /// kept.
    pub fn new(db: Database, account: Account, transport: T, blobs: BlobStore) -> Self {
        let (events, _) = broadcast::channel(EVENT_BACKLOG);
        let (stop, _) = watch::channel(false);
        let address = account.address();
        // A database that can't be read here can't be used by anything else either; the main
        // standing is what every account starts with.
        let me = Me::load(&db, address).unwrap_or(Me {
            device: address,
            account: address,
            list: None,
            standing: Standing::Main,
        });
        Self {
            inner: Arc::new(Inner {
                transport,
                address,
                state: Mutex::new(State { db, account, me }),
                events,
                wake: Notify::new(),
                busy: Mutex::new(HashSet::new()),
                stop,
                blobs,
                blob_gate: Mutex::new(()),
                calls: calls::Calls::default(),
                runtime: std::sync::OnceLock::new(),
                relay_change: Notify::new(),
                cover_change: Notify::new(),
                wipe_requested: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// Starts serving incoming connections and working through the outbox, until [`Engine::shutdown`].
    pub fn start(&self) {
        let _ = self.inner.runtime.set(tokio::runtime::Handle::current());
        let receiver = self.clone();
        tokio::spawn(async move { receiver.accept_loop().await });
        let sender = self.clone();
        tokio::spawn(async move { sender.send_loop().await });
        let listener = self.clone();
        tokio::spawn(async move { listener.relay_loop().await });
        let cover = self.clone();
        tokio::spawn(async move { cover.cover_loop().await });
        let announcer = self.clone();
        tokio::spawn(async move {
            // Once Tor has had a moment to connect.
            tokio::time::sleep(Duration::from_secs(10)).await;
            announcer.announce();
        });
        crate::diag::note("Started");
    }

    /// Stops the background work. What is in the outbox stays there for next time.
    pub fn shutdown(&self) {
        self.inner.stop.send_replace(true);
        self.inner.wake.notify_waiters();
        self.inner.relay_change.notify_waiters();
    }

    /// Changes when [`Engine::shutdown`] is called, for tasks that should stop with the engine.
    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.inner.stop.subscribe()
    }

    /// A stream of everything that changes.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// This device's address.
    pub fn address(&self) -> OnionAddress {
        self.inner.address
    }

    /// The account's address: this device's on a main device, the main device's on a linked one.
    pub fn account(&self) -> OnionAddress {
        self.with(|s| s.me.account)
    }

    /// The code to give someone so they can add this device.
    pub fn contact_code(&self) -> ContactCode {
        self.with(|s| {
            if s.me.account == s.me.device {
                return s.account.contact_code();
            }
            // A linked device hands out the account's code: the main device's address and key.
            let identity =
                s.db.setting(devices::SETTING_ACCOUNT_IDENTITY)
                    .ok()
                    .flatten()
                    .and_then(|k| IdentityKey::decode(&k).ok())
                    .unwrap_or(*s.account.identity().identity_key());
            ContactCode { address: s.me.account, identity_key: identity }
        })
    }

    /// The name this device's user goes by, sent along with messages.
    pub fn name(&self) -> Result<String, EngineError> {
        self.with(|s| {
            Ok(s.db.setting(SETTING_NAME)?.map(|v| String::from_utf8_lossy(&v).into_owned()).unwrap_or_default())
        })
    }

    /// Sets the name this device's user goes by.
    pub fn set_name(&self, name: &str) -> Result<(), EngineError> {
        let name = clean_name(name).ok_or(EngineError::Invalid("name"))?;
        self.with(|s| {
            s.db.set_setting(SETTING_NAME, name.as_bytes())?;
            let content = Content::of(content::Kind::ProfileSync(proto::ProfileSync { name: name.clone() }));
            to_own(s.db.connection(), &s.me, &content.encode_to_vec(), now_millis())
        })?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Whether read receipts are sent. On unless turned off.
    pub fn read_receipts(&self) -> Result<bool, EngineError> {
        self.with(|s| Ok(s.db.setting(SETTING_READ_RECEIPTS)?.is_none_or(|v| v != [0])))
    }

    /// Turns read receipts on or off.
    pub fn set_read_receipts(&self, on: bool) -> Result<(), EngineError> {
        self.with(|s| Ok(s.db.set_setting(SETTING_READ_RECEIPTS, &[u8::from(on)])?))
    }

    /// Adds a contact from their code, pinning their identity key. Adding someone who is already
    /// a request accepts them.
    pub fn add_contact(&self, code: &ContactCode, name: &str) -> Result<Id, EngineError> {
        let name = clean_name(name).ok_or(EngineError::Invalid("name"))?;
        let id = self.with(|s| {
            if code.address == s.me.account || s.me.is_own(&code.address) || code.address == s.me.device {
                return Err(EngineError::Invalid("that is your own code"));
            }
            let sessions = Sessions::new(&s.db, &s.account);
            let conn = s.db.connection();
            let pinned = code.identity_key.serialize();
            if let Some(existing) = store::contact_by_address(conn, &code.address)? {
                if sessions.remote_identity(&code.address)?.is_some_and(|known| known != code.identity_key) {
                    return Err(EngineError::KeyMismatch);
                }
                store::set_accepted(conn, existing.id)?;
                store::rename_contact(conn, existing.id, &name)?;
                conn.execute(
                    "UPDATE contacts SET identity_key = ?2 WHERE id = ?1",
                    rusqlite::params![existing.id, pinned.as_ref()],
                )?;
                return Ok(existing.id);
            }
            let id = store::insert_contact(conn, &code.address, &name, Some(&pinned), true, now_millis())?;
            // From here on, only this key is accepted at this address, in either direction.
            sessions.accept_identity(&code.address, &code.identity_key)?;
            Ok(id)
        })?;
        self.sync_contact(id);
        Ok(id)
    }

    /// Writes an encrypted backup of everything to `out` (see [`crate::backup`]). `scratch` is a
    /// private folder on the same disk, for the database's copy while it is written.
    pub fn backup(
        &self,
        passphrase: &str,
        params: crate::vault::KdfParams,
        out: &std::path::Path,
        scratch: &std::path::Path,
    ) -> Result<(), crate::backup::BackupError> {
        let files = self.inner.blobs.dir().to_path_buf();
        crate::backup::write(passphrase, params, out, scratch, &files, |path, key| {
            self.with(|s| s.db.export(path, key)).map_err(|e| e.to_string())
        })
    }

    /// A setting of the app's own, kept in the encrypted database: unreadable while locked, and
    /// so nothing to tell anyone who looks at the files.
    pub fn private_flag(&self, name: &str) -> bool {
        self.with(|s| {
            s.db.connection()
                .query_row("SELECT value FROM settings WHERE key = ?1", [format!("app.{name}")], |r| {
                    r.get::<_, Vec<u8>>(0)
                })
                .map(|v| v.first() == Some(&1))
                .unwrap_or(false)
        })
    }

    /// Changes a setting of the app's own (see [`Engine::private_flag`]).
    pub fn set_private_flag(&self, name: &str, on: bool) -> Result<(), EngineError> {
        self.with(|s| put_setting(s.db.connection(), &format!("app.{name}"), &[u8::from(on)]))
    }

    /// Tells this account's other devices how a contact now stands.
    fn sync_contact(&self, contact: Id) {
        let sent = self.with(|s| {
            let conn = s.db.connection();
            if s.me.others().is_empty() {
                return Ok::<_, EngineError>(false);
            }
            let Some(found) = store::contact(conn, contact)? else { return Ok(false) };
            let content = Content::of(content::Kind::ContactSync(contact_sync(conn, &found)?));
            to_own(conn, &s.me, &content.encode_to_vec(), now_millis())?;
            Ok(true)
        });
        if matches!(sent, Ok(true)) {
            self.inner.wake.notify_one();
        }
    }

    /// Every contact, requests included.
    pub fn contacts(&self) -> Result<Vec<Contact>, EngineError> {
        self.with(|s| Ok(store::contacts(s.db.connection())?))
    }

    /// Accepts a contact request.
    pub fn accept_contact(&self, contact: Id) -> Result<(), EngineError> {
        let targets = self.with(|s| {
            let conn = s.db.connection();
            store::set_accepted(conn, contact)?;
            let found = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
            everyday::share_picture(conn, &found, now_millis())?;
            Ok::<_, EngineError>(store::contact_targets(conn, &found)?)
        })?;
        self.sync_contact(contact);
        for target in targets {
            self.offer_to(&target);
        }
        Ok(())
    }

    /// Blocks or unblocks a contact. A blocked contact's messages are dropped without their
    /// device being told.
    pub fn set_blocked(&self, contact: Id, blocked: bool) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            store::set_blocked(conn, contact, blocked)?;
            // Blocking turns calls off; unblocking doesn't turn them back on.
            if blocked {
                consent::turn_off(conn, contact, now_millis())?;
            }
            Ok::<_, EngineError>(())
        })?;
        if blocked {
            self.end_calls_with(contact);
        }
        self.sync_contact(contact);
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Changes what a contact is called.
    pub fn rename_contact(&self, contact: Id, name: &str) -> Result<(), EngineError> {
        let name = clean_name(name).ok_or(EngineError::Invalid("name"))?;
        self.with(|s| Ok::<_, EngineError>(store::rename_contact(s.db.connection(), contact, &name)?))?;
        self.sync_contact(contact);
        Ok(())
    }

    /// Records that the user compared safety numbers with a contact, or takes that back.
    pub fn set_verified(&self, contact: Id, verified: bool) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            store::set_verified(conn, contact, verified)?;
            // Calls need a verified contact.
            if !verified {
                consent::turn_off(conn, contact, now_millis())?;
            }
            Ok::<_, EngineError>(())
        })?;
        if !verified {
            self.end_calls_with(contact);
        }
        self.sync_contact(contact);
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Removes a contact, their chat, and everything waiting to be sent to them.
    pub fn delete_contact(&self, contact: Id) -> Result<(), EngineError> {
        self.with(|s| {
            let tx = s.db.connection().unchecked_transaction()?;
            let found = store::contact(&tx, contact)?.ok_or(EngineError::NotFound)?;
            forget_contact(&tx, &found)?;
            if !s.me.others().is_empty() {
                let gone = proto::ContactSync {
                    address: found.address.public_key_bytes().to_vec(),
                    deleted: true,
                    ..Default::default()
                };
                to_own(&tx, &s.me, &Content::of(content::Kind::ContactSync(gone)).encode_to_vec(), now_millis())?;
            }
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.collect_garbage();
        self.inner.wake.notify_one();
        Ok(())
    }

    /// The chat with a contact.
    pub fn conversation_with(&self, contact: Id) -> Result<Id, EngineError> {
        self.with(|s| Ok(store::conversation_of(s.db.connection(), contact)?))
    }

    /// The messages of a chat, oldest first.
    pub fn messages(&self, conversation: Id) -> Result<Vec<Message>, EngineError> {
        self.with(|s| Ok(store::messages(s.db.connection(), conversation)?))
    }

    /// The safety number shared with a contact, once their key is known.
    pub fn safety_number(&self, contact: Id) -> Result<Option<String>, EngineError> {
        self.with(|s| {
            let found = store::contact(s.db.connection(), contact)?.ok_or(EngineError::NotFound)?;
            Ok(Sessions::new(&s.db, &s.account).safety_number(&found.address)?)
        })
    }

    /// Accepts a contact's changed identity key, after an [`Event::IdentityChanged`]. They are no
    /// longer marked verified, and what was waiting for them is sent.
    pub fn accept_new_identity(&self, contact: Id, identity_key: &IdentityKey) -> Result<(), EngineError> {
        self.with(|s| {
            let conn = s.db.connection();
            let found = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
            Sessions::new(&s.db, &s.account).accept_identity(&found.address, identity_key)?;
            store::set_verified(conn, contact, false)?;
            consent::turn_off(conn, contact, now_millis())?;
            conn.execute(
                "UPDATE contacts SET identity_key = ?2 WHERE id = ?1 AND identity_key IS NOT NULL",
                rusqlite::params![contact, identity_key.serialize().as_ref()],
            )?;
            Ok::<_, EngineError>(store::make_all_due(conn, now_millis())?)
        })?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Writes a text message into a chat and queues it for delivery. Returns at once.
    pub fn send_text(&self, conversation: Id, body: &str) -> Result<Id, EngineError> {
        self.send_text_answering(conversation, body, None)
    }

    fn send_text_answering(&self, conversation: Id, body: &str, reply_to: Option<[u8; 16]>) -> Result<Id, EngineError> {
        if body.trim().is_empty() {
            return Err(EngineError::Invalid("empty message"));
        }
        if body.len() > MAX_TEXT_BYTES {
            return Err(EngineError::Invalid("message too long"));
        }
        let wire_id: [u8; 16] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
        let id = self.with(|s| {
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let (targets, group) = recipients(&tx, &s.me, conversation)?;
            let expire_secs = store::disappear_secs(&tx, conversation)?;
            let name = profile_name(&tx);
            let message = store::insert_message(
                &tx,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: None,
                    body,
                    sent_at: now,
                    received_at: None,
                    state: MessageState::Queued,
                    expire_secs,
                    has_attachment: false,
                },
            )?
            .ok_or(EngineError::Invalid("duplicate id"))?;
            if let Some(answered) = &reply_to {
                store::set_reply_to(&tx, message, answered)?;
            }
            let content = Content::of(content::Kind::Text(proto::Text {
                id: wire_id.to_vec(),
                sent_at: u64::try_from(now).unwrap_or(0),
                body: body.to_owned(),
                expire_secs,
                sender_name: name,
                group_id: group.as_ref().map(|g| g.group_id.to_vec()).unwrap_or_default(),
                reply_to: reply_to.map(|r| r.to_vec()).unwrap_or_default(),
            }));
            let payload = content.encode_to_vec();
            for target in &targets {
                deliver_to(&tx, &s.me, target, Some(message), &payload, now)?;
            }
            if targets.is_empty() {
                // A group nobody else is left in: there is no one to wait for.
                store::set_message_state(&tx, message, MessageState::Sent)?;
            }
            to_own(&tx, &s.me, &transcript(&targets, group.as_ref(), payload), now)?;
            take_up(&tx, &targets, group.as_ref())?;
            tx.commit()?;
            Ok::<_, EngineError>(message)
        })?;
        self.inner.wake.notify_one();
        Ok(id)
    }

    /// Sends a file into a chat: everything `source` yields is encrypted into the attachment
    /// store, and the message and the file are queued for delivery. Returns once the file is
    /// encrypted, which for a large one takes a moment: call it off the UI thread.
    pub fn send_file(
        &self,
        conversation: Id,
        source: &mut dyn std::io::Read,
        file: NewFile<'_>,
    ) -> Result<Id, EngineError> {
        let name = clean_file_name(file.name);
        let mime = clean_mime(file.mime);
        if file.caption.len() > MAX_TEXT_BYTES {
            return Err(EngineError::Invalid("caption too long"));
        }
        if file.kind == AttachmentKind::Voice
            && (!mime.starts_with("audio/") || file.duration_ms == 0 || file.duration_ms > MAX_VOICE_MS)
        {
            return Err(EngineError::Invalid("not a voice message"));
        }
        let wire_id: [u8; 16] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
        let answered = match file.reply_to {
            Some(reply_to) => Some(self.with(|s| {
                let found = store::message(s.db.connection(), reply_to)?.ok_or(EngineError::NotFound)?;
                if found.conversation != conversation || found.notice.is_some() {
                    return Err(EngineError::Invalid("not in this chat"));
                }
                Ok::<_, EngineError>(found.wire_id)
            })?),
            None => None,
        };
        // From sealing to recording, the clear-out of unreferenced files is kept away.
        let gate = lock(&self.inner.blob_gate);
        let mut source = source;
        let sealed = self.inner.blobs.seal(&mut source, MAX_ATTACHMENT_BYTES)?;
        let id = self.with(|s| {
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let (targets, group) = recipients(&tx, &s.me, conversation)?;
            let expire_secs = store::disappear_secs(&tx, conversation)?;
            let sender_name = profile_name(&tx);
            let message = store::insert_message(
                &tx,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: None,
                    body: file.caption,
                    sent_at: now,
                    received_at: None,
                    state: MessageState::Queued,
                    expire_secs,
                    has_attachment: true,
                },
            )?
            .ok_or(EngineError::Invalid("duplicate id"))?;
            store::insert_attachment(
                &tx,
                message,
                &Attachment {
                    kind: file.kind,
                    name: name.clone(),
                    mime: mime.clone(),
                    size: sealed.plain_size,
                    cipher_size: sealed.cipher_size,
                    key: sealed.key,
                    digest: sealed.digest,
                    duration_ms: file.duration_ms,
                    state: AttachmentState::Here,
                },
            )?;
            if let Some(answered) = &answered {
                store::set_reply_to(&tx, message, answered)?;
            }
            let content = Content::of(content::Kind::File(proto::File {
                id: wire_id.to_vec(),
                sent_at: u64::try_from(now).unwrap_or(0),
                caption: file.caption.to_owned(),
                expire_secs,
                sender_name,
                kind: file.kind as u32,
                name,
                mime,
                size: sealed.plain_size,
                key: sealed.key.to_vec(),
                digest: sealed.digest.to_vec(),
                duration_ms: file.duration_ms,
                group_id: group.as_ref().map(|g| g.group_id.to_vec()).unwrap_or_default(),
                reply_to: answered.map(|r| r.to_vec()).unwrap_or_default(),
            }));
            let payload = content.encode_to_vec();
            for target in &targets {
                deliver_to(&tx, &s.me, target, Some(message), &payload, now)?;
                for device in store::contact_targets(&tx, target)? {
                    store::enqueue_blob(&tx, message, &device, &sealed.digest, sealed.cipher_size, now)?;
                }
            }
            if targets.is_empty() {
                store::set_message_state(&tx, message, MessageState::Sent)?;
            }
            to_own(&tx, &s.me, &transcript(&targets, group.as_ref(), payload), now)?;
            for device in s.me.others() {
                store::enqueue_blob(&tx, message, &device, &sealed.digest, sealed.cipher_size, now)?;
            }
            take_up(&tx, &targets, group.as_ref())?;
            tx.commit()?;
            Ok::<_, EngineError>(message)
        });
        drop(gate);
        if id.is_err() {
            // Nothing refers to the sealed file: it goes with the next clear-out.
            self.collect_garbage();
        }
        self.inner.wake.notify_one();
        id
    }

    /// The file a message carries, decrypted into memory. For pictures and other things shown
    /// in the chat; refused if the file is larger than `max` bytes.
    pub fn attachment_bytes(&self, message: Id, max: u64) -> Result<Vec<u8>, EngineError> {
        let file = self.present_attachment(message)?;
        if file.size > max {
            return Err(EngineError::TooLarge);
        }
        let mut out = Vec::with_capacity(usize::try_from(file.size).unwrap_or(0));
        self.inner.blobs.open(&file.digest, &file.key, &mut out)?;
        Ok(out)
    }

    /// The file a message carries, decrypted into `out`: saving it where the user chose.
    pub fn save_attachment(&self, message: Id, out: &mut dyn std::io::Write) -> Result<u64, EngineError> {
        let file = self.present_attachment(message)?;
        let mut out = out;
        Ok(self.inner.blobs.open(&file.digest, &file.key, &mut out)?)
    }

    fn present_attachment(&self, message: Id) -> Result<Attachment, EngineError> {
        let file = self.with(|s| store::attachment_of(s.db.connection(), message))?.ok_or(EngineError::NotFound)?;
        if file.state != AttachmentState::Here {
            return Err(EngineError::NotHere);
        }
        Ok(file)
    }

    /// Deletes the files of messages that no longer exist. Skipped if a file is being sealed
    /// right now; the next call catches up.
    fn collect_garbage(&self) {
        let Ok(_gate) = self.inner.blob_gate.try_lock() else { return };
        if let Ok(keep) = self.with(|s| store::referenced_digests(s.db.connection())) {
            let _ = self.inner.blobs.collect_garbage(&keep);
        }
    }

    /// Marks everything received in a chat as read: starts the clock on messages that disappear
    /// and, unless receipts are off, tells the other device.
    pub fn mark_read(&self, conversation: Id) -> Result<(), EngineError> {
        let queued = self.with(|s| {
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let unread: Vec<(Id, Vec<u8>)> = tx
                .prepare("SELECT id, wire_id FROM messages WHERE conversation_id = ?1 AND state = ?2 ORDER BY id")?
                .query_map(rusqlite::params![conversation, MessageState::Received as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if unread.is_empty() {
                return Ok::<_, EngineError>(false);
            }
            for (id, _) in &unread {
                store::set_message_state(&tx, *id, MessageState::Seen)?;
                store::start_expiry(&tx, *id, now)?;
            }
            let receipts = tx
                .query_row("SELECT value FROM settings WHERE key = ?1", [SETTING_READ_RECEIPTS], |r| {
                    r.get::<_, Vec<u8>>(0)
                })
                .map(|v| v != [0])
                .unwrap_or(true);
            let contact = store::contact_of(&tx, conversation)?.and_then(|id| store::contact(&tx, id).ok().flatten());
            let mut queued = false;
            let can_send = matches!(s.me.standing, Standing::Main | Standing::Linked);
            if let Some(contact) = contact.filter(|c| receipts && can_send && c.accepted && !c.blocked) {
                for chunk in unread.chunks(MAX_READ_IDS) {
                    let ids = chunk.iter().map(|(_, wire)| wire.clone()).collect();
                    let content = Content::of(content::Kind::Read(proto::Read { ids }));
                    deliver_to(&tx, &s.me, &contact, None, &content.encode_to_vec(), now)?;
                    queued = true;
                }
            }
            // The account's other devices stop showing these as unread too.
            if !s.me.others().is_empty() {
                for chunk in unread.chunks(MAX_READ_IDS) {
                    let ids = chunk.iter().map(|(_, wire)| wire.clone()).collect();
                    let content = Content::of(content::Kind::ReadSync(proto::Read { ids }));
                    to_own(&tx, &s.me, &content.encode_to_vec(), now)?;
                    queued = true;
                }
            }
            tx.commit()?;
            Ok(queued)
        })?;
        if queued {
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    /// Sets a chat's disappearing-message timer and tells the other device. 0 turns it off.
    pub fn set_timer(&self, conversation: Id, secs: u32) -> Result<(), EngineError> {
        if secs > MAX_EXPIRE_SECS {
            return Err(EngineError::Invalid("timer too long"));
        }
        self.with(|s| {
            let now = now_millis();
            let tx = s.db.connection().unchecked_transaction()?;
            let (targets, group) = recipients(&tx, &s.me, conversation)?;
            store::set_disappear_secs(&tx, conversation, secs)?;
            let content = Content::of(content::Kind::Timer(proto::Timer {
                expire_secs: secs,
                sent_at: u64::try_from(now).unwrap_or(0),
                group_id: group.as_ref().map(|g| g.group_id.to_vec()).unwrap_or_default(),
            }));
            let payload = content.encode_to_vec();
            for target in &targets {
                deliver_to(&tx, &s.me, target, None, &payload, now)?;
            }
            to_own(&tx, &s.me, &transcript(&targets, group.as_ref(), payload), now)?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.emit(Event::TimerChanged { conversation });
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Makes a group with the given contacts and tells them. Returns its chat.
    pub fn create_group(&self, name: &str, members: &[Id]) -> Result<Id, EngineError> {
        let title = clean_name(name).ok_or(EngineError::Invalid("empty name"))?;
        let mut ids = members.to_vec();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Err(EngineError::Invalid("no members"));
        }
        if ids.len() >= MAX_GROUP_MEMBERS {
            return Err(EngineError::Invalid("too many members"));
        }
        let group_id: [u8; 16] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
        let conversation = self.with(|s| {
            let now = now_millis();
            sendable(&s.me)?;
            let me = s.me.account;
            let tx = s.db.connection().unchecked_transaction()?;
            let mut contacts = Vec::with_capacity(ids.len());
            for id in &ids {
                let contact = store::contact(&tx, *id)?.ok_or(EngineError::NotFound)?;
                if contact.blocked {
                    return Err(EngineError::Invalid("blocked contact"));
                }
                contacts.push(contact);
            }
            let state = GroupState { title: &title, revision: 1, admin: Some(&me) };
            let conversation = store::insert_group(&tx, &group_id, state, true, now)?;
            store::set_group_members(&tx, conversation, &ids)?;
            notice(&tx, conversation, None, NoticeKind::Created, title.clone(), now)?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            publish_group(&tx, &s.me, &group, &contacts, &[], now)?;
            tx.commit()?;
            Ok::<_, EngineError>(conversation)
        })?;
        self.emit(Event::GroupChanged { conversation });
        self.inner.wake.notify_one();
        Ok(conversation)
    }

    /// A group and who is in it.
    pub fn group(&self, conversation: Id) -> Result<GroupDetails, EngineError> {
        self.with(|s| {
            let me = s.me.account;
            let conn = s.db.connection();
            let group = store::group_of(conn, conversation)?.ok_or(EngineError::NotFound)?;
            let members = store::group_members(conn, conversation)?;
            let admin_is_me = !group.left && group.admin == Some(me);
            Ok(GroupDetails { group, members, admin_is_me })
        })
    }

    /// Renames a group, for everyone in it.
    pub fn rename_group(&self, conversation: Id, name: &str) -> Result<(), EngineError> {
        let title = clean_name(name).ok_or(EngineError::Invalid("empty name"))?;
        self.change_group(conversation, |tx, group, members, now| {
            if group.title == title {
                return Ok(None);
            }
            notice(tx, conversation, None, NoticeKind::Renamed, title.clone(), now)?;
            Ok(Some((title.clone(), members.to_vec(), Vec::new())))
        })
    }

    /// Adds contacts to a group. Anyone in a group may.
    pub fn add_group_members(&self, conversation: Id, contacts: &[Id]) -> Result<(), EngineError> {
        self.change_group(conversation, |tx, group, members, now| {
            let mut all = members.to_vec();
            let mut added = Vec::new();
            for id in contacts {
                if all.iter().any(|m| m.id == *id) {
                    continue;
                }
                let contact = store::contact(tx, *id)?.ok_or(EngineError::NotFound)?;
                if contact.blocked {
                    return Err(EngineError::Invalid("blocked contact"));
                }
                added.push(contact.name.clone());
                all.push(contact);
            }
            if added.is_empty() {
                return Ok(None);
            }
            if all.len() >= MAX_GROUP_MEMBERS {
                return Err(EngineError::Invalid("too many members"));
            }
            notice(tx, conversation, None, NoticeKind::Added, added.join(", "), now)?;
            Ok(Some((group.title.clone(), all, Vec::new())))
        })
    }

    /// Removes someone from a group. Only its admin may.
    pub fn remove_group_member(&self, conversation: Id, contact: Id) -> Result<(), EngineError> {
        let me = self.account();
        self.change_group(conversation, |tx, group, members, now| {
            if group.admin != Some(me) {
                return Err(EngineError::Invalid("only the admin can remove people"));
            }
            let Some(gone) = members.iter().find(|m| m.id == contact).cloned() else {
                return Ok(None);
            };
            let rest = members.iter().filter(|m| m.id != contact).cloned().collect();
            notice(tx, conversation, None, NoticeKind::Removed, gone.name.clone(), now)?;
            Ok(Some((group.title.clone(), rest, vec![gone])))
        })
    }

    /// Leaves a group: tells everyone in it, and stops taking its messages. The chat stays.
    pub fn leave_group(&self, conversation: Id) -> Result<(), EngineError> {
        self.with(|s| {
            let tx = s.db.connection().unchecked_transaction()?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            leave(&tx, &s.me, &group, now_millis())?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.emit(Event::GroupChanged { conversation });
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Leaves a group if this device is still in it, and deletes its chat.
    pub fn delete_group(&self, conversation: Id) -> Result<(), EngineError> {
        self.with(|s| {
            let tx = s.db.connection().unchecked_transaction()?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            leave(&tx, &s.me, &group, now_millis())?;
            store::delete_group(&tx, conversation)?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.collect_garbage();
        self.emit(Event::GroupChanged { conversation });
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Takes up a group someone new added this device to: its files are fetched from now on.
    pub fn accept_group(&self, conversation: Id) -> Result<(), EngineError> {
        self.with(|s| Ok::<_, EngineError>(store::set_group_accepted(s.db.connection(), conversation)?))?;
        self.emit(Event::GroupChanged { conversation });
        Ok(())
    }

    /// Makes one change to a group: `change` gets the group and its members and returns the new
    /// name, the new members and anyone just removed (who are told too), or `None` for no change.
    fn change_group(
        &self,
        conversation: Id,
        change: impl FnOnce(
            &rusqlite::Connection,
            &Group,
            &[Contact],
            i64,
        ) -> Result<Option<(String, Vec<Contact>, Vec<Contact>)>, EngineError>,
    ) -> Result<(), EngineError> {
        let changed = self.with(|s| {
            let now = now_millis();
            sendable(&s.me)?;
            let tx = s.db.connection().unchecked_transaction()?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            if group.left {
                return Err(EngineError::Invalid("not in this group"));
            }
            let members = store::group_members(&tx, conversation)?;
            let Some((title, members, removed)) = change(&tx, &group, &members, now)? else {
                return Ok(false);
            };
            let revision = group.revision.saturating_add(1);
            store::update_group(
                &tx,
                conversation,
                GroupState { title: &title, revision, admin: group.admin.as_ref() },
            )?;
            store::set_group_members(&tx, conversation, &members.iter().map(|m| m.id).collect::<Vec<_>>())?;
            store::set_group_accepted(&tx, conversation)?;
            let group = store::group_of(&tx, conversation)?.ok_or(EngineError::NotFound)?;
            publish_group(&tx, &s.me, &group, &members, &removed, now)?;
            tx.commit()?;
            Ok(true)
        })?;
        if changed {
            self.emit(Event::GroupChanged { conversation });
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    /// Where this device stands in its account.
    pub fn standing(&self) -> Standing {
        self.with(|s| s.me.standing)
    }

    /// On a device waiting to be linked: stops waiting, and makes this device an account of its
    /// own, called `name`. It can't be linked to another account afterwards.
    pub fn stop_waiting(&self, name: &str) -> Result<(), EngineError> {
        let name = clean_name(name).ok_or(EngineError::Invalid("name"))?;
        self.with(|s| {
            if s.me.standing != Standing::Waiting {
                return Ok::<_, EngineError>(());
            }
            let tx = s.db.connection().unchecked_transaction()?;
            drop_setting(&tx, devices::SETTING_LINK_SECRET)?;
            put_setting(&tx, SETTING_NAME, name.as_bytes())?;
            tx.commit()?;
            s.me = devices::Me::load(&s.db, s.me.device)?;
            Ok(())
        })?;
        self.emit(Event::DevicesChanged);
        self.inner.wake.notify_one();
        Ok(())
    }

    /// On a device waiting to be linked: the code to type into the main device.
    pub fn link_code(&self) -> Result<Option<LinkCode>, EngineError> {
        self.with(|s| {
            let Some(secret) = s.db.setting(devices::SETTING_LINK_SECRET)? else { return Ok(None) };
            let secret = <[u8; devices::LINK_SECRET_LEN]>::try_from(secret.as_slice())
                .map_err(|_| EngineError::Invalid("damaged link secret"))?;
            Ok(Some(LinkCode { address: s.me.device, identity_key: *s.account.identity().identity_key(), secret }))
        })
    }

    /// This account's devices: the main one first, then the linked ones.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.with(|s| {
            let mut all = vec![DeviceInfo { address: s.me.account, main: true, this: s.me.account == s.me.device }];
            if let Some(list) = &s.me.list {
                all.extend(list.devices.iter().map(|d| DeviceInfo {
                    address: *d,
                    main: false,
                    this: *d == s.me.device,
                }));
            }
            all
        })
    }

    /// On the main device: links the device showing `code`. It is sent what it needs to start
    /// (the name, contacts and groups, not past messages), and joins the account once it has
    /// answered, which needs it to be online.
    pub fn link_device(&self, code: &LinkCode) -> Result<(), EngineError> {
        self.with(|s| {
            if s.me.standing != Standing::Main {
                return Err(EngineError::Invalid("only the main device can link others"));
            }
            if code.address == s.me.device || s.me.is_own(&code.address) {
                return Err(EngineError::Invalid("that device is already linked"));
            }
            if s.me.list.as_ref().is_some_and(|l| l.devices.len() >= devices::MAX_LINKED_DEVICES) {
                return Err(EngineError::Invalid("too many linked devices"));
            }
            let conn = s.db.connection();
            if store::contact_by_address(conn, &code.address)?.is_some()
                || store::contact_by_device(conn, &code.address)?.is_some()
            {
                return Err(EngineError::Invalid("that is a contact's code"));
            }
            // Only the key on the code is accepted from the new device, as with a contact.
            Sessions::new(&s.db, &s.account).accept_identity(&code.address, &code.identity_key)?;
            let now = now_millis();
            let list = match &s.me.list {
                Some(list) => list.list.clone(),
                None => devices::sign_list(s.account.onion_key(), 0, Vec::new()),
            };
            let mut contacts = Vec::new();
            for contact in store::contacts(conn)?.into_iter().take(MAX_SNAPSHOT_CONTACTS) {
                contacts.push(contact_sync(conn, &contact)?);
            }
            let mut groups = Vec::new();
            for group in store::all_groups(conn)?.into_iter().take(MAX_SNAPSHOT_GROUPS) {
                let members = store::group_members(conn, group.conversation)?;
                let mut listed = Vec::with_capacity(members.len().saturating_add(1));
                if !group.left {
                    listed
                        .push(proto::Member { address: s.me.account.public_key_bytes().to_vec(), name: String::new() });
                }
                listed.extend(
                    members.iter().map(|m| proto::Member {
                        address: m.address.public_key_bytes().to_vec(),
                        name: m.name.clone(),
                    }),
                );
                groups.push(proto::GroupSnapshot {
                    state: Some(proto::GroupUpdate {
                        group_id: group.group_id.to_vec(),
                        name: group.title.clone(),
                        members: listed,
                        revision: group.revision,
                        admin: group.admin.map(|a| a.public_key_bytes().to_vec()).unwrap_or_default(),
                    }),
                    accepted: group.accepted,
                    left: group.left,
                });
            }
            let provision = proto::Provision {
                secret: code.secret.to_vec(),
                devices: Some(list),
                account_identity: s.account.identity().identity_key().serialize().to_vec(),
                name: profile_name(conn),
                contacts,
                groups,
            };
            let tx = conn.unchecked_transaction()?;
            put_setting(&tx, devices::SETTING_PENDING, code.address.to_base32().as_bytes())?;
            // An earlier attempt that never finished is replaced.
            tx.execute("DELETE FROM outbox WHERE recipient = ?1", [code.address.to_base32()])?;
            store::enqueue(
                &tx,
                None,
                &code.address,
                &Content::of(content::Kind::Provision(provision)).encode_to_vec(),
                now,
            )?;
            tx.commit()?;
            Ok::<_, EngineError>(())
        })?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// On the main device: unlinks a device. It, the account's other devices and its contacts
    /// are told; nothing is sent to it any more.
    pub fn unlink_device(&self, device: &OnionAddress) -> Result<(), EngineError> {
        self.with(|s| {
            if s.me.standing != Standing::Main {
                return Err(EngineError::Invalid("only the main device can unlink others"));
            }
            let Some(list) = &s.me.list else { return Err(EngineError::NotFound) };
            if !list.devices.contains(device) {
                return Err(EngineError::NotFound);
            }
            let entries =
                list.list.devices.iter().filter(|e| e.address != device.public_key_bytes()).cloned().collect();
            let list = devices::sign_list(s.account.onion_key(), list.revision.saturating_add(1), entries);
            let tx = s.db.connection().unchecked_transaction()?;
            tx.execute("DELETE FROM outbox WHERE recipient = ?1", [device.to_base32()])?;
            put_setting(&tx, devices::SETTING_LIST, &list.encode_to_vec())?;
            tx.commit()?;
            s.me = Me::load(&s.db, s.me.device)?;
            announce_devices(s.db.connection(), &s.me, &[*device], now_millis())
        })?;
        self.emit(Event::DevicesChanged);
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Deletes every message whose time has come. Returns how many.
    pub fn purge_expired(&self) -> Result<usize, EngineError> {
        let gone = self.with(|s| Ok::<_, EngineError>(store::purge_expired(s.db.connection(), now_millis())?))?;
        if gone > 0 {
            self.collect_garbage();
            self.emit(Event::MessagesExpired);
        }
        Ok(gone)
    }

    /// The transport, for the app to ask how connecting is going.
    pub fn transport(&self) -> &T {
        &self.inner.transport
    }

    /// Every chat, most recently active first.
    pub fn chats(&self) -> Result<Vec<store::Chat>, EngineError> {
        self.with(|s| Ok(store::chats(s.db.connection())?))
    }

    /// One contact.
    pub fn contact(&self, contact: Id) -> Result<Contact, EngineError> {
        self.with(|s| store::contact(s.db.connection(), contact)?.ok_or(EngineError::NotFound))
    }

    /// A chat's disappearing-message timer in seconds; 0 is off.
    pub fn timer(&self, conversation: Id) -> Result<u32, EngineError> {
        self.with(|s| Ok(store::disappear_secs(s.db.connection(), conversation)?))
    }

    /// Deletes every message of a chat on this device. The other device keeps its copy.
    pub fn clear_chat(&self, conversation: Id) -> Result<(), EngineError> {
        self.with(|s| Ok::<_, EngineError>(store::clear_messages(s.db.connection(), conversation).map(|_| ())?))?;
        self.collect_garbage();
        Ok(())
    }

    /// Tries everything in the outbox again now, whatever pause it was in. For when the network
    /// has just come back.
    pub fn retry_now(&self) -> Result<(), EngineError> {
        self.with(|s| Ok::<_, EngineError>(store::make_all_due(s.db.connection(), now_millis())?))?;
        self.inner.wake.notify_one();
        self.announce();
        Ok(())
    }

    /// Makes one pass over everything that is due and waits for it to finish. The background
    /// work does this by itself; this is for callers that want to know when a pass is done.
    pub async fn flush(&self) {
        let due = self.with(|s| store::due_recipients(s.db.connection(), now_millis())).unwrap_or_default();
        futures_util::future::join_all(due.into_iter().map(|recipient| self.flush_recipient(recipient))).await;
    }

    // ── Sending ──────────────────────────────────────────────────────────────────────────────

    async fn send_loop(&self) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            if *stop.borrow() {
                return;
            }
            self.flush().await;
            let wait = self
                .with(|s| store::next_due_at(s.db.connection()))
                .ok()
                .flatten()
                .map(|due| Duration::from_millis(u64::try_from(due.saturating_sub(now_millis())).unwrap_or(0)))
                .map_or(MAX_IDLE_WAIT, |d| d.clamp(Duration::from_millis(50), MAX_IDLE_WAIT));
            tokio::select! {
                () = self.inner.wake.notified() => {}
                () = tokio::time::sleep(wait) => {}
                _ = stop.changed() => {}
            }
        }
    }

    async fn flush_recipient(&self, recipient: OnionAddress) {
        // One connection per recipient at a time, so their messages stay in order.
        if !lock(&self.inner.busy).insert(recipient) {
            return;
        }
        let outcome = self.deliver_or_relay(recipient).await;
        lock(&self.inner.busy).remove(&recipient);
        let pause = match outcome {
            Ok(()) => return,
            Err(Stop::Hold) => {
                crate::diag::note("Holding messages until a changed safety number is accepted");
                HOLD_RETRY_MILLIS
            }
            Err(Stop::Later) => {
                let attempts = self.with(|s| store::attempts(s.db.connection(), &recipient)).unwrap_or(0);
                let pause = backoff_millis(attempts);
                crate::diag::note(format!("A device couldn't be reached; trying again in {} s", pause / 1000));
                pause
            }
        };
        let _ = self.with(|s| store::postpone(s.db.connection(), &recipient, now_millis().saturating_add(pause)));
    }

    async fn deliver_all(&self, recipient: OnionAddress) -> Result<(), Stop> {
        let mut stream =
            timeout(CONNECT_TIMEOUT, self.inner.transport.connect(recipient)).await.map_err(|_| Stop::Later)??;
        // Reached directly: a good moment to give it a mailbox, if it is due one.
        let _ = self.with(|s| mailbox::offer(s.db.connection(), &s.me, &recipient, now_millis()));
        let mut resets = 0u8;
        loop {
            let ready =
                self.with(|s| Sessions::new(&s.db, &s.account).has_session(&recipient)).map_err(|_| Stop::Later)?;
            if !ready {
                send(&mut stream, frame::Kind::BundleRequest(proto::BundleRequest {})).await?;
                let Some(frame::Kind::Bundle(bundle)) = receive(&mut stream).await? else {
                    return Err(Stop::Later);
                };
                self.begin_session(&recipient, &bundle)?;
            }
            let Some(item) =
                self.with(|s| store::next_outgoing(s.db.connection(), &recipient)).map_err(|_| Stop::Later)?
            else {
                return Ok(());
            };
            if item.kind == store::OUTBOX_BLOB {
                self.upload(&mut stream, &item).await?;
                continue;
            }
            let deliver = self.seal(&recipient, &item)?;
            send(&mut stream, frame::Kind::Deliver(deliver)).await?;
            let Some(frame::Kind::Ack(ack)) = receive(&mut stream).await? else {
                return Err(Stop::Later);
            };
            match AckStatus::try_from(ack.status).unwrap_or(AckStatus::Unknown) {
                AckStatus::Stored => {
                    self.finish(&item, MessageState::Sent)?;
                    resets = 0;
                }
                AckStatus::Reset => {
                    // Their session with us is gone, or ours with them is one they can't follow.
                    // Start over with a fresh handshake, once. If even that is turned away, this
                    // item can't be delivered, and it must not hold up what is behind it.
                    resets = resets.saturating_add(1);
                    if resets > 1 {
                        self.finish(&item, MessageState::Failed)?;
                        resets = 0;
                    }
                    self.with(|s| Sessions::new(&s.db, &s.account).forget(&recipient)).map_err(|_| Stop::Later)?;
                }
                AckStatus::Rejected => self.finish(&item, MessageState::Failed)?,
                // They couldn't store it just now, or answered in a way this version doesn't
                // know. Nothing is lost: it stays queued and is tried again later.
                AckStatus::Unknown => return Err(Stop::Later),
            }
        }
    }

    fn begin_session(&self, recipient: &OnionAddress, bundle: &[u8]) -> Result<(), Stop> {
        let outcome = self.with(|s| {
            let contact = store::contact_by_address(s.db.connection(), recipient).ok().flatten();
            let begun = Sessions::new(&s.db, &s.account).begin(recipient, bundle, None);
            (begun, contact)
        });
        match outcome {
            (Ok(()), _) => Ok(()),
            (Err(SessionError::IdentityChanged), contact) => {
                if let Some(contact) = contact {
                    self.emit(Event::IdentityChanged { contact: contact.id });
                }
                Err(Stop::Hold)
            }
            (Err(_), _) => Err(Stop::Later),
        }
    }

    /// Encrypts an outbox item for `recipient`.
    fn seal(&self, recipient: &OnionAddress, item: &store::Outgoing) -> Result<proto::Deliver, Stop> {
        self.with(|s| {
            let sealed = Sessions::new(&s.db, &s.account).encrypt(recipient, &item.payload).map_err(|_| Stop::Later)?;
            let handshake = sealed.kind == SealedKind::Handshake;
            Ok(proto::Deliver {
                sender: s.account.address().public_key_bytes().to_vec(),
                handshake,
                ciphertext: sealed.bytes,
                certificate: if handshake { s.account.certificate().to_vec() } else { Vec::new() },
            })
        })
    }

    /// Sends an attachment's ciphertext, from wherever the receiver says it has got to.
    async fn upload(&self, stream: &mut T::Stream, item: &store::Outgoing) -> Result<(), Stop> {
        let done = || self.with(|s| store::dequeue(s.db.connection(), item.id)).map_err(|_| Stop::Later);
        let parsed = item.payload.split_at_checked(blob::DIGEST_LEN).and_then(|(digest, size)| {
            Some((<[u8; blob::DIGEST_LEN]>::try_from(digest).ok()?, u64::from_be_bytes(size.try_into().ok()?)))
        });
        let Some((digest, size)) = parsed else { return done() };
        // The message was deleted before its file went out: nothing to send any more.
        if !self.inner.blobs.has(&digest) {
            return done();
        }
        send(stream, frame::Kind::BlobOffer(proto::BlobOffer { digest: digest.to_vec(), size })).await?;
        let Some(frame::Kind::BlobWant(want)) = receive(stream).await? else {
            return Err(Stop::Later);
        };
        let mut offset = match proto::BlobAnswer::try_from(want.answer).unwrap_or(proto::BlobAnswer::Unknown) {
            proto::BlobAnswer::Have | proto::BlobAnswer::Refuse => return done(),
            proto::BlobAnswer::Unknown => return Err(Stop::Later),
            proto::BlobAnswer::Send if want.offset >= size => return Err(Stop::Later),
            proto::BlobAnswer::Send => want.offset,
        };
        loop {
            let data = match self.inner.blobs.read_at(&digest, offset, UPLOAD_CHUNK) {
                Ok(data) if !data.is_empty() => data,
                Ok(_) => return Err(Stop::Later),
                Err(BlobError::Missing) => return done(),
                Err(_) => return Err(Stop::Later),
            };
            offset = offset.saturating_add(data.len() as u64);
            let last = offset >= size;
            send(stream, frame::Kind::BlobChunk(proto::BlobChunk { data, last })).await?;
            if last {
                break;
            }
        }
        match receive(stream).await? {
            Some(frame::Kind::BlobDone(result)) if result.ok => done(),
            // It didn't arrive whole. What they kept, if anything, they will say next time.
            _ => Err(Stop::Later),
        }
    }

    /// Takes a delivered (or refused) item out of the outbox and moves its message on.
    fn finish(&self, item: &store::Outgoing, state: MessageState) -> Result<(), Stop> {
        let changed = self
            .with(|s| {
                let tx = s.db.connection().unchecked_transaction()?;
                store::dequeue(&tx, item.id)?;
                let mut changed = None;
                if let Some(message) = item.message {
                    // Only a message still waiting moves; one already read stays read. In a group,
                    // one member taking it is enough to call it sent, even if another refused it.
                    let moved = tx.execute(
                        "UPDATE messages SET state = ?2 WHERE id = ?1 AND (state IN (?3, ?6) OR (?2 = ?4 AND state = ?5))",
                        rusqlite::params![
                            message,
                            state as i64,
                            MessageState::Queued as i64,
                            MessageState::Sent as i64,
                            MessageState::Failed as i64,
                            MessageState::Relayed as i64
                        ],
                    )?;
                    if moved > 0 {
                        if state == MessageState::Sent {
                            store::start_expiry(&tx, message, now_millis())?;
                        }
                        changed = Some(message);
                    }
                }
                tx.commit()?;
                Ok::<_, rusqlite::Error>(changed)
            })
            .map_err(|_| Stop::Later)?;
        if let Some(message) = changed {
            self.emit(Event::MessageChanged { message, state });
        }
        Ok(())
    }

    // ── Receiving ────────────────────────────────────────────────────────────────────────────

    async fn accept_loop(&self) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            let stream = tokio::select! {
                accepted = self.inner.transport.accept() => match accepted {
                    Ok(stream) => stream,
                    Err(_) => return,
                },
                _ = stop.changed() => return,
            };
            let engine = self.clone();
            tokio::spawn(async move { engine.serve(stream).await });
        }
    }

    /// Serves one incoming connection until it closes, goes quiet, or says something that isn't
    /// the protocol.
    async fn serve(&self, mut stream: T::Stream) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            // A connection must not outlive the engine: it would keep the database and Tor open
            // after the app has locked.
            let bytes = tokio::select! {
                read = timeout(IDLE_TIMEOUT, wire::read_frame(&mut stream)) => match read {
                    Ok(Ok(bytes)) => bytes,
                    _ => return,
                },
                _ = stop.changed() => return,
            };
            if *stop.borrow() {
                return;
            }
            let reply = match Frame::decode(bytes.as_slice()).ok().and_then(|f| f.kind) {
                Some(frame::Kind::BundleRequest(_)) => match self.with(|s| Sessions::new(&s.db, &s.account).bundle()) {
                    Ok(bundle) => frame::Kind::Bundle(bundle),
                    Err(_) => return,
                },
                Some(frame::Kind::Deliver(deliver)) => {
                    frame::Kind::Ack(proto::Ack { status: self.receive(&deliver) as i32 })
                }
                Some(frame::Kind::BlobOffer(offer)) => match self.receive_blob(&mut stream, &offer).await {
                    Ok(reply) => reply,
                    Err(_) => return,
                },
                // From here on, the connection is the call's.
                Some(frame::Kind::CallOpen(offer)) => {
                    self.take_call(stream, offer).await;
                    return;
                }
                _ => return,
            };
            if send(&mut stream, reply).await.is_err() {
                return;
            }
        }
    }

    /// Answers an offered ciphertext and, if it is wanted, receives it. Only a ciphertext that a
    /// stored message from an accepted contact is waiting for is taken, and only up to the
    /// size that message declared, so nobody can fill the disk.
    async fn receive_blob(&self, stream: &mut T::Stream, offer: &proto::BlobOffer) -> Result<frame::Kind, WireError> {
        let answer = |answer: proto::BlobAnswer, offset: u64| {
            frame::Kind::BlobWant(proto::BlobWant { answer: answer as i32, offset })
        };
        let Ok(digest) = <[u8; blob::DIGEST_LEN]>::try_from(offer.digest.as_slice()) else {
            return Ok(answer(proto::BlobAnswer::Refuse, 0));
        };
        let size = offer.size;
        let (plan, events) = self.with(|s| {
            let conn = s.db.connection();
            let expected = store::expected_blobs(conn, &digest).unwrap_or_default();
            let (wanted, unwanted): (Vec<_>, Vec<_>) =
                expected.into_iter().partition(|e| e.welcome && e.cipher_size == size);
            let mut events = Vec::new();
            for refused in &unwanted {
                let _ = store::set_attachment_state(conn, refused.message, AttachmentState::Unavailable);
                events.push(Event::AttachmentChanged { message: refused.message });
            }
            if wanted.is_empty() {
                return (None, events);
            }
            if self.inner.blobs.has(&digest) {
                for arrived in &wanted {
                    let _ = store::set_attachment_state(conn, arrived.message, AttachmentState::Here);
                    events.push(Event::AttachmentChanged { message: arrived.message });
                }
                return (Some(None), events);
            }
            let mut offset = self.inner.blobs.partial_len(&digest);
            if offset >= size {
                self.inner.blobs.discard_partial(&digest);
                offset = 0;
            }
            (Some(Some(offset)), events)
        });
        for event in events {
            self.emit(event);
        }
        let mut offset = match plan {
            None => return Ok(answer(proto::BlobAnswer::Refuse, 0)),
            Some(None) => return Ok(answer(proto::BlobAnswer::Have, 0)),
            Some(Some(offset)) => offset,
        };
        send(stream, answer(proto::BlobAnswer::Send, offset)).await?;
        loop {
            let Some(frame::Kind::BlobChunk(chunk)) = receive(stream).await? else {
                return Err(WireError::Malformed);
            };
            let end = offset.saturating_add(chunk.data.len() as u64);
            if chunk.data.is_empty()
                || end > size
                || self.inner.blobs.append_partial(&digest, offset, &chunk.data).is_err()
            {
                // Not what was offered. Throw it away; the sender starts over another time.
                self.inner.blobs.discard_partial(&digest);
                return Err(WireError::Malformed);
            }
            offset = end;
            if chunk.last {
                break;
            }
        }
        let ok = offset == size && self.inner.blobs.finish_partial(&digest, size).is_ok();
        if ok {
            let arrived = self.with(|s| {
                let conn = s.db.connection();
                let expected = store::expected_blobs(conn, &digest).unwrap_or_default();
                for e in &expected {
                    let _ = store::set_attachment_state(conn, e.message, AttachmentState::Here);
                }
                expected
            });
            for e in arrived {
                self.emit(Event::AttachmentChanged { message: e.message });
            }
        }
        Ok(frame::Kind::BlobDone(proto::BlobDone { ok }))
    }

    /// Decrypts and stores one delivery, and says what became of it.
    fn receive(&self, deliver: &proto::Deliver) -> AckStatus {
        let Ok(sender) = OnionAddress::from_public_key_bytes(&deliver.sender) else {
            return AckStatus::Rejected;
        };
        if sender == self.inner.address {
            return AckStatus::Rejected;
        }
        let sealed = Sealed {
            kind: if deliver.handshake { SealedKind::Handshake } else { SealedKind::Message },
            bytes: deliver.ciphertext.clone(),
        };
        let (status, events) = self.with(|s| {
            let own = s.me.is_own(&sender);
            let contact = if own {
                Ok(None)
            } else {
                // A contact writes from their main device or from one of their linked ones.
                let conn = s.db.connection();
                match store::contact_by_address(conn, &sender) {
                    Ok(None) => store::contact_by_device(conn, &sender),
                    found => found,
                }
            };
            let contact = match contact {
                Ok(contact) => contact,
                Err(_) => return (AckStatus::Unknown, Vec::new()),
            };
            // A blocked sender is told "stored" like anyone else, and nothing is kept: they
            // can't tell they are blocked. Their message isn't even decrypted.
            if contact.as_ref().is_some_and(|c| c.blocked) {
                return (AckStatus::Stored, Vec::new());
            }
            let certificate = deliver.handshake.then_some(deliver.certificate.as_slice());
            let decrypted = Sessions::new(&s.db, &s.account).decrypt(&sender, &sealed, certificate);
            match decrypted {
                Ok(plain) => {
                    let from = Sender { device: sender, account: contact.as_ref().map_or(sender, |c| c.address), own };
                    let outcome = match s.me.standing {
                        // Waiting to be linked: nothing but the provisioning is taken.
                        Standing::Waiting => take_provision(s, &sender, &plain),
                        _ => match link_accept_in(&plain) {
                            Some(accept) => take_link_accept(s, &sender, &accept),
                            None => apply(s.db.connection(), &self.inner.blobs, &s.me, &from, contact, &plain),
                        },
                    };
                    match outcome {
                        Ok(events) => {
                            if events.contains(&Event::DevicesChanged)
                                && let Ok(me) = Me::load(&s.db, self.inner.address)
                            {
                                s.me = me;
                            }
                            (AckStatus::Stored, events)
                        }
                        // Not stored, so not acknowledged: the sender will try again.
                        Err(_) => (AckStatus::Unknown, Vec::new()),
                    }
                }
                Err(SessionError::Duplicate) => (AckStatus::Stored, Vec::new()),
                Err(SessionError::IdentityChanged) => {
                    let events = contact.map(|c| vec![Event::IdentityChanged { contact: c.id }]).unwrap_or_default();
                    (AckStatus::Rejected, events)
                }
                // No session this fits, or a handshake seen before (the sender is still opening
                // with one we no longer have the session for): ask for a fresh start. The
                // sender does that once per item, so this can't go round in circles.
                Err(SessionError::NoSession | SessionError::Invalid) => (AckStatus::Reset, Vec::new()),
                Err(SessionError::Storage(_)) => (AckStatus::Unknown, Vec::new()),
                Err(_) => (AckStatus::Rejected, Vec::new()),
            }
        });
        if events.contains(&Event::WipeRequested) {
            self.inner.wipe_requested.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if status == AckStatus::Stored {
            // Taking something in can queue an answer: a device list, a link's consent.
            self.inner.wake.notify_one();
            self.offer_to(&sender);
        }
        for event in events {
            self.emit(event);
        }
        status
    }

    // ── Plumbing ─────────────────────────────────────────────────────────────────────────────

    fn with<R>(&self, work: impl FnOnce(&mut State) -> R) -> R {
        work(&mut lock(&self.inner.state))
    }

    fn emit(&self, event: Event) {
        // Nobody listening is not an error.
        let _ = self.inner.events.send(event);
    }
}

/// Who a delivery came from.
#[derive(Debug, Clone, Copy)]
struct Sender {
    /// The device that sent it.
    device: OnionAddress,
    /// The account it belongs to, as far as is known: the contact's address, or the device's
    /// own for someone unknown.
    account: OnionAddress,
    /// True if it is another device of this account.
    own: bool,
}

/// Stores what a decrypted delivery contains. All or nothing.
fn apply(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    me: &Me,
    from: &Sender,
    contact: Option<Contact>,
    plain: &[u8],
) -> Result<Vec<Event>, EngineError> {
    let Ok(content) = Content::decode(plain) else {
        // Decrypted but unreadable: a newer version's content. Acknowledged and ignored.
        return Ok(Vec::new());
    };
    let now = now_millis();
    let tx = conn.unchecked_transaction()?;
    let mut events = Vec::new();
    if let Some(content::Kind::NostrInbox(inbox)) = &content.kind {
        if from.own || contact.as_ref().is_some_and(|c| c.accepted && !c.blocked) {
            mailbox::take_inbox(&tx, &from.device, inbox)?;
        }
        tx.commit()?;
        return Ok(events);
    }
    // Only contacts may write: anyone else is dropped unread, and told it was stored.
    if !from.own && presence::allowlist_on(&tx) && !presence::may_write(&tx, contact.as_ref())? {
        crate::diag::note("Dropped something from someone who isn't a contact");
        tx.commit()?;
        return Ok(events);
    }
    match &content.kind {
        Some(content::Kind::Cover(_)) => {
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::Online(_)) => {
            if let Some(contact) = contact.as_ref().filter(|c| c.accepted && !c.blocked && !from.own) {
                presence::take_online(&tx, contact, now)?;
                events.push(Event::ContactOnline);
            }
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::GroupPicture(picture)) => {
            everyday::take_group_picture(&tx, from.own, contact.as_ref(), picture, &mut events)?;
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::Wipe(_)) => {
            if wipe::honoured(from, contact.as_ref()) {
                events.push(Event::WipeRequested);
            }
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::WipeNomination(nomination)) => {
            if !from.own {
                wipe::take_nomination(&tx, contact.as_ref(), nomination, &mut events)?;
            }
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::Delete(delete)) => {
            let writer = if from.own { None } else { contact.as_ref().filter(|c| !c.blocked).map(|c| c.id) };
            if from.own || writer.is_some() {
                everyday::take_delete(&tx, writer, delete, &mut events)?;
            }
            tx.commit()?;
            return Ok(events);
        }
        Some(content::Kind::Picture(picture)) => {
            if from.own {
                everyday::take_own_picture(&tx, picture, &mut events)?;
            } else {
                everyday::take_picture(&tx, contact.as_ref(), picture, &mut events)?;
            }
            tx.commit()?;
            return Ok(events);
        }
        _ => {}
    }
    if let Some(content::Kind::CallPermission(permission)) = &content.kind {
        if !from.own {
            consent::take(&tx, from, contact.as_ref(), permission, &mut events)?;
        }
        tx.commit()?;
        return Ok(events);
    }
    if from.own {
        apply_own(&tx, blobs, me, content.kind, now, &mut events)?;
        tx.commit()?;
        return Ok(events);
    }
    let sender = &from.account;
    match content.kind {
        Some(content::Kind::Text(text)) => {
            let Ok(wire_id) = <[u8; 16]>::try_from(text.id.as_slice()) else {
                return Ok(Vec::new());
            };
            if text.body.len() > MAX_TEXT_BYTES || text.body.trim().is_empty() {
                return Ok(Vec::new());
            }
            let Some((conversation, contact)) =
                incoming_chat(&tx, sender, contact, &text.group_id, &text.sender_name, now, &mut events)?
            else {
                return Ok(Vec::new());
            };
            let stored = store::insert_message(
                &tx,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: Some(contact),
                    body: &text.body,
                    // A sender's clock can't put a message in the future.
                    sent_at: i64::try_from(text.sent_at).unwrap_or(now).min(now),
                    received_at: Some(now),
                    state: MessageState::Received,
                    expire_secs: text.expire_secs.min(MAX_EXPIRE_SECS),
                    has_attachment: false,
                },
            )?;
            if let Some(message) = stored {
                if let Ok(answered) = <[u8; 16]>::try_from(text.reply_to.as_slice()) {
                    store::set_reply_to(&tx, message, &answered)?;
                }
                events.push(Event::MessageReceived { conversation, message });
            }
        }
        Some(content::Kind::File(file)) => {
            let (Ok(wire_id), Ok(key), Ok(digest)) = (
                <[u8; 16]>::try_from(file.id.as_slice()),
                <[u8; 32]>::try_from(file.key.as_slice()),
                <[u8; 32]>::try_from(file.digest.as_slice()),
            ) else {
                return Ok(Vec::new());
            };
            if file.size > MAX_ATTACHMENT_BYTES || file.caption.len() > MAX_TEXT_BYTES {
                return Ok(Vec::new());
            }
            let Some((conversation, contact)) =
                incoming_chat(&tx, sender, contact, &file.group_id, &file.sender_name, now, &mut events)?
            else {
                return Ok(Vec::new());
            };
            let stored = store::insert_message(
                &tx,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: Some(contact),
                    body: &file.caption,
                    sent_at: i64::try_from(file.sent_at).unwrap_or(now).min(now),
                    received_at: Some(now),
                    state: MessageState::Received,
                    expire_secs: file.expire_secs.min(MAX_EXPIRE_SECS),
                    has_attachment: true,
                },
            )?;
            if let Some(message) = stored {
                store::insert_attachment(
                    &tx,
                    message,
                    &Attachment {
                        kind: received_kind(&file),
                        name: clean_file_name(&file.name),
                        mime: clean_mime(&file.mime),
                        size: file.size,
                        // Computed here, not taken from the sender: the size we will accept.
                        cipher_size: blob::cipher_size(file.size),
                        key,
                        digest,
                        duration_ms: file.duration_ms,
                        // The same file sent twice is already here.
                        state: if blobs.has(&digest) { AttachmentState::Here } else { AttachmentState::Transferring },
                    },
                )?;
                if let Ok(answered) = <[u8; 16]>::try_from(file.reply_to.as_slice()) {
                    store::set_reply_to(&tx, message, &answered)?;
                }
                events.push(Event::MessageReceived { conversation, message });
            }
        }
        Some(content::Kind::Read(read)) => {
            if let Some(contact) = contact {
                let conversation = store::conversation_of(&tx, contact.id)?;
                for wire_id in read.ids.iter().take(MAX_READ_IDS) {
                    // Only our own messages, in the chat with whoever sent the receipt.
                    let message: Option<Id> = tx
                        .query_row(
                            "SELECT id FROM messages
                             WHERE wire_id = ?1 AND conversation_id = ?2 AND sender_id IS NULL AND state IN (?3, ?4, ?5)",
                            rusqlite::params![
                                wire_id,
                                conversation,
                                MessageState::Queued as i64,
                                MessageState::Sent as i64,
                                MessageState::Relayed as i64
                            ],
                            |r| r.get(0),
                        )
                        .ok();
                    if let Some(message) = message {
                        store::set_message_state(&tx, message, MessageState::Read)?;
                        store::start_expiry(&tx, message, now)?;
                        events.push(Event::MessageChanged { message, state: MessageState::Read });
                    }
                }
            }
        }
        Some(content::Kind::Timer(timer)) => {
            let target = match contact {
                Some(contact) if timer.group_id.is_empty() => {
                    if contact.accepted {
                        Some(store::conversation_of(&tx, contact.id)?)
                    } else {
                        None
                    }
                }
                Some(contact) => member_of(&tx, &contact, &timer.group_id)?,
                None => None,
            };
            if let Some(conversation) = target {
                store::set_disappear_secs(&tx, conversation, timer.expire_secs.min(MAX_EXPIRE_SECS))?;
                events.push(Event::TimerChanged { conversation });
            }
        }
        Some(content::Kind::GroupUpdate(update)) => {
            apply_group_update(&tx, &me.account, sender, contact, false, &update, now, &mut events)?;
            // New people in a group with this account learn where else it is, so what they
            // write reaches every device of it.
            for event in &events {
                if let Event::GroupChanged { conversation } = event {
                    introduce_to_members(&tx, me, *conversation, now)?;
                }
            }
        }
        Some(content::Kind::GroupLeave(goodbye)) => {
            if let Some(contact) = contact {
                apply_group_leave(&tx, &me.account, &contact, &goodbye.group_id, now, &mut events)?;
            }
        }
        Some(content::Kind::DeviceList(list)) => apply_device_list(&tx, from, contact, &list, now)?,
        // Meant for an account's own devices, or for linking: not taken from anyone else.
        Some(
            content::Kind::Provision(_)
            | content::Kind::LinkAccept(_)
            | content::Kind::Transcript(_)
            | content::Kind::ReadSync(_)
            | content::Kind::ContactSync(_)
            | content::Kind::ProfileSync(_)
            // A call offer only counts inside the call's own connection.
            | content::Kind::CallOffer(_)
            // Taken before anything else, above.
            | content::Kind::NostrInbox(_)
            | content::Kind::CallPermission(_)
            | content::Kind::Wipe(_)
            | content::Kind::WipeNomination(_)
            | content::Kind::Delete(_)
            | content::Kind::Picture(_)
            | content::Kind::Online(_)
            | content::Kind::Cover(_)
            | content::Kind::GroupPicture(_),
        )
        | None => {}
    }
    tx.commit()?;
    Ok(events)
}

/// Writes a setting inside a transaction.
fn put_setting(conn: &rusqlite::Connection, key: &str, value: &[u8]) -> Result<(), EngineError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![key, value],
    )?;
    Ok(())
}

/// Removes a setting inside a transaction.
fn drop_setting(conn: &rusqlite::Connection, key: &str) -> Result<(), EngineError> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// Takes in what another device of this account sends: copies of what it sent and read,
/// changes to contacts, groups and the name, and the account's device list.
fn apply_own(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    me: &Me,
    kind: Option<content::Kind>,
    now: i64,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    match kind {
        Some(content::Kind::Transcript(copy)) => apply_transcript(conn, blobs, &copy, now, events)?,
        Some(content::Kind::ReadSync(read)) => {
            for wire_id in read.ids.iter().take(MAX_READ_IDS) {
                let unread: Vec<Id> = conn
                    .prepare("SELECT id FROM messages WHERE wire_id = ?1 AND sender_id IS NOT NULL AND state = ?2")?
                    .query_map(rusqlite::params![wire_id, MessageState::Received as i64], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for message in unread {
                    store::set_message_state(conn, message, MessageState::Seen)?;
                    store::start_expiry(conn, message, now)?;
                    events.push(Event::MessageChanged { message, state: MessageState::Seen });
                }
            }
        }
        Some(content::Kind::ContactSync(sync)) => {
            apply_contact_sync(conn, &sync, now)?;
            events.push(Event::ContactsChanged);
        }
        Some(content::Kind::ProfileSync(profile)) => {
            if let Some(name) = clean_name(&profile.name) {
                put_setting(conn, SETTING_NAME, name.as_bytes())?;
            }
        }
        Some(content::Kind::GroupUpdate(update)) => {
            apply_group_update(conn, &me.account, &me.account, None, true, &update, now, events)?;
        }
        Some(content::Kind::GroupLeave(goodbye)) => {
            if let Some(group) = store::group_by_wire_id(conn, &goodbye.group_id)?
                && !group.left
            {
                store::set_group_left(conn, group.conversation, true)?;
                notice(conn, group.conversation, None, NoticeKind::Left, String::new(), now)?;
                events.push(Event::GroupChanged { conversation: group.conversation });
            }
        }
        Some(content::Kind::DeviceList(list)) => {
            let Some(checked) = Verified::check(&list) else { return Ok(()) };
            if checked.account != me.account || checked.revision <= me.revision() {
                return Ok(());
            }
            put_setting(conn, devices::SETTING_LIST, &list.encode_to_vec())?;
            if me.device != me.account {
                if checked.devices.contains(&me.device) {
                    put_setting(conn, devices::SETTING_JOINED, &[1])?;
                } else if conn
                    .query_row("SELECT 1 FROM settings WHERE key = ?1", [devices::SETTING_JOINED], |_| Ok(()))
                    .is_ok()
                {
                    // It was in the list, and now isn't: the main device has unlinked it.
                    put_setting(conn, devices::SETTING_UNLINKED, &[1])?;
                }
            }
            events.push(Event::DevicesChanged);
        }
        _ => {}
    }
    Ok(())
}

/// Stores a copy of something this account sent from another of its devices, as sent.
fn apply_transcript(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    copy: &proto::Transcript,
    now: i64,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Ok(inner) = Content::decode(copy.content.as_slice()) else { return Ok(()) };
    let chat = |group_id: &[u8]| -> Result<Option<Id>, EngineError> {
        if copy.peer.is_empty() {
            return Ok(store::group_by_wire_id(conn, group_id)?.filter(|g| !g.left).map(|g| g.conversation));
        }
        let Ok(peer) = OnionAddress::from_public_key_bytes(&copy.peer) else { return Ok(None) };
        match store::contact_by_address(conn, &peer)? {
            Some(contact) => Ok(Some(store::conversation_of(conn, contact.id)?)),
            None => Ok(None),
        }
    };
    let sent = |at: u64| i64::try_from(at).unwrap_or(now).min(now);
    match inner.kind {
        Some(content::Kind::Text(text)) => {
            let Ok(wire_id) = <[u8; 16]>::try_from(text.id.as_slice()) else { return Ok(()) };
            if text.body.len() > MAX_TEXT_BYTES || text.body.trim().is_empty() {
                return Ok(());
            }
            let Some(conversation) = chat(&text.group_id)? else { return Ok(()) };
            let stored = store::insert_message(
                conn,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: None,
                    body: &text.body,
                    sent_at: sent(text.sent_at),
                    received_at: None,
                    state: MessageState::Sent,
                    expire_secs: text.expire_secs.min(MAX_EXPIRE_SECS),
                    has_attachment: false,
                },
            )?;
            if let Some(message) = stored {
                if let Ok(answered) = <[u8; 16]>::try_from(text.reply_to.as_slice()) {
                    store::set_reply_to(conn, message, &answered)?;
                }
                store::start_expiry(conn, message, now)?;
                events.push(Event::Synced { conversation });
            }
        }
        Some(content::Kind::File(file)) => {
            let (Ok(wire_id), Ok(key), Ok(digest)) = (
                <[u8; 16]>::try_from(file.id.as_slice()),
                <[u8; 32]>::try_from(file.key.as_slice()),
                <[u8; 32]>::try_from(file.digest.as_slice()),
            ) else {
                return Ok(());
            };
            if file.size > MAX_ATTACHMENT_BYTES || file.caption.len() > MAX_TEXT_BYTES {
                return Ok(());
            }
            let Some(conversation) = chat(&file.group_id)? else { return Ok(()) };
            let stored = store::insert_message(
                conn,
                &NewMessage {
                    conversation,
                    wire_id: &wire_id,
                    sender: None,
                    body: &file.caption,
                    sent_at: sent(file.sent_at),
                    received_at: None,
                    state: MessageState::Sent,
                    expire_secs: file.expire_secs.min(MAX_EXPIRE_SECS),
                    has_attachment: true,
                },
            )?;
            if let Some(message) = stored {
                store::insert_attachment(
                    conn,
                    message,
                    &Attachment {
                        kind: received_kind(&file),
                        name: clean_file_name(&file.name),
                        mime: clean_mime(&file.mime),
                        size: file.size,
                        cipher_size: blob::cipher_size(file.size),
                        key,
                        digest,
                        duration_ms: file.duration_ms,
                        state: if blobs.has(&digest) { AttachmentState::Here } else { AttachmentState::Transferring },
                    },
                )?;
                if let Ok(answered) = <[u8; 16]>::try_from(file.reply_to.as_slice()) {
                    store::set_reply_to(conn, message, &answered)?;
                }
                store::start_expiry(conn, message, now)?;
                events.push(Event::Synced { conversation });
            }
        }
        Some(content::Kind::Timer(timer)) => {
            if let Some(conversation) = chat(&timer.group_id)? {
                store::set_disappear_secs(conn, conversation, timer.expire_secs.min(MAX_EXPIRE_SECS))?;
                events.push(Event::TimerChanged { conversation });
            }
        }
        _ => {}
    }
    Ok(())
}

/// Takes in a contact as another device of this account has it.
fn apply_contact_sync(conn: &rusqlite::Connection, sync: &proto::ContactSync, now: i64) -> Result<(), EngineError> {
    let Ok(address) = OnionAddress::from_public_key_bytes(&sync.address) else { return Ok(()) };
    let existing = store::contact_by_address(conn, &address)?;
    if sync.deleted {
        if let Some(found) = existing {
            forget_contact(conn, &found)?;
        }
        return Ok(());
    }
    let Some(name) = clean_name(&sync.name) else { return Ok(()) };
    let key = (!sync.identity_key.is_empty() && IdentityKey::decode(&sync.identity_key).is_ok())
        .then_some(sync.identity_key.as_slice());
    let id = match existing {
        Some(found) => {
            store::rename_contact(conn, found.id, &name)?;
            conn.execute(
                "UPDATE contacts SET accepted = ?2 WHERE id = ?1",
                rusqlite::params![found.id, sync.accepted],
            )?;
            found.id
        }
        None => store::insert_contact(conn, &address, &name, key.filter(|_| sync.accepted), sync.accepted, now)?,
    };
    store::set_blocked(conn, id, sync.blocked)?;
    store::set_verified(conn, id, sync.verified)?;
    // Calls allowed on another device of this account: this one tells the contact too, with a
    // ring key of its own.
    let calls = sync.calls && sync.verified && sync.accepted && !sync.blocked;
    if let Some(found) = store::contact(conn, id)?
        && found.calls != calls
    {
        store::set_calls(conn, id, calls)?;
        consent::tell(conn, &Contact { calls, ..found }, now)?;
    }
    if let Some(key) = key {
        store::pin_identity_if_unknown(conn, &address, key)?;
    }
    if let Some(list) = &sync.devices
        && let Some(checked) = Verified::check(list)
        && checked.account == address
        && checked.revision > store::devices_revision(conn, id)?
    {
        store::set_contact_devices(conn, id, checked.revision, &list.encode_to_vec(), &checked.devices)?;
    }
    Ok(())
}

/// Takes in a contact's device list. It must be signed by their account, sent by one of the
/// devices on it, and newer than the one this device has. Someone unknown sending one becomes a
/// contact who isn't accepted, so that what their devices send next is known to be theirs.
fn apply_device_list(
    conn: &rusqlite::Connection,
    from: &Sender,
    contact: Option<Contact>,
    list: &proto::DeviceList,
    now: i64,
) -> Result<(), EngineError> {
    let Some(checked) = Verified::check(list) else { return Ok(()) };
    if !checked.includes(&from.device) {
        return Ok(());
    }
    let id = match contact {
        Some(contact) if contact.address == checked.account => contact.id,
        Some(_) => return Ok(()),
        None => store::ensure_contact(conn, &checked.account, &short_name(&checked.account), now)?,
    };
    if checked.revision > store::devices_revision(conn, id)? {
        store::set_contact_devices(conn, id, checked.revision, &list.encode_to_vec(), &checked.devices)?;
    }
    Ok(())
}

/// The consent a device being linked sends back, if this is one.
fn link_accept_in(plain: &[u8]) -> Option<proto::LinkAccept> {
    match Content::decode(plain).ok()?.kind {
        Some(content::Kind::LinkAccept(accept)) => Some(accept),
        _ => None,
    }
}

/// On a device waiting to be linked: takes in its provisioning, if it carries the secret from
/// this device's link code and comes from the main device of the account it names. The device
/// then belongs to that account, and sends back its consent.
fn take_provision(s: &mut State, sender: &OnionAddress, plain: &[u8]) -> Result<Vec<Event>, EngineError> {
    let Ok(Content { kind: Some(content::Kind::Provision(provision)) }) = Content::decode(plain) else {
        return Ok(Vec::new());
    };
    let Some(secret) = s.db.setting(devices::SETTING_LINK_SECRET)? else { return Ok(Vec::new()) };
    if !devices::same_secret(&secret, &provision.secret) {
        return Ok(Vec::new());
    }
    let Some(list) = provision.devices.as_ref().and_then(Verified::check) else { return Ok(Vec::new()) };
    let conn = s.db.connection();
    // The main device's identity is the one its session proved, with its certificate.
    if list.account != *sender
        || store::known_identity(conn, sender)?.as_deref() != Some(provision.account_identity.as_slice())
    {
        return Ok(Vec::new());
    }
    let now = now_millis();
    let tx = conn.unchecked_transaction()?;
    put_setting(&tx, devices::SETTING_ACCOUNT, sender.to_base32().as_bytes())?;
    put_setting(&tx, devices::SETTING_ACCOUNT_IDENTITY, &provision.account_identity)?;
    put_setting(&tx, devices::SETTING_LIST, &list.list.encode_to_vec())?;
    drop_setting(&tx, devices::SETTING_LINK_SECRET)?;
    if let Some(name) = clean_name(&provision.name) {
        put_setting(&tx, SETTING_NAME, name.as_bytes())?;
    }
    for contact in provision.contacts.iter().take(MAX_SNAPSHOT_CONTACTS) {
        if contact.address != sender.public_key_bytes() {
            apply_contact_sync(&tx, contact, now)?;
        }
    }
    for snapshot in provision.groups.iter().take(MAX_SNAPSHOT_GROUPS) {
        restore_group(&tx, sender, snapshot, now)?;
    }
    let consent = devices::endorse(s.account.onion_key(), sender);
    let accept = Content::of(content::Kind::LinkAccept(proto::LinkAccept { endorsement: consent }));
    store::enqueue(&tx, None, sender, &accept.encode_to_vec(), now)?;
    tx.commit()?;
    Ok(vec![Event::DevicesChanged, Event::ContactsChanged])
}

/// Makes a group from a snapshot, as it stands, without lines about how it got there.
fn restore_group(
    conn: &rusqlite::Connection,
    account: &OnionAddress,
    snapshot: &proto::GroupSnapshot,
    now: i64,
) -> Result<(), EngineError> {
    let Some(state) = &snapshot.state else { return Ok(()) };
    let Ok(group_id) = <[u8; 16]>::try_from(state.group_id.as_slice()) else { return Ok(()) };
    let Some(title) = clean_name(&state.name) else { return Ok(()) };
    if state.members.len() > MAX_GROUP_MEMBERS || store::group_by_wire_id(conn, &group_id)?.is_some() {
        return Ok(());
    }
    let mut listed = Vec::with_capacity(state.members.len());
    for member in &state.members {
        let Ok(address) = OnionAddress::from_public_key_bytes(&member.address) else { return Ok(()) };
        listed.push((address, member.name.clone()));
    }
    let admin = OnionAddress::from_public_key_bytes(&state.admin).ok();
    let conversation = store::insert_group(
        conn,
        &group_id,
        GroupState { title: &title, revision: state.revision, admin: admin.as_ref() },
        snapshot.accepted,
        now,
    )?;
    let ids = member_ids(conn, account, &listed, now)?;
    store::set_group_members(conn, conversation, &ids)?;
    store::set_group_left(conn, conversation, snapshot.left)?;
    Ok(())
}

/// On the main device: takes in the consent of the device being linked, adds it to the
/// account's list, and tells the account's devices and its contacts.
fn take_link_accept(
    s: &mut State,
    sender: &OnionAddress,
    accept: &proto::LinkAccept,
) -> Result<Vec<Event>, EngineError> {
    if s.me.standing != Standing::Main {
        return Ok(Vec::new());
    }
    let pending =
        s.db.setting(devices::SETTING_PENDING)?.and_then(|p| OnionAddress::parse(&String::from_utf8_lossy(&p)).ok());
    if pending != Some(*sender) {
        return Ok(Vec::new());
    }
    let mut entries = s.me.list.as_ref().map(|l| l.list.devices.clone()).unwrap_or_default();
    entries.retain(|e| e.address != sender.public_key_bytes());
    entries.push(proto::DeviceEntry {
        address: sender.public_key_bytes().to_vec(),
        endorsement: accept.endorsement.clone(),
    });
    let list = devices::sign_list(s.account.onion_key(), s.me.revision().saturating_add(1), entries);
    // A consent that doesn't check, or one device too many, makes a list that doesn't either.
    if Verified::check(&list).is_none() {
        return Ok(Vec::new());
    }
    let conn = s.db.connection();
    let tx = conn.unchecked_transaction()?;
    put_setting(&tx, devices::SETTING_LIST, &list.encode_to_vec())?;
    drop_setting(&tx, devices::SETTING_PENDING)?;
    tx.commit()?;
    s.me = Me::load(&s.db, s.me.device)?;
    announce_devices(s.db.connection(), &s.me, &[], now_millis())?;
    Ok(vec![Event::DevicesChanged])
}

/// Sends the account's device list to its other devices, to `also`, and to every accepted
/// contact and everyone in a group with this account. Others get it before the next thing
/// written to them.
fn announce_devices(conn: &rusqlite::Connection, me: &Me, also: &[OnionAddress], now: i64) -> Result<(), EngineError> {
    let Some(list) = &me.list else { return Ok(()) };
    let payload = Content::of(content::Kind::DeviceList(list.list.clone())).encode_to_vec();
    let tx = conn.unchecked_transaction()?;
    for device in me.others().iter().chain(also) {
        store::enqueue(&tx, None, device, &payload, now)?;
    }
    for contact in store::contacts(&tx)? {
        if contact.blocked || !(contact.accepted || store::known_from_groups(&tx, contact.id)?) {
            continue;
        }
        for target in store::contact_targets(&tx, &contact)? {
            store::enqueue(&tx, None, &target, &payload, now)?;
        }
        store::set_devices_sent(&tx, contact.id, list.revision)?;
    }
    tx.commit()?;
    Ok(())
}

/// The name this device goes by.
fn profile_name(conn: &rusqlite::Connection) -> String {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [SETTING_NAME], |r| r.get::<_, Vec<u8>>(0))
        .map(|v| String::from_utf8_lossy(&v).into_owned())
        .unwrap_or_default()
}

/// Who something written in `conversation` goes to, and the group it is, if it is one. Blocked
/// members of a group are left out.
fn recipients(
    conn: &rusqlite::Connection,
    me: &Me,
    conversation: Id,
) -> Result<(Vec<Contact>, Option<Group>), EngineError> {
    sendable(me)?;
    if let Some(group) = store::group_of(conn, conversation)? {
        if group.left {
            return Err(EngineError::Invalid("not in this group"));
        }
        let members = store::group_members(conn, conversation)?.into_iter().filter(|c| !c.blocked).collect();
        return Ok((members, Some(group)));
    }
    let contact = store::contact_of(conn, conversation)?.ok_or(EngineError::NotFound)?;
    let contact = store::contact(conn, contact)?.ok_or(EngineError::NotFound)?;
    Ok((vec![contact], None))
}

/// Writing in a chat is accepting it.
fn take_up(conn: &rusqlite::Connection, targets: &[Contact], group: Option<&Group>) -> Result<(), EngineError> {
    match group {
        Some(group) => store::set_group_accepted(conn, group.conversation)?,
        None => {
            for target in targets {
                store::set_accepted(conn, target.id)?;
            }
        }
    }
    Ok(())
}

/// Stores a line about a change to a chat. Returns its message id.
fn notice(
    conn: &rusqlite::Connection,
    conversation: Id,
    sender: Option<Id>,
    kind: NoticeKind,
    text: String,
    now: i64,
) -> Result<Id, EngineError> {
    let wire_id: [u8; 16] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
    Ok(store::insert_notice(conn, conversation, &wire_id, sender, &Notice { kind, text }, now)?)
}

/// Sends a group's state to its members, and to `removed` so they learn they are out.
fn publish_group(
    conn: &rusqlite::Connection,
    me: &Me,
    group: &Group,
    members: &[Contact],
    removed: &[Contact],
    now: i64,
) -> Result<(), EngineError> {
    // Only this device's own name goes out. What the user calls the others is theirs alone;
    // each member's own name reaches the rest with what that member writes.
    let mut list = vec![proto::Member { address: me.account.public_key_bytes().to_vec(), name: profile_name(conn) }];
    list.extend(
        members.iter().map(|c| proto::Member { address: c.address.public_key_bytes().to_vec(), name: String::new() }),
    );
    let content = Content::of(content::Kind::GroupUpdate(proto::GroupUpdate {
        group_id: group.group_id.to_vec(),
        name: group.title.clone(),
        members: list,
        revision: group.revision,
        admin: group.admin.map(|a| a.public_key_bytes().to_vec()).unwrap_or_default(),
    }));
    let payload = content.encode_to_vec();
    for contact in members.iter().chain(removed).filter(|c| !c.blocked) {
        deliver_to(conn, me, contact, None, &payload, now)?;
    }
    // The account's other devices take the same update as if from a member: they are one.
    to_own(conn, me, &payload, now)?;
    Ok(())
}

/// Leaves a group: says goodbye to everyone in it and marks it left. Nothing if already left.
fn leave(conn: &rusqlite::Connection, me: &Me, group: &Group, now: i64) -> Result<(), EngineError> {
    if group.left {
        return Ok(());
    }
    let content = Content::of(content::Kind::GroupLeave(proto::GroupLeave { group_id: group.group_id.to_vec() }));
    let payload = content.encode_to_vec();
    if me.can_send() {
        let members = store::group_members(conn, group.conversation)?;
        for member in members.iter().filter(|c| !c.blocked) {
            deliver_to(conn, me, member, None, &payload, now)?;
        }
        to_own(conn, me, &payload, now)?;
    }
    store::set_group_left(conn, group.conversation, true)?;
    notice(conn, group.conversation, None, NoticeKind::Left, String::new(), now)?;
    Ok(())
}

/// Refuses to send from a device that isn't (or is no longer) part of an account.
fn sendable(me: &Me) -> Result<(), EngineError> {
    match me.standing {
        Standing::Main | Standing::Linked => Ok(()),
        Standing::Waiting => Err(EngineError::Invalid("this device isn't linked yet")),
        Standing::Unlinked => Err(EngineError::Invalid("this device was unlinked")),
    }
}

/// Queues `payload` for every device of `contact`. Before the first thing after this account's
/// devices changed, they get the new list, so they know where else to write and whose
/// messages these are.
fn deliver_to(
    conn: &rusqlite::Connection,
    me: &Me,
    contact: &Contact,
    message: Option<Id>,
    payload: &[u8],
    now: i64,
) -> Result<(), EngineError> {
    let targets = store::contact_targets(conn, contact)?;
    if let Some(list) = &me.list
        && list.revision > store::devices_sent(conn, contact.id)?
    {
        let announce = Content::of(content::Kind::DeviceList(list.list.clone())).encode_to_vec();
        for target in &targets {
            store::enqueue(conn, None, target, &announce, now)?;
        }
        store::set_devices_sent(conn, contact.id, list.revision)?;
    }
    for target in &targets {
        store::enqueue(conn, message, target, payload, now)?;
    }
    Ok(())
}

/// Sends this account's device list to the members of a group who haven't had it yet.
fn introduce_to_members(conn: &rusqlite::Connection, me: &Me, conversation: Id, now: i64) -> Result<(), EngineError> {
    let Some(list) = me.list.as_ref().filter(|l| !l.devices.is_empty() && me.can_send()) else { return Ok(()) };
    let payload = Content::of(content::Kind::DeviceList(list.list.clone())).encode_to_vec();
    for member in store::group_members(conn, conversation)? {
        if member.blocked || store::devices_sent(conn, member.id)? >= list.revision {
            continue;
        }
        for target in store::contact_targets(conn, &member)? {
            store::enqueue(conn, None, &target, &payload, now)?;
        }
        store::set_devices_sent(conn, member.id, list.revision)?;
    }
    Ok(())
}

/// Queues `payload` for this account's other devices, if it has any.
fn to_own(conn: &rusqlite::Connection, me: &Me, payload: &[u8], now: i64) -> Result<(), EngineError> {
    for device in me.others() {
        store::enqueue(conn, None, &device, payload, now)?;
    }
    Ok(())
}

/// A copy of what was just sent, for this account's other devices.
fn transcript(targets: &[Contact], group: Option<&Group>, content: Vec<u8>) -> Vec<u8> {
    let peer = match (group, targets.first()) {
        (None, Some(contact)) => contact.address.public_key_bytes().to_vec(),
        _ => Vec::new(),
    };
    Content::of(content::Kind::Transcript(proto::Transcript { peer, content })).encode_to_vec()
}

/// A contact as this account's other devices should have it.
fn contact_sync(conn: &rusqlite::Connection, contact: &Contact) -> Result<proto::ContactSync, EngineError> {
    let identity_key = match &contact.pinned_key {
        Some(key) => key.clone(),
        None => store::known_identity(conn, &contact.address)?.unwrap_or_default(),
    };
    let devices =
        store::contact_device_list(conn, contact.id)?.and_then(|l| proto::DeviceList::decode(l.as_slice()).ok());
    Ok(proto::ContactSync {
        address: contact.address.public_key_bytes().to_vec(),
        name: contact.name.clone(),
        identity_key,
        accepted: contact.accepted,
        blocked: contact.blocked,
        verified: contact.verified,
        deleted: false,
        devices,
        calls: contact.calls,
    })
}

/// Deletes a contact here. Someone still in a group stays, as nobody in particular, so who
/// wrote what in the group stays right.
fn forget_contact(conn: &rusqlite::Connection, contact: &Contact) -> Result<(), EngineError> {
    if store::known_from_groups(conn, contact.id)? {
        let chat = store::conversation_of(conn, contact.id)?;
        store::clear_messages(conn, chat)?;
        conn.execute("UPDATE contacts SET accepted = 0, verified = 0 WHERE id = ?1", [contact.id])?;
    } else {
        let targets = store::contact_targets(conn, contact)?;
        for target in &targets {
            conn.execute("DELETE FROM outbox WHERE recipient = ?1", [target.to_base32()])?;
        }
        mailbox::forget(conn, &targets)?;
        consent::forget(conn, &targets)?;
        store::delete_contact(conn, contact.id)?;
    }
    Ok(())
}

/// Who may remove members once the admin has gone: the member with the lowest address. Every
/// member works it out the same way, so they agree without asking each other.
fn successor(candidates: impl Iterator<Item = OnionAddress>) -> Option<OnionAddress> {
    candidates.min_by(|a, b| a.public_key_bytes().cmp(b.public_key_bytes()))
}

/// The chat a received message belongs in and its sender's contact id, or `None` if it is to
/// be dropped: a group message from someone not in the group, or for a group this device isn't
/// in. A one-to-one message from someone new makes them a contact request.
fn incoming_chat(
    conn: &rusqlite::Connection,
    sender: &OnionAddress,
    contact: Option<Contact>,
    group_id: &[u8],
    sender_name: &str,
    now: i64,
    events: &mut Vec<Event>,
) -> Result<Option<(Id, Id)>, EngineError> {
    let own_name = clean_name(sender_name);
    let Some(contact) = contact else {
        if !group_id.is_empty() {
            return Ok(None);
        }
        let name = own_name.unwrap_or_else(|| short_name(sender));
        let id = store::insert_contact(conn, sender, &name, None, false, now)?;
        events.push(Event::ContactRequest { contact: id });
        return Ok(Some((store::conversation_of(conn, id)?, id)));
    };
    if let Some(name) = &own_name {
        store::follow_own_name(conn, contact.id, name)?;
    }
    if group_id.is_empty() {
        return Ok(Some((store::conversation_of(conn, contact.id)?, contact.id)));
    }
    Ok(member_of(conn, &contact, group_id)?.map(|conversation| (conversation, contact.id)))
}

/// The chat of the group named `group_id`, if this device is in it and so is `contact`.
fn member_of(conn: &rusqlite::Connection, contact: &Contact, group_id: &[u8]) -> Result<Option<Id>, EngineError> {
    let Some(group) = store::group_by_wire_id(conn, group_id)? else {
        return Ok(None);
    };
    if group.left || !store::is_group_member(conn, group.conversation, contact.id)? {
        return Ok(None);
    }
    Ok(Some(group.conversation))
}

/// What to call someone known only by address: the start of it.
fn short_name(address: &OnionAddress) -> String {
    address.to_base32().chars().take(8).collect()
}

/// Takes in a group's new state from one of its members. A group this device doesn't know is
/// made if the update includes this device; one it knows changes only if the sender is in it
/// and the update is newer. Only the admin may remove people or hand the role on.
#[allow(clippy::too_many_arguments)]
fn apply_group_update(
    conn: &rusqlite::Connection,
    me: &OnionAddress,
    sender: &OnionAddress,
    contact: Option<Contact>,
    own: bool,
    update: &proto::GroupUpdate,
    now: i64,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Ok(group_id) = <[u8; 16]>::try_from(update.group_id.as_slice()) else { return Ok(()) };
    let Some(title) = clean_name(&update.name) else { return Ok(()) };
    if update.members.len() > MAX_GROUP_MEMBERS || update.revision == 0 {
        return Ok(());
    }
    let mut listed: Vec<(OnionAddress, String)> = Vec::with_capacity(update.members.len());
    for member in &update.members {
        let Ok(address) = OnionAddress::from_public_key_bytes(&member.address) else { return Ok(()) };
        if !listed.iter().any(|(known, _)| *known == address) {
            listed.push((address, member.name.clone()));
        }
    }
    let Some(own_name) = listed.iter().find(|(address, _)| address == sender).map(|(_, name)| clean_name(name)) else {
        return Ok(());
    };
    let admin = if update.admin.is_empty() {
        None
    } else {
        match OnionAddress::from_public_key_bytes(&update.admin) {
            Ok(admin) => Some(admin),
            Err(_) => return Ok(()),
        }
    };
    let me_in = listed.iter().any(|(address, _)| address == me);
    let state = GroupState { title: &title, revision: update.revision, admin: admin.as_ref() };

    let Some(group) = store::group_by_wire_id(conn, &group_id)? else {
        if !me_in {
            return Ok(());
        }
        if own {
            // Made on another device of this account: as if made here.
            let conversation = store::insert_group(conn, &group_id, state, true, now)?;
            let ids = member_ids(conn, me, &listed, now)?;
            store::set_group_members(conn, conversation, &ids)?;
            notice(conn, conversation, None, NoticeKind::Created, title.clone(), now)?;
            events.push(Event::GroupChanged { conversation });
            return Ok(());
        }
        let (sender_id, accepted) = match &contact {
            Some(contact) => {
                if let Some(name) = &own_name {
                    store::follow_own_name(conn, contact.id, name)?;
                }
                (contact.id, contact.accepted)
            }
            None => {
                let name = own_name.unwrap_or_else(|| short_name(sender));
                (store::insert_contact(conn, sender, &name, None, false, now)?, false)
            }
        };
        let conversation = store::insert_group(conn, &group_id, state, accepted, now)?;
        let ids = member_ids(conn, me, &listed, now)?;
        store::set_group_members(conn, conversation, &ids)?;
        let message = notice(conn, conversation, Some(sender_id), NoticeKind::Created, title.clone(), now)?;
        events.push(Event::GroupChanged { conversation });
        events.push(Event::MessageReceived { conversation, message });
        return Ok(());
    };

    let conversation = group.conversation;
    if update.revision <= group.revision {
        return Ok(());
    }
    // Who changed it: another device of this account, which may change what this one may, or
    // a member, who must be in the group.
    let by = match (&contact, own) {
        (_, true) => None,
        (Some(contact), false) if store::is_group_member(conn, conversation, contact.id)? => Some(contact.id),
        _ => return Ok(()),
    };
    let from_admin = own || group.admin.as_ref() == Some(sender);
    if admin != group.admin && !from_admin {
        return Ok(());
    }
    let before = store::group_members(conn, conversation)?;
    let removed: Vec<String> = before
        .iter()
        .filter(|c| !listed.iter().any(|(address, _)| *address == c.address))
        .map(|c| c.name.clone())
        .collect();
    let removed_me = !group.left && !me_in;
    if (!removed.is_empty() || removed_me) && !from_admin {
        return Ok(());
    }
    if let (Some(name), Some(contact)) = (&own_name, by) {
        store::follow_own_name(conn, contact, name)?;
    }
    let ids = member_ids(conn, me, &listed, now)?;
    let mut added = Vec::new();
    for id in &ids {
        if !before.iter().any(|c| c.id == *id)
            && let Some(new) = store::contact(conn, *id)?
        {
            added.push(new.name);
        }
    }
    store::update_group(conn, conversation, state)?;
    store::set_group_members(conn, conversation, &ids)?;
    store::set_group_left(conn, conversation, !me_in)?;
    if title != group.title {
        notice(conn, conversation, by, NoticeKind::Renamed, title.clone(), now)?;
    }
    if group.left && me_in {
        notice(conn, conversation, by, NoticeKind::AddedYou, String::new(), now)?;
    }
    if !added.is_empty() {
        notice(conn, conversation, by, NoticeKind::Added, added.join(", "), now)?;
    }
    if !removed.is_empty() {
        notice(conn, conversation, by, NoticeKind::Removed, removed.join(", "), now)?;
    }
    if removed_me {
        notice(conn, conversation, by, NoticeKind::RemovedYou, String::new(), now)?;
    }
    if let Some(new) = admin.filter(|a| Some(*a) != group.admin) {
        let name = if new == *me {
            String::new()
        } else {
            store::contact_by_address(conn, &new)?.map(|c| c.name).unwrap_or_else(|| short_name(&new))
        };
        notice(conn, conversation, by, NoticeKind::AdminChanged, name, now)?;
    }
    events.push(Event::GroupChanged { conversation });
    Ok(())
}

/// The contact ids of everyone listed but this device, making contacts of people not met yet.
fn member_ids(
    conn: &rusqlite::Connection,
    me: &OnionAddress,
    listed: &[(OnionAddress, String)],
    now: i64,
) -> Result<Vec<Id>, EngineError> {
    let mut ids = Vec::with_capacity(listed.len());
    for (address, name) in listed.iter().filter(|(address, _)| address != me) {
        let name = clean_name(name).unwrap_or_else(|| short_name(address));
        ids.push(store::ensure_contact(conn, address, &name, now)?);
    }
    Ok(ids)
}

/// Takes in a member's goodbye.
fn apply_group_leave(
    conn: &rusqlite::Connection,
    me: &OnionAddress,
    contact: &Contact,
    group_id: &[u8],
    now: i64,
    events: &mut Vec<Event>,
) -> Result<(), EngineError> {
    let Some(group) = store::group_by_wire_id(conn, group_id)? else { return Ok(()) };
    let conversation = group.conversation;
    if !store::is_group_member(conn, conversation, contact.id)? {
        return Ok(());
    }
    store::remove_group_member(conn, conversation, contact.id)?;
    if group.admin == Some(contact.address) {
        let rest = store::group_members(conn, conversation)?;
        let me = (!group.left).then_some(*me);
        let next = successor(rest.iter().map(|c| c.address).chain(me));
        store::set_group_admin(conn, conversation, next.as_ref())?;
    }
    notice(conn, conversation, Some(contact.id), NoticeKind::Left, String::new(), now)?;
    events.push(Event::GroupChanged { conversation });
    Ok(())
}

async fn send<S: tokio::io::AsyncWrite + Unpin>(stream: &mut S, kind: frame::Kind) -> Result<(), WireError> {
    let bytes = Frame::of(kind).encode_to_vec();
    timeout(IO_TIMEOUT, wire::write_frame(stream, &bytes)).await.map_err(|_| WireError::Closed)?
}

async fn receive<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> Result<Option<frame::Kind>, WireError> {
    let bytes = timeout(IO_TIMEOUT, wire::read_frame(stream)).await.map_err(|_| WireError::Closed)??;
    Ok(Frame::decode(bytes.as_slice()).map_err(|_| WireError::Malformed)?.kind)
}

fn lock<V>(mutex: &Mutex<V>) -> std::sync::MutexGuard<'_, V> {
    // Every step under these locks is a database transaction or a set insert; a panic can't
    // leave either half-done, so a poisoned lock is still safe to use.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A name as it may be stored: trimmed, single-line, not empty, not too long.
fn clean_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// A file name as it may be stored and shown: no path, no control characters, not too long.
fn clean_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last.chars().filter(|c| !c.is_control()).take(MAX_FILE_NAME_CHARS).collect();
    let cleaned = cleaned.trim().trim_matches('.').to_owned();
    if cleaned.is_empty() { "file".to_owned() } else { cleaned }
}

/// A media type as it may be stored: `type/subtype` in plain characters, or the generic one.
/// What a received file is to be shown as. A voice message that isn't audio, or claims an
/// impossible length, is shown as a plain file rather than handed to a player.
fn received_kind(file: &proto::File) -> AttachmentKind {
    match AttachmentKind::from_i64(i64::from(file.kind)) {
        AttachmentKind::Voice
            if !clean_mime(&file.mime).starts_with("audio/")
                || file.duration_ms == 0
                || file.duration_ms > MAX_VOICE_MS =>
        {
            AttachmentKind::File
        }
        kind => kind,
    }
}

fn clean_mime(mime: &str) -> String {
    let ok = mime.len() <= 100
        && mime.split('/').count() == 2
        && mime.chars().all(|c| c.is_ascii_alphanumeric() || "/.+-_".contains(c));
    if ok { mime.to_ascii_lowercase() } else { "application/octet-stream".to_owned() }
}

/// How long to wait after `attempts` failures: 5 s doubling to 15 min, give or take a fifth so
/// that many devices coming back at once don't all knock at the same moment.
fn backoff_millis(attempts: u32) -> i64 {
    let base =
        FIRST_RETRY_MILLIS.saturating_mul(1i64.checked_shl(attempts.min(20)).unwrap_or(i64::MAX)).min(MAX_RETRY_MILLIS);
    let jitter = crate::random::array::<1>().map(|b| i64::from(b.first().copied().unwrap_or(128))).unwrap_or(128);
    // 0.8 ..= 1.2 of the base.
    base.saturating_mul(jitter.saturating_mul(400).saturating_div(255).saturating_add(800)).saturating_div(1000)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;
    use crate::transport::{MemoryNetwork, MemoryTransport};

    type TestEngine = Engine<MemoryTransport>;

    /// A fresh attachment store in the system's temporary directory.
    fn test_blobs() -> BlobStore {
        let name = format!("niix-test-{:x}", u64::from_be_bytes(crate::random::array().unwrap()));
        BlobStore::new(&std::env::temp_dir().join(name)).unwrap()
    }

    fn device(network: &MemoryNetwork, name: &str) -> TestEngine {
        let db = Database::open_in_memory(&[1; 32]).unwrap();
        let account = Account::generate().unwrap();
        let transport = network.join(account.address());
        let engine = Engine::new(db, account, transport, test_blobs());
        engine.set_name(name).unwrap();
        engine.start();
        engine
    }

    /// Waits until `check` holds, flushing both ends as the background tasks would.
    async fn settle(engines: &[&TestEngine], mut check: impl FnMut() -> bool) {
        for _ in 0..400 {
            for engine in engines {
                engine.flush().await;
            }
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("did not settle");
    }

    fn texts(engine: &TestEngine, conversation: Id) -> Vec<String> {
        engine.messages(conversation).unwrap().into_iter().map(|m| m.body).collect()
    }

    fn only_contact(engine: &TestEngine) -> Contact {
        let contacts = engine.contacts().unwrap();
        assert_eq!(contacts.len(), 1);
        contacts[0].clone()
    }

    /// Alice adds Bob by code and says hello; returns (alice's chat, bob's chat).
    async fn introduce(alice: &TestEngine, bob: &TestEngine) -> (Id, Id) {
        let bob_id = alice.add_contact(&bob.contact_code(), "Bob").unwrap();
        let chat = alice.conversation_with(bob_id).unwrap();
        alice.send_text(chat, "hello bob").unwrap();
        settle(&[alice, bob], || bob.contacts().unwrap().len() == 1).await;
        let alice_at_bob = only_contact(bob);
        (chat, bob.conversation_with(alice_at_bob.id).unwrap())
    }

    #[tokio::test]
    async fn a_first_message_arrives_as_a_request_and_a_reply_comes_back() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let mut bob_events = bob.events();
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;

        let request = only_contact(&bob);
        assert_eq!(request.name, "Alice");
        assert_eq!(request.address, alice.address());
        assert!(!request.accepted);
        assert_eq!(texts(&bob, bob_chat), ["hello bob"]);
        assert_eq!(bob_events.recv().await.unwrap(), Event::ContactRequest { contact: request.id });
        assert!(matches!(bob_events.recv().await.unwrap(), Event::MessageReceived { .. }));

        let listed = &bob.chats().unwrap()[0];
        assert_eq!((listed.conversation, listed.unread, listed.last_outgoing), (bob_chat, 1, false));
        assert_eq!(listed.last_body.as_deref(), Some("hello bob"));
        assert_eq!(alice.chats().unwrap()[0].unread, 0);
        assert!(alice.chats().unwrap()[0].last_outgoing);

        let sent = &alice.messages(alice_chat).unwrap()[0];
        assert!(sent.outgoing);
        assert_eq!(sent.state, MessageState::Sent);

        bob.send_text(bob_chat, "hi alice").unwrap();
        settle(&[&alice, &bob], || texts(&alice, alice_chat).len() == 2).await;
        assert_eq!(texts(&alice, alice_chat), ["hello bob", "hi alice"]);
        assert!(only_contact(&bob).accepted, "replying accepts the request");
        assert_eq!(alice.safety_number(only_contact(&alice).id).unwrap(), bob.safety_number(request.id).unwrap());
    }

    #[tokio::test]
    async fn messages_wait_for_an_offline_device_and_arrive_in_order() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;

        network.set_offline(&bob.address(), true);
        for text in ["one", "two", "three"] {
            alice.send_text(alice_chat, text).unwrap();
        }
        alice.flush().await;
        let waiting: Vec<_> = alice.messages(alice_chat).unwrap().into_iter().map(|m| m.state).collect();
        assert_eq!(waiting[1..], [MessageState::Queued; 3]);
        assert_eq!(texts(&bob, bob_chat), ["hello bob"]);
        // The failed attempt put the outbox on pause: nothing is due right now.
        alice.flush().await;
        assert!(alice.with(|s| store::due_recipients(s.db.connection(), now_millis())).unwrap().is_empty());

        network.set_offline(&bob.address(), false);
        alice.retry_now().unwrap();
        settle(&[&alice], || texts(&bob, bob_chat).len() == 4).await;
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "one", "two", "three"]);
        assert!(alice.messages(alice_chat).unwrap().iter().all(|m| m.state == MessageState::Sent));
    }

    fn has_mailbox_for(engine: &TestEngine, device: OnionAddress) -> bool {
        engine
            .with(|s| {
                s.db.connection().query_row(
                    "SELECT COUNT(*) FROM mailboxes_out WHERE device = ?1",
                    [device.to_base32()],
                    |r| r.get::<_, i64>(0),
                )
            })
            .unwrap()
            == 1
    }

    #[tokio::test]
    async fn a_message_for_an_offline_device_waits_on_relays_and_arrives() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        // Bob takes Alice up, which gives her a mailbox on his relays.
        bob.accept_contact(only_contact(&bob).id).unwrap();
        settle(&[&alice, &bob], || has_mailbox_for(&alice, bob.address())).await;

        // Bob can't be reached, but can still reach out: to his relays.
        network.set_offline(&bob.address(), true);
        alice.send_text(alice_chat, "while you were away").unwrap();
        alice.flush().await;
        settle(&[&alice], || texts(&bob, bob_chat).len() == 2).await;
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "while you were away"]);
        let sent = alice.messages(alice_chat).unwrap().last().unwrap().state;
        assert_eq!(sent, MessageState::Relayed);

        // What the relay holds says nothing of who or what.
        let stored = network.relays().stored(crate::nostr::DEFAULT_RELAYS[0]);
        assert!(!stored.is_empty());
        for event in &stored {
            assert!(event.verify());
            assert!(!event.content.contains("away"));
            assert_ne!(event.pubkey, stored[0].pubkey.clone().replace('0', "1"));
        }

        // When Bob is back, the direct copy is recognised as the same message, and his read
        // receipt moves it on.
        network.set_offline(&bob.address(), false);
        alice.retry_now().unwrap();
        settle(&[&alice, &bob], || {
            alice.with(|s| store::due_recipients(s.db.connection(), i64::MAX)).unwrap().is_empty()
        })
        .await;
        assert_eq!(texts(&bob, bob_chat).len(), 2, "the second copy is dropped");
        bob.mark_read(bob_chat).unwrap();
        settle(&[&alice, &bob], || alice.messages(alice_chat).unwrap().last().unwrap().state == MessageState::Read)
            .await;
    }

    #[tokio::test]
    async fn messages_arrive_while_locked_and_are_taken_in_on_unlocking() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        settle(&[&alice, &bob], || has_mailbox_for(&alice, bob.address())).await;

        // Bob locks: his engine stops, and the locked service takes over his address.
        let state = bob.locked_state().unwrap();
        assert_eq!(*state.onion_seed, bob.with(|s| s.account.onion_key().to_bytes()));
        assert_eq!(state.mailboxes.len(), 1);
        bob.shutdown();
        let dir = tempfile::tempdir().unwrap();
        let key = crate::locked::locked_key(&[7; 32]);
        state.save(dir.path(), &key).unwrap();
        let signals = crate::locked::LockedSignals::default();
        let arrived = Arc::clone(&signals.arrived);
        let service = crate::locked::LockedService::new(
            network.join(bob.address()),
            crate::locked::LockedState::load(dir.path(), &key).unwrap().unwrap(),
            dir.path(),
            &key,
            signals,
        );
        service.start();
        let inbox = crate::locked::LockedInbox::new(dir.path(), &key);

        // Directly: kept, and acknowledged.
        alice.send_text(alice_chat, "while locked").unwrap();
        settle(&[&alice], || alice.messages(alice_chat).unwrap().last().unwrap().state == MessageState::Sent).await;
        assert!(!inbox.is_empty());
        tokio::time::timeout(Duration::from_secs(5), arrived.notified()).await.unwrap();

        // Through his relays, while his address can't be reached either.
        network.set_offline(&bob.address(), true);
        alice.send_text(alice_chat, "via the relays").unwrap();
        alice.flush().await;
        settle(&[&alice], || alice.messages(alice_chat).unwrap().last().unwrap().state == MessageState::Relayed).await;
        for _ in 0..400 {
            if inbox.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        service.shutdown();

        // Unlocked: taken in as if just arrived, and the inbox is gone.
        let left = bob.take_locked(inbox.take());
        assert!(left.is_empty());
        assert!(inbox.is_empty());
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "while locked", "via the relays"]);
        bob.adopt_caught_up(&service.caught_up());
    }

    #[tokio::test]
    async fn turning_offline_delivery_off_withdraws_the_mailboxes() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        settle(&[&alice, &bob], || has_mailbox_for(&alice, bob.address())).await;
        assert!(bob.offline_delivery());
        bob.set_offline_delivery(false).unwrap();
        settle(&[&alice, &bob], || !has_mailbox_for(&alice, bob.address())).await;
        // Choosing relays tells everyone again.
        bob.set_offline_delivery(true).unwrap();
        let own = crate::nostr::RelayUrl::parse("wss://relay.example.org").unwrap();
        bob.set_relays(std::slice::from_ref(&own)).unwrap();
        assert_eq!(bob.relays(), [own]);
        settle(&[&alice, &bob], || {
            has_mailbox_for(&alice, bob.address())
                && alice
                    .with(|s| {
                        s.db.connection().query_row(
                            "SELECT relays FROM mailboxes_out WHERE device = ?1",
                            [bob.address().to_base32()],
                            |r| r.get::<_, String>(0),
                        )
                    })
                    .unwrap()
                    == "wss://relay.example.org"
        })
        .await;
        bob.set_relays(&[]).unwrap();
        assert_eq!(bob.relays().len(), crate::nostr::DEFAULT_RELAYS.len());
    }

    #[tokio::test]
    async fn the_same_message_twice_is_stored_once() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (_, bob_chat) = introduce(&alice, &bob).await;
        let alice_at_bob = only_contact(&bob);
        let content = Content::of(content::Kind::Text(proto::Text {
            id: vec![4; 16],
            sent_at: u64::MAX / 4,
            body: "again".into(),
            expire_secs: 0,
            sender_name: String::new(),
            group_id: Vec::new(),
            reply_to: Vec::new(),
        }))
        .encode_to_vec();
        for expected in [1usize, 0] {
            let events = bob
                .with(|s| {
                    apply(
                        s.db.connection(),
                        &bob.inner.blobs,
                        &s.me,
                        &Sender { device: alice.address(), account: alice.address(), own: false },
                        Some(alice_at_bob.clone()),
                        &content,
                    )
                })
                .unwrap();
            assert_eq!(events.len(), expected);
        }
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "again"]);
    }

    #[tokio::test]
    async fn a_blocked_contact_is_dropped_without_being_told() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.set_blocked(only_contact(&bob).id, true).unwrap();

        let id = alice.send_text(alice_chat, "can you hear me").unwrap();
        settle(&[&alice, &bob], || {
            alice.messages(alice_chat).unwrap().iter().any(|m| m.id == id && m.state == MessageState::Sent)
        })
        .await;
        assert_eq!(texts(&bob, bob_chat), ["hello bob"]);

        bob.set_blocked(only_contact(&bob).id, false).unwrap();
        alice.send_text(alice_chat, "and now").unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 2).await;
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "and now"]);
    }

    #[tokio::test]
    async fn a_lost_session_is_rebuilt_without_losing_the_message() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        // Bob's sessions vanish, as after restoring an old copy of his data.
        bob.with(|s| s.db.connection().execute("DELETE FROM signal_sessions", []).unwrap());

        alice.send_text(alice_chat, "still there?").unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 2).await;
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "still there?"]);
        assert!(alice.messages(alice_chat).unwrap().iter().all(|m| m.state == MessageState::Sent));
        bob.send_text(bob_chat, "yes").unwrap();
        settle(&[&alice, &bob], || texts(&alice, alice_chat).len() == 3).await;
    }

    #[tokio::test]
    async fn read_receipts_and_disappearing_messages() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();

        bob.mark_read(bob_chat).unwrap();
        settle(&[&alice, &bob], || alice.messages(alice_chat).unwrap()[0].state == MessageState::Read).await;
        assert_eq!(bob.messages(bob_chat).unwrap()[0].state, MessageState::Seen);

        // With receipts off, reading says nothing.
        bob.set_read_receipts(false).unwrap();
        alice.send_text(alice_chat, "second").unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 2).await;
        bob.mark_read(bob_chat).unwrap();
        settle(&[&alice, &bob], || true).await;
        assert_eq!(alice.messages(alice_chat).unwrap()[1].state, MessageState::Sent);

        // A timer set by Alice reaches Bob, and messages sent under it expire on both sides.
        alice.set_timer(alice_chat, 1).unwrap();
        settle(&[&alice, &bob], || bob.with(|s| store::disappear_secs(s.db.connection(), bob_chat)).unwrap() == 1)
            .await;
        alice.send_text(alice_chat, "burn after reading").unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 3).await;
        let unread = bob.messages(bob_chat).unwrap()[2].clone();
        assert_eq!(unread.expires_at, None, "the clock starts when it is read");
        bob.mark_read(bob_chat).unwrap();
        assert!(bob.messages(bob_chat).unwrap()[2].expires_at.is_some());
        assert!(alice.messages(alice_chat).unwrap()[2].expires_at.is_some(), "and for the sender when it is sent");
        assert_eq!(bob.purge_expired().unwrap(), 0);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(bob.purge_expired().unwrap(), 1);
        assert_eq!(alice.purge_expired().unwrap(), 1);
        assert_eq!(texts(&bob, bob_chat), ["hello bob", "second"]);
    }

    #[tokio::test]
    async fn a_changed_identity_holds_everything_until_accepted() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, _) = introduce(&alice, &bob).await;
        let bob_at_alice = only_contact(&alice);
        alice.set_verified(bob_at_alice.id, true).unwrap();

        // Bob's address now answers with a different identity key.
        let seed = bob.with(|s| s.account.onion_key().to_bytes());
        bob.shutdown();
        let fresh = Account::generate().unwrap();
        let db = Database::open_in_memory(&[1; 32]).unwrap();
        db.set_setting("account.onion_key", &seed).unwrap();
        db.set_setting("account.identity_key", &fresh.identity().serialize()).unwrap();
        db.set_setting("account.registration_id", &fresh.registration_id().to_be_bytes()).unwrap();
        let account = Account::load(&db).unwrap().unwrap();
        let new_key = *account.identity().identity_key();
        let bob2 = Engine::new(db, account, network.join(bob.address()), test_blobs());
        bob2.start();

        // Alice's session with the old Bob is dropped, as it would be once he says "reset".
        alice.with(|s| Sessions::new(&s.db, &s.account).forget(&bob.address()).unwrap());
        let mut events = alice.events();
        let held = alice.send_text(alice_chat, "is that you?").unwrap();
        alice.flush().await;
        assert_eq!(events.recv().await.unwrap(), Event::IdentityChanged { contact: bob_at_alice.id });
        assert_eq!(
            alice.messages(alice_chat).unwrap().iter().find(|m| m.id == held).unwrap().state,
            MessageState::Queued
        );
        assert!(bob2.contacts().unwrap().is_empty());

        alice.accept_new_identity(bob_at_alice.id, &new_key).unwrap();
        settle(&[&alice, &bob2], || bob2.contacts().unwrap().len() == 1).await;
        assert!(!only_contact(&alice).verified, "a new key is unverified again");
        let chat = bob2.conversation_with(only_contact(&bob2).id).unwrap();
        assert_eq!(texts(&bob2, chat), ["is that you?"]);
    }

    fn stored_files(engine: &TestEngine) -> usize {
        std::fs::read_dir(engine.inner.blobs.dir()).unwrap().count()
    }

    fn photo<'a>(name: &'a str, caption: &'a str) -> NewFile<'a> {
        NewFile { kind: AttachmentKind::Image, name, mime: "image/jpeg", duration_ms: 0, caption, reply_to: None }
    }

    #[tokio::test]
    async fn a_file_arrives_whole_and_is_cleaned_up_with_its_message() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();

        // Large enough to need several frames and several encryption chunks.
        let original: Vec<u8> = (0..400_000u32).map(|i| (i % 253) as u8).collect();
        let sent = alice
            .send_file(alice_chat, &mut original.as_slice(), photo("/home/alice/Pictures/cat.jpg", "look"))
            .unwrap();
        let mut bob_events = bob.events();
        settle(&[&alice, &bob], || {
            bob.messages(bob_chat)
                .unwrap()
                .last()
                .and_then(|m| m.attachment.clone())
                .is_some_and(|a| a.state == AttachmentState::Here)
        })
        .await;

        let received = bob.messages(bob_chat).unwrap().pop().unwrap();
        let file = received.attachment.clone().unwrap();
        assert_eq!((received.body.as_str(), file.name.as_str(), file.mime.as_str()), ("look", "cat.jpg", "image/jpeg"));
        assert_eq!((file.kind, file.size), (AttachmentKind::Image, original.len() as u64));
        assert_eq!(bob.attachment_bytes(received.id, u64::MAX).unwrap(), original);
        let mut saved = Vec::new();
        assert_eq!(bob.save_attachment(received.id, &mut saved).unwrap(), original.len() as u64);
        assert_eq!(saved, original);
        assert!(matches!(bob.attachment_bytes(received.id, 1000), Err(EngineError::TooLarge)));
        assert!(matches!(bob.attachment_bytes(9999, u64::MAX), Err(EngineError::NotFound)));
        let mut saw_arrival = false;
        while let Ok(event) = bob_events.try_recv() {
            saw_arrival |= event == Event::AttachmentChanged { message: received.id };
        }
        assert!(saw_arrival);

        // The sender keeps its copy, readable, and has nothing left to send.
        assert_eq!(alice.attachment_bytes(sent, u64::MAX).unwrap(), original);
        assert_eq!(alice.messages(alice_chat).unwrap().pop().unwrap().state, MessageState::Sent);
        assert!(alice.with(|s| store::next_due_at(s.db.connection())).unwrap().is_none());
        assert!(bob.chats().unwrap()[0].last_has_attachment);

        // The same file again doesn't travel twice, and both messages share one file on disk.
        alice.send_file(alice_chat, &mut original.as_slice(), photo("cat.jpg", "")).unwrap();
        settle(&[&alice, &bob], || bob.messages(bob_chat).unwrap().len() == 3).await;

        // Deleting the messages deletes the files.
        assert!(stored_files(&bob) >= 1 && stored_files(&alice) >= 1);
        bob.clear_chat(bob_chat).unwrap();
        alice.clear_chat(alice_chat).unwrap();
        assert_eq!((stored_files(&bob), stored_files(&alice)), (0, 0));
    }

    #[tokio::test]
    async fn a_voice_message_arrives_as_one_and_a_fake_one_as_a_file() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let voice = |mime, duration_ms| NewFile {
            kind: AttachmentKind::Voice,
            name: "voice.ogg",
            mime,
            duration_ms,
            caption: "",
            reply_to: None,
        };
        let audio = vec![7u8; 5000];
        for (mime, duration) in [("text/plain", 3000), ("audio/ogg", 0), ("audio/ogg", MAX_VOICE_MS + 1)] {
            assert!(matches!(
                alice.send_file(alice_chat, &mut audio.as_slice(), voice(mime, duration)),
                Err(EngineError::Invalid(_))
            ));
        }
        alice.send_file(alice_chat, &mut audio.as_slice(), voice("audio/ogg", 3_200)).unwrap();
        settle(&[&alice, &bob], || {
            bob.messages(bob_chat)
                .unwrap()
                .last()
                .and_then(|m| m.attachment.clone())
                .is_some_and(|a| a.state == AttachmentState::Here)
        })
        .await;
        let file = bob.messages(bob_chat).unwrap().pop().unwrap().attachment.unwrap();
        assert_eq!((file.kind, file.duration_ms, file.mime.as_str()), (AttachmentKind::Voice, 3_200, "audio/ogg"));
        assert!(bob.chats().unwrap()[0].last_voice);

        let fake = |mime: &str, duration_ms| proto::File {
            kind: AttachmentKind::Voice as u32,
            mime: mime.into(),
            duration_ms,
            ..Default::default()
        };
        assert_eq!(received_kind(&fake("audio/ogg", 1000)), AttachmentKind::Voice);
        assert_eq!(received_kind(&fake("application/x-sharedlib", 1000)), AttachmentKind::File);
        assert_eq!(received_kind(&fake("audio/ogg", MAX_VOICE_MS + 1)), AttachmentKind::File);
        assert_eq!(received_kind(&fake("audio/ogg", 0)), AttachmentKind::File);
    }

    #[tokio::test]
    async fn a_file_from_someone_not_accepted_is_not_taken() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        assert!(!only_contact(&bob).accepted);

        alice.send_file(alice_chat, &mut &[7u8; 5000][..], photo("big.jpg", "")).unwrap();
        settle(&[&alice, &bob], || {
            bob.messages(bob_chat)
                .unwrap()
                .last()
                .and_then(|m| m.attachment.clone())
                .is_some_and(|a| a.state == AttachmentState::Unavailable)
        })
        .await;
        let received = bob.messages(bob_chat).unwrap().pop().unwrap();
        assert!(matches!(bob.attachment_bytes(received.id, u64::MAX), Err(EngineError::NotHere)));
        assert_eq!(stored_files(&bob), 0);
        // The sender isn't left retrying forever.
        settle(&[&alice, &bob], || alice.with(|s| store::next_due_at(s.db.connection())).unwrap().is_none()).await;
    }

    #[tokio::test]
    async fn a_disappearing_file_takes_its_bytes_with_it() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        alice.set_timer(alice_chat, 1).unwrap();
        alice.send_file(alice_chat, &mut &b"secret"[..], photo("note.txt", "")).unwrap();
        settle(&[&alice, &bob], || stored_files(&bob) == 1).await;
        bob.mark_read(bob_chat).unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        bob.purge_expired().unwrap();
        alice.purge_expired().unwrap();
        assert_eq!((stored_files(&bob), stored_files(&alice)), (0, 0));
    }

    #[test]
    fn file_names_and_types_are_made_safe() {
        assert_eq!(clean_file_name("/etc/passwd"), "passwd");
        assert_eq!(clean_file_name("C:\\Users\\me\\cat.jpg"), "cat.jpg");
        assert_eq!(clean_file_name("../../.."), "file");
        assert_eq!(clean_file_name("a\nb.txt"), "ab.txt");
        assert_eq!(clean_file_name(""), "file");
        assert_eq!(clean_file_name(&"x".repeat(999)).chars().count(), MAX_FILE_NAME_CHARS);
        assert_eq!(clean_mime("Image/JPEG"), "image/jpeg");
        assert_eq!(clean_mime("text/html; charset=utf-8"), "application/octet-stream");
        assert_eq!(clean_mime("nonsense"), "application/octet-stream");
    }

    fn group_chat(engine: &TestEngine) -> Option<store::Chat> {
        engine.chats().unwrap().into_iter().find(store::Chat::is_group)
    }

    fn notices(engine: &TestEngine, conversation: Id) -> Vec<NoticeKind> {
        engine.messages(conversation).unwrap().into_iter().filter_map(|m| m.notice.map(|n| n.kind)).collect()
    }

    fn contact_at(engine: &TestEngine, address: OnionAddress) -> Contact {
        engine.contacts().unwrap().into_iter().find(|c| c.address == address).unwrap()
    }

    /// Alice knows Bob and Carol; they don't know each other. Alice makes a group of the three.
    /// Returns everyone's group chat, in that order.
    async fn three_in_a_group(alice: &TestEngine, bob: &TestEngine, carol: &TestEngine) -> [Id; 3] {
        let (_, bob_chat) = introduce(alice, bob).await;
        bob.send_text(bob_chat, "hi").unwrap();
        let carol_id = alice.add_contact(&carol.contact_code(), "Carol").unwrap();
        alice.send_text(alice.conversation_with(carol_id).unwrap(), "hello carol").unwrap();
        settle(&[alice, carol], || carol.contacts().unwrap().len() == 1).await;
        let carol_chat = carol.conversation_with(only_contact(carol).id).unwrap();
        carol.send_text(carol_chat, "hi").unwrap();
        let bob_id = contact_at(alice, bob.address()).id;
        let group = alice.create_group("Trip", &[bob_id, carol_id]).unwrap();
        settle(&[alice, bob, carol], || group_chat(bob).is_some() && group_chat(carol).is_some()).await;
        [group, group_chat(bob).unwrap().conversation, group_chat(carol).unwrap().conversation]
    }

    #[tokio::test]
    async fn a_group_carries_messages_between_people_who_never_met() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let [at_alice, at_bob, at_carol] = three_in_a_group(&alice, &bob, &carol).await;

        let listed = group_chat(&bob).unwrap();
        assert_eq!((listed.title.as_str(), listed.members, listed.accepted), ("Trip", 2, true));
        assert_eq!(notices(&bob, at_bob), [NoticeKind::Created]);
        let details = bob.group(at_bob).unwrap();
        assert!(!details.admin_is_me);
        assert!(alice.group(at_alice).unwrap().admin_is_me);
        // Bob met Carol through the group only: not a chat of his, not accepted.
        let carol_at_bob = contact_at(&bob, carol.address());
        assert!(!carol_at_bob.accepted);
        assert!(bob.chats().unwrap().iter().all(|c| c.contact.as_ref().is_none_or(|c| c.id != carol_at_bob.id)));

        bob.send_text(at_bob, "who brings the tent?").unwrap();
        settle(&[&alice, &bob, &carol], || texts(&alice, at_alice).len() == 2 && texts(&carol, at_carol).len() == 2)
            .await;
        let heard = carol.messages(at_carol).unwrap().pop().unwrap();
        assert_eq!(heard.body, "who brings the tent?");
        assert_eq!(heard.sender_name.as_deref(), Some("Bob"), "his own name, learnt from his message");
        assert_eq!(bob.messages(at_bob).unwrap().pop().unwrap().state, MessageState::Sent);
        let preview = group_chat(&alice).unwrap();
        assert_eq!(preview.last_sender.as_deref(), Some("Bob"));

        carol.rename_group(at_carol, "Trip 2027").unwrap();
        settle(&[&alice, &bob, &carol], || group_chat(&bob).unwrap().title == "Trip 2027").await;
        assert_eq!(group_chat(&alice).unwrap().title, "Trip 2027");
        assert_eq!(group_chat(&bob).unwrap().last_notice.unwrap().kind, NoticeKind::Renamed);

        // Only the admin may remove people; Bob trying changes nothing anywhere.
        let alice_at_bob = contact_at(&bob, alice.address());
        assert!(matches!(bob.remove_group_member(at_bob, alice_at_bob.id), Err(EngineError::Invalid(_))));

        let carol_at_alice = contact_at(&alice, carol.address());
        alice.remove_group_member(at_alice, carol_at_alice.id).unwrap();
        settle(&[&alice, &bob, &carol], || group_chat(&carol).unwrap().left && group_chat(&bob).unwrap().members == 1)
            .await;
        assert_eq!(notices(&carol, at_carol).last(), Some(&NoticeKind::RemovedYou));
        assert!(matches!(carol.send_text(at_carol, "wait"), Err(EngineError::Invalid(_))));

        alice.send_text(at_alice, "just us").unwrap();
        settle(&[&alice, &bob], || texts(&bob, at_bob).last().map(String::as_str) == Some("just us")).await;
        assert_ne!(texts(&carol, at_carol).last().map(String::as_str), Some("just us"));

        bob.leave_group(at_bob).unwrap();
        settle(&[&alice, &bob], || group_chat(&alice).unwrap().members == 0).await;
        assert_eq!(notices(&alice, at_alice).last(), Some(&NoticeKind::Left));
        // Alone in it, a message has no one to wait for.
        alice.send_text(at_alice, "anyone?").unwrap();
        assert_eq!(alice.messages(at_alice).unwrap().pop().unwrap().state, MessageState::Sent);
        bob.delete_group(at_bob).unwrap();
        assert!(group_chat(&bob).is_none());
    }

    #[tokio::test]
    async fn group_messages_from_outsiders_and_forged_updates_are_dropped() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let mallory = device(&network, "Mallory");
        let [_, at_bob, _] = three_in_a_group(&alice, &bob, &carol).await;
        let group_id = bob.group(at_bob).unwrap().group.group_id;

        // Mallory knows Bob and the group's id, but isn't in it.
        let bob_id = mallory.add_contact(&bob.contact_code(), "Bob").unwrap();
        let chat = mallory.conversation_with(bob_id).unwrap();
        mallory.send_text(chat, "hey").unwrap();
        settle(&[&mallory, &bob], || bob.contacts().unwrap().iter().any(|c| c.address == mallory.address())).await;
        let mallory_at_bob = contact_at(&bob, mallory.address());
        bob.accept_contact(mallory_at_bob.id).unwrap();
        let before = bob.messages(at_bob).unwrap().len();
        let forged = |kind| Content::of(kind).encode_to_vec();
        let text = forged(content::Kind::Text(proto::Text {
            id: vec![9; 16],
            sent_at: 1,
            body: "I'm in".into(),
            expire_secs: 0,
            sender_name: "Mallory".into(),
            group_id: group_id.to_vec(),
            reply_to: Vec::new(),
        }));
        let me = proto::Member { address: mallory.address().public_key_bytes().to_vec(), name: String::new() };
        let takeover = forged(content::Kind::GroupUpdate(proto::GroupUpdate {
            group_id: group_id.to_vec(),
            name: "Mine".into(),
            members: vec![me.clone()],
            revision: 99,
            admin: me.address.clone(),
        }));
        let goodbye = forged(content::Kind::GroupLeave(proto::GroupLeave { group_id: group_id.to_vec() }));
        for plain in [text, takeover, goodbye] {
            bob.with(|s| {
                apply(
                    s.db.connection(),
                    &bob.inner.blobs,
                    &s.me,
                    &Sender { device: mallory.address(), account: mallory.address(), own: false },
                    Some(mallory_at_bob.clone()),
                    &plain,
                )
                .unwrap()
            });
        }
        assert_eq!(bob.messages(at_bob).unwrap().len(), before);
        let details = bob.group(at_bob).unwrap();
        assert_eq!((details.group.title.as_str(), details.members.len()), ("Trip", 2));
        assert_eq!(details.group.admin, Some(alice.address()));
        // Bob blocking Carol: she is skipped when he writes, and her group messages are dropped.
        bob.set_blocked(contact_at(&bob, carol.address()).id, true).unwrap();
        bob.send_text(at_bob, "only alice hears this").unwrap();
        let waiting = bob.with(|s| store::due_recipients(s.db.connection(), i64::MAX)).unwrap();
        assert!(!waiting.contains(&carol.address()));
    }

    #[tokio::test]
    async fn an_admin_leaving_hands_the_role_on_and_a_stranger_s_group_is_a_request() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let [at_alice, at_bob, at_carol] = three_in_a_group(&alice, &bob, &carol).await;
        alice.leave_group(at_alice).unwrap();
        settle(&[&alice, &bob, &carol], || {
            bob.group(at_bob).unwrap().members.len() == 1 && carol.group(at_carol).unwrap().members.len() == 1
        })
        .await;
        let next = successor([bob.address(), carol.address()].into_iter()).unwrap();
        assert_eq!(bob.group(at_bob).unwrap().group.admin, Some(next));
        assert_eq!(carol.group(at_carol).unwrap().group.admin, Some(next));
        assert!(bob.group(at_bob).unwrap().admin_is_me == (next == bob.address()));

        // Someone Dave never accepted puts him in a group: it waits for him, files and all.
        let dave = device(&network, "Dave");
        let dave_id = alice.add_contact(&dave.contact_code(), "Dave").unwrap();
        alice.create_group("Party", &[dave_id]).unwrap();
        settle(&[&alice, &dave], || group_chat(&dave).is_some()).await;
        let request = group_chat(&dave).unwrap();
        assert!(!request.accepted);
        dave.accept_group(request.conversation).unwrap();
        assert!(group_chat(&dave).unwrap().accepted);
    }

    fn waiting_device(network: &MemoryNetwork) -> TestEngine {
        let db = Database::open_in_memory(&[1; 32]).unwrap();
        let account = Account::generate().unwrap();
        devices::start_waiting(&db).unwrap();
        let transport = network.join(account.address());
        let engine = Engine::new(db, account, transport, test_blobs());
        engine.start();
        engine
    }

    #[tokio::test]
    async fn a_device_that_stops_waiting_is_an_account_of_its_own() {
        let network = MemoryNetwork::new();
        let laptop = waiting_device(&network);
        assert_eq!(laptop.standing(), Standing::Waiting);
        laptop.stop_waiting("Laptop").unwrap();
        assert_eq!(laptop.standing(), Standing::Main);
        assert_eq!(laptop.link_code().unwrap(), None);
        assert_eq!(laptop.name().unwrap(), "Laptop");
        laptop.shutdown();
    }

    /// Links `new` to `main`'s account, and waits until both know.
    async fn link(main: &TestEngine, new: &TestEngine, others: &[&TestEngine]) {
        let code = new.link_code().unwrap().unwrap();
        main.link_device(&LinkCode::parse(&code.to_string()).unwrap()).unwrap();
        let mut all = vec![main, new];
        all.extend_from_slice(others);
        settle(&all, || {
            new.standing() == Standing::Linked
                && new.devices().iter().any(|d| d.this && !d.main)
                && main.devices().iter().any(|d| d.address == new.address())
        })
        .await;
    }

    fn targets_of(engine: &TestEngine, account: OnionAddress) -> Vec<OnionAddress> {
        let contact = contact_at(engine, account);
        engine.with(|s| store::contact_targets(s.db.connection(), &contact)).unwrap()
    }

    #[tokio::test]
    async fn a_linked_device_is_the_same_account_in_every_way() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let bob_id = contact_at(&alice, bob.address()).id;
        let group = alice.create_group("Family", &[bob_id]).unwrap();
        settle(&[&alice, &bob], || group_chat(&bob).is_some()).await;
        let bob_group = group_chat(&bob).unwrap().conversation;

        let laptop = waiting_device(&network);
        assert_eq!(laptop.standing(), Standing::Waiting);
        assert!(matches!(laptop.send_text(1, "x"), Err(EngineError::Invalid(_))));
        link(&alice, &laptop, &[&bob]).await;

        // The laptop starts with the name, the contacts and the groups, and hands out the
        // account's code, not its own.
        assert_eq!(laptop.name().unwrap(), "Alice");
        assert_eq!(laptop.contact_code().to_string(), alice.contact_code().to_string());
        assert_eq!(laptop.account(), alice.address());
        let bob_at_laptop = contact_at(&laptop, bob.address());
        assert!(bob_at_laptop.accepted);
        let laptop_chat = laptop.conversation_with(bob_at_laptop.id).unwrap();
        let laptop_group = group_chat(&laptop).unwrap();
        assert_eq!((laptop_group.title.as_str(), laptop_group.members), ("Family", 1));

        // Bob learns where else Alice is, and writes to both.
        settle(&[&alice, &laptop, &bob], || targets_of(&bob, alice.address()).contains(&laptop.address())).await;
        bob.send_text(bob_chat, "to both of you").unwrap();
        settle(&[&alice, &laptop, &bob], || {
            texts(&laptop, laptop_chat).contains(&"to both of you".to_owned())
                && texts(&alice, alice_chat).contains(&"to both of you".to_owned())
        })
        .await;

        // The laptop writes as Alice; Alice's phone keeps a copy as sent.
        laptop.send_text(laptop_chat, "from the laptop").unwrap();
        settle(&[&alice, &laptop, &bob], || {
            texts(&bob, bob_chat).last().map(String::as_str) == Some("from the laptop")
                && texts(&alice, alice_chat).last().map(String::as_str) == Some("from the laptop")
        })
        .await;
        let copy = alice.messages(alice_chat).unwrap().pop().unwrap();
        assert!(copy.outgoing);
        assert_eq!(bob.contacts().unwrap().len(), 1, "still one contact for Alice at Bob's");

        // Reading on one device is reading on all of them.
        assert!(laptop.chats().unwrap().iter().any(|c| c.conversation == laptop_chat && c.unread > 0));
        alice.mark_read(alice_chat).unwrap();
        settle(&[&alice, &laptop], || {
            laptop.chats().unwrap().iter().all(|c| c.conversation != laptop_chat || c.unread == 0)
        })
        .await;

        // Groups: Bob's message reaches both; the laptop's reaches Bob, and Alice keeps a copy.
        bob.send_text(bob_group, "group hello").unwrap();
        settle(&[&alice, &laptop, &bob], || {
            texts(&laptop, laptop_group.conversation).contains(&"group hello".to_owned())
                && texts(&alice, group).contains(&"group hello".to_owned())
        })
        .await;
        laptop.send_text(laptop_group.conversation, "group reply").unwrap();
        settle(&[&alice, &laptop, &bob], || {
            texts(&bob, bob_group).contains(&"group reply".to_owned())
                && texts(&alice, group).contains(&"group reply".to_owned())
        })
        .await;
        assert_eq!(bob.messages(bob_group).unwrap().pop().unwrap().sender_name.as_deref(), Some("Alice"));

        // Contacts, renames and the name follow from one device to the other.
        let carol = device(&network, "Carol");
        alice.add_contact(&carol.contact_code(), "Carol").unwrap();
        laptop.rename_contact(bob_at_laptop.id, "Bobby").unwrap();
        laptop.set_name("Alice B").unwrap();
        settle(&[&alice, &laptop], || {
            laptop.contacts().unwrap().iter().any(|c| c.address == carol.address() && c.accepted)
                && contact_at(&alice, bob.address()).name == "Bobby"
                && alice.name().unwrap() == "Alice B"
        })
        .await;
        alice.rename_group(group, "Family 2").unwrap();
        settle(&[&alice, &laptop, &bob], || group_chat(&laptop).unwrap().title == "Family 2").await;

        // Unlinked: told so, can't write, and nobody writes to it any more.
        alice.unlink_device(&laptop.address()).unwrap();
        settle(&[&alice, &laptop, &bob], || {
            laptop.standing() == Standing::Unlinked && !targets_of(&bob, alice.address()).contains(&laptop.address())
        })
        .await;
        assert!(matches!(laptop.send_text(laptop_chat, "still here?"), Err(EngineError::Invalid(_))));
        assert_eq!(alice.devices().len(), 1);
    }

    #[tokio::test]
    async fn linking_needs_the_secret_and_a_waiting_device_takes_nothing_else() {
        let network = MemoryNetwork::new();
        let (alice, mallory) = (device(&network, "Alice"), device(&network, "Mallory"));
        let laptop = waiting_device(&network);
        let code = laptop.link_code().unwrap().unwrap();

        // Mallory saw the laptop's address but not its screen.
        let mut guess = code.clone();
        guess.secret[0] ^= 1;
        mallory.link_device(&guess).unwrap();
        settle(&[&mallory, &laptop], || true).await;
        for _ in 0..3 {
            mallory.flush().await;
            laptop.flush().await;
        }
        assert_eq!(laptop.standing(), Standing::Waiting);
        assert!(laptop.contacts().unwrap().is_empty());

        // A linked device can't link others, and nobody links their own code or a contact's.
        assert!(matches!(
            alice.link_device(&LinkCode { address: alice.address(), ..code.clone() }),
            Err(EngineError::Invalid(_))
        ));
        link(&alice, &laptop, &[]).await;
        let other = waiting_device(&network);
        assert!(matches!(laptop.link_device(&other.link_code().unwrap().unwrap()), Err(EngineError::Invalid(_))));
        assert!(matches!(alice.unlink_device(&mallory.address()), Err(EngineError::NotFound)));
        assert_eq!(laptop.link_code().unwrap(), None);
    }

    fn ringing(engine: &TestEngine) -> Option<CallInfo> {
        engine.calls().into_iter().find(|c| c.state == CallState::Incoming)
    }

    fn call_notices(engine: &TestEngine, conversation: Id) -> Vec<NoticeKind> {
        notices(engine, conversation).into_iter().filter(|k| format!("{k:?}").starts_with("Call")).collect()
    }

    /// Speaks into `from` and listens at `to` until a tone comes through.
    async fn hear(from: &TestEngine, from_call: CallId, to: &TestEngine, to_call: CallId) -> bool {
        let tone: Vec<i16> = (0..crate::call::FRAME_SAMPLES * 2)
            .map(|i| {
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                let sample = ((i as f32 * 0.0576).sin() * 8000.0) as i16;
                sample
            })
            .collect();
        let mut heard = vec![0i16; crate::call::FRAME_SAMPLES * 2];
        for _ in 0..300 {
            from.push_call_audio(from_call, &tone);
            tokio::time::sleep(Duration::from_millis(10)).await;
            to.pull_call_audio(to_call, &mut heard);
            if heard.iter().any(|s| s.unsigned_abs() > 1000) {
                return true;
            }
        }
        false
    }

    /// Both sides verify each other and allow calls, and hear about it.
    async fn allow_calls(a: &TestEngine, b: &TestEngine, others: &[&TestEngine]) {
        let (b_at_a, a_at_b) = (contact_at(a, b.address()), contact_at(b, a.address()));
        a.set_verified(b_at_a.id, true).unwrap();
        a.set_calls_allowed(b_at_a.id, true).unwrap();
        b.set_verified(a_at_b.id, true).unwrap();
        b.set_calls_allowed(a_at_b.id, true).unwrap();
        let mut all = vec![a, b];
        all.extend_from_slice(others);
        settle(&all, || contact_at(a, b.address()).they_allow_calls && contact_at(b, a.address()).they_allow_calls)
            .await;
    }

    #[tokio::test]
    async fn a_call_rings_connects_carries_sound_and_ends_on_both_sides() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        allow_calls(&alice, &bob, &[]).await;
        let mut events = alice.events();
        let outgoing = alice.start_call(alice_chat).unwrap();
        assert_eq!(outgoing.state, CallState::Calling);
        settle(&[&alice, &bob], || {
            ringing(&bob).is_some() && alice.call_info(outgoing.id).map(|c| c.state) == Some(CallState::Ringing)
        })
        .await;
        let incoming = ringing(&bob).unwrap();
        assert_eq!((incoming.name.as_str(), incoming.outgoing, incoming.conversation), ("Alice", false, bob_chat));
        assert_eq!(incoming.code, alice.call_info(outgoing.id).unwrap().code, "both screens show the same code");
        assert_eq!(incoming.code.len(), 9);
        assert!(matches!(alice.start_call(alice_chat), Err(EngineError::Invalid(_))), "one call at a time");

        bob.answer_call(incoming.id).unwrap();
        settle(&[&alice, &bob], || {
            alice.call_info(outgoing.id).map(|c| c.state) == Some(CallState::Connected)
                && bob.call_info(incoming.id).map(|c| c.state) == Some(CallState::Connected)
        })
        .await;
        assert!(hear(&alice, outgoing.id, &bob, incoming.id).await, "Bob hears Alice");
        assert!(hear(&bob, incoming.id, &alice, outgoing.id).await, "Alice hears Bob");
        alice.set_call_muted(outgoing.id, true);
        assert!(alice.call_info(outgoing.id).unwrap().muted);

        alice.end_call(outgoing.id);
        settle(&[&alice, &bob], || alice.calls().is_empty() && bob.calls().is_empty()).await;
        assert_eq!(call_notices(&alice, alice_chat), [NoticeKind::CallOutgoing]);
        assert_eq!(call_notices(&bob, bob_chat), [NoticeKind::CallIncoming]);
        let mut ends = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::Call(info) = event {
                ends.push(info.state);
            }
        }
        assert_eq!(ends.last(), Some(&CallState::Ended(CallEnd::HungUp)));
    }

    #[tokio::test]
    async fn a_call_can_be_declined_finds_nobody_or_finds_them_busy() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        allow_calls(&alice, &bob, &[]).await;
        let call = alice.start_call(alice_chat).unwrap();
        settle(&[&alice, &bob], || ringing(&bob).is_some()).await;
        bob.end_call(ringing(&bob).unwrap().id);
        let mut events = alice.events();
        settle(&[&alice, &bob], || alice.calls().is_empty() && bob.calls().is_empty()).await;
        assert_eq!(call_notices(&bob, bob_chat), [NoticeKind::CallDeclined]);
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            if let Event::Call(info) = event {
                assert_eq!(info.id, call.id);
                last = Some(info.state);
            }
        }
        assert_eq!(last, Some(CallState::Ended(CallEnd::Declined)));

        // Busy: Bob is talking to Alice when Carol calls.
        let bob_at_carol = carol.add_contact(&bob.contact_code(), "Bob").unwrap();
        let carol_chat = carol.conversation_with(bob_at_carol).unwrap();
        carol.send_text(carol_chat, "hello bob").unwrap();
        settle(&[&carol, &bob], || bob.contacts().unwrap().len() == 2).await;
        let carol_at_bob = contact_at(&bob, carol.address());
        bob.accept_contact(carol_at_bob.id).unwrap();
        allow_calls(&carol, &bob, &[]).await;
        let first = alice.start_call(alice_chat).unwrap();
        settle(&[&alice, &bob], || ringing(&bob).is_some()).await;
        bob.answer_call(ringing(&bob).unwrap().id).unwrap();
        settle(&[&alice, &bob], || alice.call_info(first.id).map(|c| c.state) == Some(CallState::Connected)).await;
        let mut events = carol.events();
        carol.start_call(carol_chat).unwrap();
        settle(&[&alice, &bob, &carol], || carol.calls().is_empty()).await;
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            if let Event::Call(info) = event {
                last = Some(info.state);
            }
        }
        assert_eq!(last, Some(CallState::Ended(CallEnd::Busy)));
        assert_eq!(bob.calls().len(), 1, "still talking to Alice");
        bob.end_call(bob.calls()[0].id);
        settle(&[&alice, &bob], || alice.calls().is_empty() && bob.calls().is_empty()).await;

        // Unreachable: Bob is offline.
        network.set_offline(&bob.address(), true);
        let mut events = alice.events();
        alice.start_call(alice_chat).unwrap();
        settle(&[&alice], || alice.calls().is_empty()).await;
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            if let Event::Call(info) = event {
                last = Some(info.state);
            }
        }
        assert_eq!(last, Some(CallState::Ended(CallEnd::Unreachable)));
    }

    #[tokio::test]
    async fn every_device_rings_the_first_to_answer_takes_it_and_strangers_never_ring() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, _) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let laptop = waiting_device(&network);
        link(&bob, &laptop, &[&alice]).await;
        settle(&[&alice, &bob, &laptop], || targets_of(&alice, bob.address()).contains(&laptop.address())).await;
        allow_calls(&alice, &bob, &[&laptop]).await;
        // The laptop learns the setting from the phone, and tells Alice with a ring key of its own.
        settle(&[&alice, &bob, &laptop], || {
            contact_at(&laptop, alice.address()).calls
                && alice.with(|s| super::consent::ring_key_for(s.db.connection(), &laptop.address())).is_some()
        })
        .await;

        let call = alice.start_call(alice_chat).unwrap();
        settle(&[&alice, &bob, &laptop], || ringing(&bob).is_some() && ringing(&laptop).is_some()).await;
        let mut phone_events = bob.events();
        laptop.answer_call(ringing(&laptop).unwrap().id).unwrap();
        settle(&[&alice, &bob, &laptop], || {
            alice.call_info(call.id).map(|c| c.state) == Some(CallState::Connected) && bob.calls().is_empty()
        })
        .await;
        let mut last = None;
        while let Ok(event) = phone_events.try_recv() {
            if let Event::Call(info) = event {
                last = Some(info.state);
            }
        }
        assert_eq!(last, Some(CallState::Ended(CallEnd::AnsweredElsewhere)));
        let on_laptop = laptop.calls()[0].clone();
        assert!(hear(&alice, call.id, &laptop, on_laptop.id).await);
        laptop.end_call(on_laptop.id);
        settle(&[&alice, &laptop], || alice.calls().is_empty() && laptop.calls().is_empty()).await;

        // Someone Bob never accepted can't make him ring.
        let mallory = device(&network, "Mallory");
        let bob_at_mallory = mallory.add_contact(&bob.contact_code(), "Bob").unwrap();
        mallory.set_verified(bob_at_mallory, true).unwrap();
        mallory.set_calls_allowed(bob_at_mallory, true).unwrap();
        mallory.start_call(mallory.conversation_with(bob_at_mallory).unwrap()).unwrap();
        settle(&[&mallory, &bob, &laptop], || mallory.calls().is_empty()).await;
        assert!(bob.calls().is_empty() && laptop.calls().is_empty());
    }

    #[tokio::test]
    async fn calls_need_both_sides_to_allow_them_and_turning_off_ends_one() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, _) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let bob_at_alice = contact_at(&alice, bob.address());
        assert!(matches!(alice.start_call(alice_chat), Err(EngineError::Invalid("calls not allowed"))));
        assert!(
            matches!(alice.set_calls_allowed(bob_at_alice.id, true), Err(EngineError::Invalid(_))),
            "only a verified contact"
        );
        alice.set_verified(bob_at_alice.id, true).unwrap();
        alice.set_calls_allowed(bob_at_alice.id, true).unwrap();

        // Bob hasn't allowed calls with Alice: nothing rings, and Alice is told.
        let mut events = alice.events();
        alice.start_call(alice_chat).unwrap();
        settle(&[&alice, &bob], || alice.calls().is_empty()).await;
        assert!(bob.calls().is_empty());
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            if let Event::Call(info) = event {
                last = Some(info.state);
            }
        }
        assert_eq!(last, Some(CallState::Ended(CallEnd::NotPermitted)));

        allow_calls(&alice, &bob, &[]).await;
        let call = alice.start_call(alice_chat).unwrap();
        settle(&[&alice, &bob], || ringing(&bob).is_some()).await;
        bob.answer_call(ringing(&bob).unwrap().id).unwrap();
        settle(&[&alice, &bob], || alice.call_info(call.id).map(|c| c.state) == Some(CallState::Connected)).await;
        // Unverifying turns calls off, and ends the call.
        bob.set_verified(contact_at(&bob, alice.address()).id, false).unwrap();
        settle(&[&alice, &bob], || {
            alice.calls().is_empty() && bob.calls().is_empty() && !contact_at(&alice, bob.address()).they_allow_calls
        })
        .await;
        assert!(!contact_at(&bob, alice.address()).calls);
        assert!(alice.with(|s| super::consent::ring_key_for(s.db.connection(), &bob.address())).is_none());
    }

    /// A device whose database is a file, so it can be locked and opened again.
    fn device_on_disk(network: &MemoryNetwork, name: &str, dir: &std::path::Path) -> TestEngine {
        let db = Database::open(&dir.join("niix.db"), &[1; 32]).unwrap();
        let account = Account::generate().unwrap();
        account.save(&db).unwrap();
        let transport = network.join(account.address());
        let engine = Engine::new(db, account, transport, test_blobs());
        engine.set_name(name).unwrap();
        engine.start();
        engine
    }

    /// Opens a device made by [`device_on_disk`] again, as unlocking does.
    fn reopen(network: &MemoryNetwork, dir: &std::path::Path) -> TestEngine {
        let db = Database::open(&dir.join("niix.db"), &[1; 32]).unwrap();
        let account = Account::load(&db).unwrap().unwrap();
        let transport = network.join(account.address());
        let engine = Engine::new(db, account, transport, test_blobs());
        engine.start();
        engine
    }

    #[tokio::test]
    async fn a_locked_device_rings_and_the_call_comes_through_once_unlocked() {
        let network = MemoryNetwork::new();
        let data = tempfile::tempdir().unwrap();
        let (alice, bob) = (device(&network, "Alice"), device_on_disk(&network, "Bob", data.path()));
        let (alice_chat, _) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        allow_calls(&alice, &bob, &[]).await;
        settle(&[&alice, &bob], || {
            alice.with(|s| super::consent::ring_key_for(s.db.connection(), &bob.address())).is_some()
        })
        .await;

        // Bob locks.
        let state = bob.locked_state().unwrap();
        assert_eq!(state.ring_keys.len(), 1);
        bob.shutdown();
        let dir = tempfile::tempdir().unwrap();
        let key = crate::locked::locked_key(&[7; 32]);
        let signals = crate::locked::LockedSignals::default();
        let mut ringing_locked = signals.ringing.subscribe();
        let service =
            crate::locked::LockedService::new(network.join(bob.address()), state, dir.path(), &key, signals.clone());
        service.start();

        let call = alice.start_call(alice_chat).unwrap();
        tokio::time::timeout(Duration::from_secs(10), ringing_locked.wait_for(|r| *r)).await.unwrap().unwrap();
        settle(&[&alice], || alice.call_info(call.id).map(|c| c.state) == Some(CallState::Ringing)).await;

        // Turned down while locked: the call ends as declined, and the ringing stops.
        signals.decline.notify_waiters();
        settle(&[&alice], || alice.calls().is_empty()).await;
        tokio::time::timeout(Duration::from_secs(10), ringing_locked.wait_for(|r| !*r)).await.unwrap().unwrap();

        // Rung again, and answered by unlocking: the offer comes through and is answered.
        let call = alice.start_call(alice_chat).unwrap();
        tokio::time::timeout(Duration::from_secs(10), ringing_locked.wait_for(|r| *r)).await.unwrap().unwrap();
        service.shutdown();
        drop(service);
        let unlocked = reopen(&network, data.path());
        unlocked.answer_next_call(Duration::from_secs(30));
        // The offer is tried again every few seconds.
        let mut connected = false;
        for _ in 0..300 {
            connected = alice.call_info(call.id).map(|c| c.state) == Some(CallState::Connected)
                && unlocked.calls().first().map(|c| c.state) == Some(CallState::Connected);
            if connected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(connected, "answered once unlocked");
        alice.end_call(call.id);
        settle(&[&alice, &unlocked], || alice.calls().is_empty() && unlocked.calls().is_empty()).await;
    }

    #[tokio::test]
    async fn a_nominated_contact_or_another_own_device_can_wipe_and_nobody_else() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let (bob_at_alice, alice_at_bob) = (contact_at(&alice, bob.address()), contact_at(&bob, alice.address()));
        assert!(matches!(bob.wipe_contact(alice_at_bob.id), Err(EngineError::Invalid(_))), "not nominated");
        alice.set_may_wipe(bob_at_alice.id, true).unwrap();
        settle(&[&alice, &bob], || contact_at(&bob, alice.address()).can_wipe).await;
        alice.set_may_wipe(bob_at_alice.id, false).unwrap();
        settle(&[&alice, &bob], || !contact_at(&bob, alice.address()).can_wipe).await;
        // A wipe from someone not nominated (here: no longer) does nothing.
        let payload = Content::of(content::Kind::Wipe(proto::Wipe {})).encode_to_vec();
        bob.with(|s| store::enqueue(s.db.connection(), None, &alice.address(), &payload, now_millis())).unwrap();
        settle(&[&alice, &bob], || {
            bob.with(|s| store::due_recipients(s.db.connection(), i64::MAX)).unwrap().is_empty()
        })
        .await;
        assert!(!alice.wipe_requested());

        alice.set_may_wipe(bob_at_alice.id, true).unwrap();
        settle(&[&alice, &bob], || contact_at(&bob, alice.address()).can_wipe).await;
        let mut events = alice.events();
        bob.wipe_contact(alice_at_bob.id).unwrap();
        settle(&[&alice, &bob], || alice.wipe_requested()).await;
        let mut heard = false;
        while let Ok(event) = events.try_recv() {
            heard |= event == Event::WipeRequested;
        }
        assert!(heard);

        // Another device of the account.
        let laptop = waiting_device(&network);
        link(&bob, &laptop, &[&alice]).await;
        assert!(bob.wipe_own_devices(Duration::from_secs(5)).await);
        settle(&[&bob, &laptop], || laptop.wipe_requested()).await;
        assert!(!bob.wipe_requested());
    }

    #[tokio::test]
    async fn replies_deleting_searching_muting_and_pictures() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();
        let first = bob.messages(bob_chat).unwrap()[0].clone();
        bob.send_reply(bob_chat, "Hi Alice", first.id).unwrap();
        settle(&[&alice, &bob], || texts(&alice, alice_chat).len() == 2).await;
        let reply = alice.messages(alice_chat).unwrap()[1].clone();
        let quoted = reply.reply.unwrap();
        assert_eq!((quoted.body.as_str(), quoted.sender_name), ("hello bob", None), "Alice's own message, quoted");
        assert!(quoted.id.is_some());

        // Search.
        assert_eq!(alice.search(alice_chat, "ALICE").unwrap(), vec![reply.id]);
        assert_eq!(alice.search(alice_chat, "%").unwrap(), Vec::<Id>::new());
        assert!(alice.search(alice_chat, "  ").unwrap().is_empty());

        // Deleting for everyone, only by whoever wrote it.
        let sent = alice.messages(alice_chat).unwrap()[0].clone();
        assert!(matches!(alice.delete_for_everyone(reply.id), Err(EngineError::Invalid(_))));
        alice.delete_for_everyone(sent.id).unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat) == ["Hi Alice"]).await;
        assert_eq!(texts(&alice, alice_chat), ["Hi Alice"]);
        let orphan = alice.messages(alice_chat).unwrap()[0].reply.clone().unwrap();
        assert_eq!(orphan.id, None, "the answered message is gone");
        alice.delete_message(reply.id).unwrap();
        assert!(texts(&alice, alice_chat).is_empty());
        assert_eq!(texts(&bob, bob_chat), ["Hi Alice"], "deleted only here");

        // Muting.
        alice.set_muted(alice_chat, true).unwrap();
        assert!(alice.is_muted(alice_chat));
        assert!(alice.chats().unwrap().iter().any(|c| c.conversation == alice_chat && c.muted));

        // Pictures.
        assert!(matches!(alice.set_picture(Some(b"not an image")), Err(EngineError::Invalid(_))));
        let jpeg = [&[0xffu8, 0xd8, 0xff, 0xe0][..], &[7u8; 100][..]].concat();
        alice.set_picture(Some(&jpeg)).unwrap();
        let alice_at_bob = contact_at(&bob, alice.address());
        settle(&[&alice, &bob], || bob.contact_picture(alice_at_bob.id).is_some()).await;
        assert!(contact_at(&bob, alice.address()).has_picture);
        assert_eq!(bob.contact_picture(alice_at_bob.id).unwrap(), jpeg);
        alice.set_picture(None).unwrap();
        settle(&[&alice, &bob], || bob.contact_picture(alice_at_bob.id).is_none()).await;
    }

    #[tokio::test]
    async fn the_admin_can_hand_the_role_on() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let [at_alice, at_bob, at_carol] = three_in_a_group(&alice, &bob, &carol).await;
        let bob_at_alice = contact_at(&alice, bob.address());
        let carol_at_bob = contact_at(&bob, carol.address());
        assert!(matches!(bob.make_admin(at_bob, carol_at_bob.id), Err(EngineError::Invalid(_))));
        alice.make_admin(at_alice, bob_at_alice.id).unwrap();
        settle(&[&alice, &bob, &carol], || bob.group(at_bob).unwrap().admin_is_me).await;
        assert!(!alice.group(at_alice).unwrap().admin_is_me);
        settle(&[&alice, &bob, &carol], || notices(&carol, at_carol).contains(&NoticeKind::AdminChanged)).await;
        assert!(notices(&bob, at_bob).contains(&NoticeKind::AdminChanged));
        // Only the new admin can remove people now.
        let carol_at_alice = contact_at(&alice, carol.address());
        assert!(matches!(alice.remove_group_member(at_alice, carol_at_alice.id), Err(EngineError::Invalid(_))));
        bob.remove_group_member(at_bob, carol_at_bob.id).unwrap();
        settle(&[&alice, &bob, &carol], || bob.group(at_bob).unwrap().members.len() == 1).await;
    }

    #[tokio::test]
    async fn only_contacts_may_write_announcing_and_cover_traffic() {
        let network = MemoryNetwork::new();
        let (alice, bob, stranger) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Eve"));
        let (alice_chat, bob_chat) = introduce(&alice, &bob).await;
        bob.accept_contact(only_contact(&bob).id).unwrap();

        // Only contacts: a stranger's message is dropped, and their device thinks it arrived.
        bob.set_allowlist_only(true).unwrap();
        assert!(bob.allowlist_only());
        let bob_at_eve = stranger.add_contact(&bob.contact_code(), "Bob").unwrap();
        let eve_chat = stranger.conversation_with(bob_at_eve).unwrap();
        stranger.send_text(eve_chat, "hi, it's Eve").unwrap();
        settle(&[&stranger, &bob], || stranger.messages(eve_chat).unwrap()[0].state == MessageState::Sent).await;
        assert_eq!(bob.contacts().unwrap().len(), 1, "no request appeared");
        alice.send_text(alice_chat, "from a contact").unwrap();
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 2).await;

        // Announcing: Alice's message waits for an offline Bob; his "online" sends it at once.
        network.set_offline(&bob.address(), true);
        alice.send_text(alice_chat, "while you were away").unwrap();
        alice.flush().await;
        network.set_offline(&bob.address(), false);
        alice.with(|s| s.db.connection().execute("UPDATE outbox SET next_try_at = ?1", [i64::MAX / 2])).unwrap();
        bob.set_announce_online(true).unwrap();
        assert!(bob.announce_online());
        settle(&[&alice, &bob], || texts(&bob, bob_chat).len() == 3).await;

        // Cover traffic is thrown away on arrival, and never shows.
        bob.set_cover_traffic(true).unwrap();
        assert!(bob.cover_traffic());
        let padding = vec![9u8; 50];
        let payload = Content::of(content::Kind::Cover(proto::Cover { padding })).encode_to_vec();
        bob.with(|s| store::enqueue_transient(s.db.connection(), &alice.address(), &payload, now_millis())).unwrap();
        settle(&[&alice, &bob], || {
            bob.with(|s| store::due_recipients(s.db.connection(), i64::MAX)).unwrap().is_empty()
        })
        .await;
        assert_eq!(texts(&alice, alice_chat).len(), 3);
    }

    #[tokio::test]
    async fn group_pictures_file_replies_and_a_decoy_account() {
        let network = MemoryNetwork::new();
        let (alice, bob, carol) = (device(&network, "Alice"), device(&network, "Bob"), device(&network, "Carol"));
        let [at_alice, at_bob, _] = three_in_a_group(&alice, &bob, &carol).await;
        let png = [&b"\x89PNG\r\n\x1a\n"[..], &[1u8; 64][..]].concat();
        bob.set_group_picture(at_bob, Some(&png)).unwrap();
        settle(&[&alice, &bob, &carol], || alice.group_picture(at_alice).is_some()).await;
        assert!(group_chat(&alice).unwrap().has_picture);

        let first = alice.messages(at_alice).unwrap().into_iter().find(|m| m.notice.is_none());
        let first = match first {
            Some(m) => m,
            None => {
                alice.send_text(at_alice, "plan?").unwrap();
                alice.messages(at_alice).unwrap().into_iter().find(|m| m.notice.is_none()).unwrap()
            }
        };
        let sent = alice
            .send_file(
                at_alice,
                &mut &b"a file"[..],
                NewFile {
                    kind: AttachmentKind::File,
                    name: "a.txt",
                    mime: "text/plain",
                    duration_ms: 0,
                    caption: "",
                    reply_to: Some(first.id),
                },
            )
            .unwrap();
        assert_eq!(
            alice.messages(at_alice).unwrap().iter().find(|m| m.id == sent).unwrap().reply.as_ref().unwrap().id,
            Some(first.id)
        );
        settle(&[&alice, &bob, &carol], || {
            bob.messages(at_bob)
                .unwrap()
                .iter()
                .any(|m| m.attachment.is_some() && m.reply.as_ref().is_some_and(|q| q.id.is_some()))
        })
        .await;

        let decoy = device(&network, "Dee");
        decoy.seed_decoy(&[DecoyChat { name: "Sam", lines: &[(false, "hello"), (true, "hi")] }]).unwrap();
        let chats = decoy.chats().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(texts(&decoy, chats[0].conversation), ["hello", "hi"]);
        assert!(chats[0].last_at < now_millis());
    }

    #[tokio::test]
    async fn bad_input_is_refused() {
        let network = MemoryNetwork::new();
        let (alice, bob) = (device(&network, "Alice"), device(&network, "Bob"));
        assert!(matches!(alice.add_contact(&alice.contact_code(), "Me"), Err(EngineError::Invalid(_))));
        assert!(matches!(alice.add_contact(&bob.contact_code(), "  "), Err(EngineError::Invalid(_))));
        let bob_id = alice.add_contact(&bob.contact_code(), "Bob").unwrap();
        assert_eq!(alice.add_contact(&bob.contact_code(), "Bobby").unwrap(), bob_id, "adding twice is renaming");
        assert_eq!(only_contact(&alice).name, "Bobby");
        let chat = alice.conversation_with(bob_id).unwrap();
        assert!(matches!(alice.send_text(chat, "   "), Err(EngineError::Invalid(_))));
        assert!(matches!(alice.send_text(chat, &"x".repeat(MAX_TEXT_BYTES + 1)), Err(EngineError::Invalid(_))));
        assert!(matches!(alice.send_text(9999, "hi"), Err(EngineError::NotFound)));
        assert!(matches!(alice.set_timer(chat, MAX_EXPIRE_SECS + 1), Err(EngineError::Invalid(_))));
        assert_eq!(clean_name("  Sam\nSmith  ").unwrap(), "Sam Smith");
        assert_eq!(clean_name(&"x".repeat(200)).unwrap().chars().count(), MAX_NAME_CHARS);
        for attempts in 0..30 {
            let pause = backoff_millis(attempts);
            assert!((4_000..=MAX_RETRY_MILLIS * 12 / 10).contains(&pause), "{attempts}: {pause}");
        }
        // A delivery under a made-up or own address is refused outright.
        let forged =
            proto::Deliver { sender: vec![0; 5], handshake: false, ciphertext: vec![1; 40], certificate: vec![] };
        assert_eq!(bob.receive(&forged), AckStatus::Rejected);
        let own = proto::Deliver { sender: bob.address().public_key_bytes().to_vec(), ..forged };
        assert_eq!(bob.receive(&own), AckStatus::Rejected);
    }
}
