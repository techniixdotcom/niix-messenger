//! The messages two devices exchange, as protobuf.
//!
//! Two layers. [`Frame`] is what travels on the connection and is visible to nobody but the two
//! ends of the onion circuit: a request for a pre-key bundle, an encrypted delivery, and their
//! answers. [`Content`] is what is inside a delivery's ciphertext. Protobuf is used so a newer
//! version can add fields and an older one skips what it doesn't know.

use prost::{Message, Oneof};

/// One frame on a connection.
#[derive(Clone, PartialEq, Message)]
pub struct Frame {
    /// What the frame is.
    #[prost(oneof = "frame::Kind", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11")]
    pub kind: Option<frame::Kind>,
}

/// The kinds of [`Frame`].
pub mod frame {
    use super::*;

    /// What a frame is.
    #[derive(Clone, PartialEq, Oneof)]
    pub enum Kind {
        /// "Send me your pre-key bundle."
        #[prost(message, tag = "1")]
        BundleRequest(BundleRequest),
        /// The bundle, as [`crate::session::Sessions::bundle`] makes it.
        #[prost(bytes, tag = "2")]
        Bundle(Vec<u8>),
        /// An encrypted message.
        #[prost(message, tag = "3")]
        Deliver(Deliver),
        /// The answer to a delivery.
        #[prost(message, tag = "4")]
        Ack(Ack),
        /// "I have this attachment's ciphertext for you."
        #[prost(message, tag = "5")]
        BlobOffer(BlobOffer),
        /// The answer to an offer: send it from here, I have it, or no.
        #[prost(message, tag = "6")]
        BlobWant(BlobWant),
        /// A piece of the ciphertext.
        #[prost(message, tag = "7")]
        BlobChunk(BlobChunk),
        /// Whether the whole ciphertext arrived and is what was promised.
        #[prost(message, tag = "8")]
        BlobDone(BlobDone),
        /// "I am calling you": a sealed [`CallOffer`]. From here on the connection carries the
        /// call, encrypted with the key in the offer.
        #[prost(message, tag = "9")]
        CallOpen(Deliver),
        /// "I am calling you", to a locked device that can't read an offer: a token made with
        /// the ring key that device gave this caller (see [`CallPermission`]).
        #[prost(message, tag = "10")]
        CallRing(CallRing),
        /// A locked device's answer to a ring.
        #[prost(message, tag = "11")]
        RingAnswer(RingAnswer),
    }
}

/// A request for the other device's pre-key bundle.
#[derive(Clone, PartialEq, Message)]
pub struct BundleRequest {}

/// An encrypted message and who it claims to be from.
#[derive(Clone, PartialEq, Message)]
pub struct Deliver {
    /// The sender's onion public key (its address). A claim, proven by the ciphertext.
    #[prost(bytes = "vec", tag = "1")]
    pub sender: Vec<u8>,
    /// True if the ciphertext carries a handshake.
    #[prost(bool, tag = "2")]
    pub handshake: bool,
    /// The ciphertext.
    #[prost(bytes = "vec", tag = "3")]
    pub ciphertext: Vec<u8>,
    /// With a handshake: the sender's account certificate.
    #[prost(bytes = "vec", tag = "4")]
    pub certificate: Vec<u8>,
}

/// The answer to a [`Deliver`].
#[derive(Clone, PartialEq, Message)]
pub struct Ack {
    /// What became of the delivery.
    #[prost(enumeration = "AckStatus", tag = "1")]
    pub status: i32,
}

/// What became of a delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum AckStatus {
    /// Not a status a current version sends.
    Unknown = 0,
    /// Decrypted and stored. The sender can stop retrying.
    Stored = 1,
    /// The receiver has no session this fits: start a new one and send again.
    Reset = 2,
    /// Refused, and sending again won't help.
    Rejected = 3,
}

/// An attachment's ciphertext, offered.
#[derive(Clone, PartialEq, Message)]
pub struct BlobOffer {
    /// The SHA-256 of the ciphertext.
    #[prost(bytes = "vec", tag = "1")]
    pub digest: Vec<u8>,
    /// Its size.
    #[prost(uint64, tag = "2")]
    pub size: u64,
}

/// The answer to a [`BlobOffer`].
#[derive(Clone, PartialEq, Message)]
pub struct BlobWant {
    /// What the receiver wants done.
    #[prost(enumeration = "BlobAnswer", tag = "1")]
    pub answer: i32,
    /// With "send": how many bytes the receiver already has, so the sender starts there.
    #[prost(uint64, tag = "2")]
    pub offset: u64,
}

/// What a receiver wants done with an offered ciphertext.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum BlobAnswer {
    /// Not an answer a current version gives.
    Unknown = 0,
    /// Send it, from the offset given.
    Send = 1,
    /// It is already here.
    Have = 2,
    /// It isn't wanted: no message asks for it, or its sender isn't an accepted contact.
    Refuse = 3,
}

/// A piece of an attachment's ciphertext.
#[derive(Clone, PartialEq, Message)]
pub struct BlobChunk {
    /// The bytes.
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
    /// True on the final piece.
    #[prost(bool, tag = "2")]
    pub last: bool,
}

/// The end of a ciphertext's transfer.
#[derive(Clone, PartialEq, Message)]
pub struct BlobDone {
    /// True if the receiver now has the whole ciphertext, verified.
    #[prost(bool, tag = "1")]
    pub ok: bool,
}

/// What is inside a delivery's ciphertext.
#[derive(Clone, PartialEq, Message)]
pub struct Content {
    /// What the content is.
    #[prost(
        oneof = "content::Kind",
        tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23"
    )]
    pub kind: Option<content::Kind>,
}

/// The kinds of [`Content`].
pub mod content {
    use super::*;

    /// What a content is.
    #[derive(Clone, PartialEq, Oneof)]
    pub enum Kind {
        /// A text message.
        #[prost(message, tag = "1")]
        Text(Text),
        /// "I have read these."
        #[prost(message, tag = "2")]
        Read(Read),
        /// "Messages in this chat now disappear after this long."
        #[prost(message, tag = "3")]
        Timer(Timer),
        /// A message that carries a file.
        #[prost(message, tag = "4")]
        File(File),
        /// "This group now has this name and these members."
        #[prost(message, tag = "5")]
        GroupUpdate(GroupUpdate),
        /// "I have left this group."
        #[prost(message, tag = "6")]
        GroupLeave(GroupLeave),
        /// "These are all the devices of this account." Signed by the account.
        #[prost(message, tag = "7")]
        DeviceList(DeviceList),
        /// To a device being linked: the account it now belongs to, and what it needs to start.
        #[prost(message, tag = "8")]
        Provision(Provision),
        /// From a device being linked: its consent to belong to the account.
        #[prost(message, tag = "9")]
        LinkAccept(LinkAccept),
        /// To this account's other devices: "I sent this."
        #[prost(message, tag = "10")]
        Transcript(Transcript),
        /// To this account's other devices: "I have read these."
        #[prost(message, tag = "11")]
        ReadSync(Read),
        /// To this account's other devices: "this contact is now like this."
        #[prost(message, tag = "12")]
        ContactSync(ContactSync),
        /// To this account's other devices: "my name is now this."
        #[prost(message, tag = "13")]
        ProfileSync(ProfileSync),
        /// "I am calling you", only ever in a [`frame::Kind::CallOpen`].
        #[prost(message, tag = "14")]
        CallOffer(CallOffer),
        /// "When you can't reach me, leave what you send in this mailbox, on these relays."
        #[prost(message, tag = "15")]
        NostrInbox(NostrInbox),
        /// "You may call me", or no longer, with the key to ring this device while it is locked.
        #[prost(message, tag = "16")]
        CallPermission(CallPermission),
        /// "You may erase my device from afar", or no longer.
        #[prost(message, tag = "17")]
        WipeNomination(WipeNomination),
        /// "Erase your device": honoured only from someone who was given the right to.
        #[prost(message, tag = "18")]
        Wipe(Wipe),
        /// "Delete this message I sent", for everyone who has it.
        #[prost(message, tag = "19")]
        Delete(Delete),
        /// The sender's profile picture, or that it has none any more.
        #[prost(message, tag = "20")]
        Picture(Picture),
        /// "I am back online": send what waits for me now.
        #[prost(message, tag = "21")]
        Online(Online),
        /// Nothing: cover traffic, dropped on arrival.
        #[prost(message, tag = "22")]
        Cover(Cover),
        /// A group's picture, or that it has none any more.
        #[prost(message, tag = "23")]
        GroupPicture(GroupPicture),
    }
}

/// A text message.
#[derive(Clone, PartialEq, Message)]
pub struct Text {
    /// Sixteen random bytes naming the message, the same on both devices.
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
    /// When it was written, in milliseconds since 1970, by the sender's clock.
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    /// The text.
    #[prost(string, tag = "3")]
    pub body: String,
    /// Seconds after being read that it disappears, or 0 for never.
    #[prost(uint32, tag = "4")]
    pub expire_secs: u32,
    /// The name the sender goes by, so a first message from someone new can say who it is.
    #[prost(string, tag = "5")]
    pub sender_name: String,
    /// The group this was written in; empty for a one-to-one chat.
    #[prost(bytes = "vec", tag = "6")]
    pub group_id: Vec<u8>,
    /// The id of the message this answers, if it is a reply. Only the id travels: each side
    /// shows the message it has under that id.
    #[prost(bytes = "vec", tag = "7")]
    pub reply_to: Vec<u8>,
}

/// A message that carries a file. The file's ciphertext travels separately; this says what it
/// is and holds the key to it.
#[derive(Clone, PartialEq, Message)]
pub struct File {
    /// Sixteen random bytes naming the message.
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
    /// When it was written, by the sender's clock.
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    /// Text sent with the file; may be empty.
    #[prost(string, tag = "3")]
    pub caption: String,
    /// Seconds after being read that it disappears, or 0 for never.
    #[prost(uint32, tag = "4")]
    pub expire_secs: u32,
    /// The name the sender goes by.
    #[prost(string, tag = "5")]
    pub sender_name: String,
    /// 0 a file, 1 a picture, 2 a voice message.
    #[prost(uint32, tag = "6")]
    pub kind: u32,
    /// The file's name, without a path.
    #[prost(string, tag = "7")]
    pub name: String,
    /// Its media type.
    #[prost(string, tag = "8")]
    pub mime: String,
    /// Its size.
    #[prost(uint64, tag = "9")]
    pub size: u64,
    /// The key its ciphertext is encrypted with.
    #[prost(bytes = "vec", tag = "10")]
    pub key: Vec<u8>,
    /// The SHA-256 of its ciphertext.
    #[prost(bytes = "vec", tag = "11")]
    pub digest: Vec<u8>,
    /// For a voice message, its length in milliseconds.
    #[prost(uint32, tag = "12")]
    pub duration_ms: u32,
    /// The group this was written in; empty for a one-to-one chat.
    #[prost(bytes = "vec", tag = "13")]
    pub group_id: Vec<u8>,
    /// The id of the message this answers, if it is a reply.
    #[prost(bytes = "vec", tag = "14")]
    pub reply_to: Vec<u8>,
}

/// One member of a group.
#[derive(Clone, PartialEq, Message)]
pub struct Member {
    /// Their onion public key (their address).
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    /// The name they go by.
    #[prost(string, tag = "2")]
    pub name: String,
}

/// The state of a group, sent by a member to every member whenever it changes.
#[derive(Clone, PartialEq, Message)]
pub struct GroupUpdate {
    /// Sixteen random bytes naming the group.
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
    /// Its name.
    #[prost(string, tag = "2")]
    pub name: String,
    /// Everyone in it, the sender included.
    #[prost(message, repeated, tag = "3")]
    pub members: Vec<Member>,
    /// Counts up with every change; an update that isn't newer than what a device has is ignored.
    #[prost(uint64, tag = "4")]
    pub revision: u64,
    /// The address of the member who may remove others.
    #[prost(bytes = "vec", tag = "5")]
    pub admin: Vec<u8>,
}

/// A member's goodbye.
#[derive(Clone, PartialEq, Message)]
pub struct GroupLeave {
    /// The group being left.
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
}

/// One device of an account, and its consent to belong to it.
#[derive(Clone, PartialEq, Message)]
pub struct DeviceEntry {
    /// The device's onion public key.
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    /// The device's signature over the account's address: without it, an account could claim
    /// someone else's device as its own.
    #[prost(bytes = "vec", tag = "2")]
    pub endorsement: Vec<u8>,
}

/// Every device of an account besides the main one, signed by the main one's onion key.
#[derive(Clone, PartialEq, Message)]
pub struct DeviceList {
    /// The account: its main device's onion public key.
    #[prost(bytes = "vec", tag = "1")]
    pub account: Vec<u8>,
    /// Counts up with every change.
    #[prost(uint64, tag = "2")]
    pub revision: u64,
    /// The linked devices.
    #[prost(message, repeated, tag = "3")]
    pub devices: Vec<DeviceEntry>,
    /// The account key's signature over all of the above.
    #[prost(bytes = "vec", tag = "4")]
    pub signature: Vec<u8>,
}

/// What a device being linked is given.
#[derive(Clone, PartialEq, Message)]
pub struct Provision {
    /// The secret from the device's link code: proof the user typed it into the sender.
    #[prost(bytes = "vec", tag = "1")]
    pub secret: Vec<u8>,
    /// The account's current device list.
    #[prost(message, optional, tag = "2")]
    pub devices: Option<DeviceList>,
    /// The main device's Signal identity key, for the account's contact code.
    #[prost(bytes = "vec", tag = "3")]
    pub account_identity: Vec<u8>,
    /// The user's name.
    #[prost(string, tag = "4")]
    pub name: String,
    /// Every contact.
    #[prost(message, repeated, tag = "5")]
    pub contacts: Vec<ContactSync>,
    /// Every group.
    #[prost(message, repeated, tag = "6")]
    pub groups: Vec<GroupSnapshot>,
}

/// A group as it stands, for a device being linked.
#[derive(Clone, PartialEq, Message)]
pub struct GroupSnapshot {
    /// Its name, members and revision.
    #[prost(message, optional, tag = "1")]
    pub state: Option<GroupUpdate>,
    /// Whether the user has taken it up.
    #[prost(bool, tag = "2")]
    pub accepted: bool,
    /// Whether this account has left it.
    #[prost(bool, tag = "3")]
    pub left: bool,
}

/// A linked device's consent to belong to an account.
#[derive(Clone, PartialEq, Message)]
pub struct LinkAccept {
    /// The device's signature over the account's address.
    #[prost(bytes = "vec", tag = "1")]
    pub endorsement: Vec<u8>,
}

/// A copy of something this account sent, for its other devices.
#[derive(Clone, PartialEq, Message)]
pub struct Transcript {
    /// Who it went to: the contact's account address, or empty for a group (the group's id is
    /// in the content).
    #[prost(bytes = "vec", tag = "1")]
    pub peer: Vec<u8>,
    /// The content as it was sent: a text, a file or a timer change.
    #[prost(bytes = "vec", tag = "2")]
    pub content: Vec<u8>,
}

/// A contact as it now is, for this account's other devices.
#[derive(Clone, PartialEq, Message)]
pub struct ContactSync {
    /// Their account address.
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    /// What the user calls them.
    #[prost(string, tag = "2")]
    pub name: String,
    /// Their identity key, if known.
    #[prost(bytes = "vec", tag = "3")]
    pub identity_key: Vec<u8>,
    /// Accepted, not a request.
    #[prost(bool, tag = "4")]
    pub accepted: bool,
    /// Blocked.
    #[prost(bool, tag = "5")]
    pub blocked: bool,
    /// Safety numbers compared.
    #[prost(bool, tag = "6")]
    pub verified: bool,
    /// Deleted: the rest is empty.
    #[prost(bool, tag = "7")]
    pub deleted: bool,
    /// Their signed device list, if they have linked devices.
    #[prost(message, optional, tag = "8")]
    pub devices: Option<DeviceList>,
    /// Calls with them allowed.
    #[prost(bool, tag = "9")]
    pub calls: bool,
}

/// The user's name, for this account's other devices.
#[derive(Clone, PartialEq, Message)]
pub struct ProfileSync {
    /// The name.
    #[prost(string, tag = "1")]
    pub name: String,
}

/// A mailbox on Nostr relays for the receiving device to leave envelopes in when this one
/// can't be reached. An empty secret withdraws it.
#[derive(Clone, PartialEq, Message)]
pub struct NostrInbox {
    /// The mailbox's secret: 32 random bytes, or none.
    #[prost(bytes = "vec", tag = "1")]
    pub secret: Vec<u8>,
    /// The relays this device listens on.
    #[prost(string, repeated, tag = "2")]
    pub relays: Vec<String>,
}

/// Whether calls are allowed, sent to each of a contact's devices from each of this account's.
#[derive(Clone, PartialEq, Message)]
pub struct CallPermission {
    /// True if the sender may be called by the receiver.
    #[prost(bool, tag = "1")]
    pub allowed: bool,
    /// With `allowed`: 32 bytes for ringing the sending device while it is locked. It can do
    /// nothing else.
    #[prost(bytes = "vec", tag = "2")]
    pub ring_key: Vec<u8>,
}

/// Whether the receiver may erase the sender's device from afar.
#[derive(Clone, PartialEq, Message)]
pub struct WipeNomination {
    /// True to let them; false to take it back.
    #[prost(bool, tag = "1")]
    pub allowed: bool,
}

/// "Erase your device."
#[derive(Clone, PartialEq, Message)]
pub struct Wipe {}

/// "I am back online."
#[derive(Clone, PartialEq, Message)]
pub struct Online {}

/// Cover traffic: random bytes, thrown away on arrival.
#[derive(Clone, PartialEq, Message)]
pub struct Cover {
    /// Random padding, of random length.
    #[prost(bytes = "vec", tag = "1")]
    pub padding: Vec<u8>,
}

/// A group's picture, like [`Picture`] for a person.
#[derive(Clone, PartialEq, Message)]
pub struct GroupPicture {
    /// The group.
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
    /// The image; empty to take it away.
    #[prost(bytes = "vec", tag = "2")]
    pub image: Vec<u8>,
}

/// Deletes a message the sender wrote, everywhere.
#[derive(Clone, PartialEq, Message)]
pub struct Delete {
    /// The message's id.
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
}

/// A profile picture: a square JPEG or PNG of at most [`crate::store::MAX_PICTURE_BYTES`], or
/// nothing to take it away.
#[derive(Clone, PartialEq, Message)]
pub struct Picture {
    /// The image.
    #[prost(bytes = "vec", tag = "1")]
    pub image: Vec<u8>,
}

/// A ring, for a locked device: when it was made (milliseconds since 1970, big-endian, 8
/// bytes), 16 random bytes, and an HMAC-SHA256 over both and the device's address, keyed with a
/// ring key.
#[derive(Clone, PartialEq, Message)]
pub struct CallRing {
    /// The token.
    #[prost(bytes = "vec", tag = "1")]
    pub token: Vec<u8>,
}

/// A locked device's answer to a ring.
#[derive(Clone, PartialEq, Message)]
pub struct RingAnswer {
    /// It rings.
    #[prost(bool, tag = "1")]
    pub ringing: bool,
    /// The user turned it down.
    #[prost(bool, tag = "2")]
    pub declined: bool,
}

/// What receiving while locked needs, kept on this device only (see `locked`).
#[derive(Clone, PartialEq, Message)]
pub struct LockedState {
    /// The onion service's key seed.
    #[prost(bytes = "vec", tag = "1")]
    pub onion_seed: Vec<u8>,
    /// The mailboxes listened on.
    #[prost(message, repeated, tag = "2")]
    pub mailboxes: Vec<LockedMailbox>,
    /// The relays listened on.
    #[prost(string, repeated, tag = "3")]
    pub relays: Vec<String>,
    /// The seed decoy buckets come from.
    #[prost(bytes = "vec", tag = "4")]
    pub decoy_seed: Vec<u8>,
    /// When each relay last sent everything it had.
    #[prost(message, repeated, tag = "5")]
    pub caught_up: Vec<LockedCaughtUp>,
    /// The ring keys of the contacts allowed to call, without saying whose.
    #[prost(bytes = "vec", repeated, tag = "6")]
    pub ring_keys: Vec<Vec<u8>>,
}

/// A mailbox listened on while locked.
#[derive(Clone, PartialEq, Message)]
pub struct LockedMailbox {
    /// The device it is for.
    #[prost(string, tag = "1")]
    pub device: String,
    /// Its secret.
    #[prost(bytes = "vec", tag = "2")]
    pub secret: Vec<u8>,
}

/// When a relay last sent everything it had.
#[derive(Clone, PartialEq, Message)]
pub struct LockedCaughtUp {
    /// The relay.
    #[prost(string, tag = "1")]
    pub relay: String,
    /// Seconds since 1970.
    #[prost(uint64, tag = "2")]
    pub at: u64,
}

/// The start of a call, sealed like a message so that only the callee can read it and only
/// the caller can have sent it.
#[derive(Clone, PartialEq, Message)]
pub struct CallOffer {
    /// Names the call: sixteen random bytes.
    #[prost(bytes = "vec", tag = "1")]
    pub call_id: Vec<u8>,
    /// The secret the call's own encryption keys come from: 32 random bytes.
    #[prost(bytes = "vec", tag = "2")]
    pub key: Vec<u8>,
    /// When the call was started, by the caller's clock. An old offer doesn't ring.
    #[prost(uint64, tag = "3")]
    pub sent_at: u64,
}

/// Why a call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum CallEndReason {
    /// Not said, or a reason this version doesn't know.
    Unknown = 0,
    /// Hung up.
    HungUp = 1,
    /// Turned down.
    Declined = 2,
    /// Already in another call.
    Busy = 3,
    /// Answered on another device of the same account.
    AnsweredElsewhere = 4,
    /// Rang too long without an answer.
    NoAnswer = 5,
    /// The callee hasn't allowed calls from the caller, or hasn't verified them.
    NotPermitted = 6,
}

/// What travels inside a call, each one encrypted on its own.
#[derive(Clone, PartialEq, Message)]
pub struct CallSignal {
    /// What it is.
    #[prost(oneof = "call_signal::Kind", tags = "1, 2, 3, 4, 5")]
    pub kind: Option<call_signal::Kind>,
}

/// The kinds of [`CallSignal`].
pub mod call_signal {
    /// What a call signal carries.
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Kind {
        /// From the callee: "it is ringing here".
        #[prost(message, tag = "1")]
        Ringing(super::Empty),
        /// From the callee: "answered".
        #[prost(message, tag = "2")]
        Accept(super::Empty),
        /// From either: "this call is over", and why.
        #[prost(enumeration = "super::CallEndReason", tag = "3")]
        End(i32),
        /// From either: sound.
        #[prost(message, tag = "4")]
        Audio(super::CallAudio),
        /// From either, while nothing else goes: "still here".
        #[prost(message, tag = "5")]
        Ping(super::Empty),
    }
}

/// Nothing: a signal whose kind says it all.
#[derive(Clone, PartialEq, Message)]
pub struct Empty {}

/// A few Opus frames of sound.
#[derive(Clone, PartialEq, Message)]
pub struct CallAudio {
    /// The first frame's number; numbers count up by one per frame.
    #[prost(uint32, tag = "1")]
    pub seq: u32,
    /// The Opus frames, 20 ms each.
    #[prost(bytes = "vec", repeated, tag = "2")]
    pub frames: Vec<Vec<u8>>,
}

/// A read receipt.
#[derive(Clone, PartialEq, Message)]
pub struct Read {
    /// The ids of the messages that were read.
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub ids: Vec<Vec<u8>>,
}

/// A change of the disappearing-message timer.
#[derive(Clone, PartialEq, Message)]
pub struct Timer {
    /// The new setting in seconds, or 0 for off.
    #[prost(uint32, tag = "1")]
    pub expire_secs: u32,
    /// When it was changed, by the sender's clock.
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    /// The group it applies to; empty for a one-to-one chat.
    #[prost(bytes = "vec", tag = "3")]
    pub group_id: Vec<u8>,
}

impl Frame {
    /// A frame of the given kind.
    pub fn of(kind: frame::Kind) -> Self {
        Self { kind: Some(kind) }
    }
}

impl Content {
    /// Content of the given kind.
    pub fn of(kind: content::Kind) -> Self {
        Self { kind: Some(kind) }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_content_round_trip() {
        let frame = Frame::of(frame::Kind::Deliver(Deliver {
            sender: vec![1; 32],
            handshake: true,
            ciphertext: vec![2; 100],
            certificate: vec![3; 64],
        }));
        assert_eq!(Frame::decode(frame.encode_to_vec().as_slice()).unwrap(), frame);
        for frame in [
            Frame::of(frame::Kind::CallRing(CallRing { token: vec![4; 56] })),
            Frame::of(frame::Kind::RingAnswer(RingAnswer { ringing: false, declined: true })),
        ] {
            assert_eq!(Frame::decode(frame.encode_to_vec().as_slice()).unwrap(), frame);
        }
        let content = Content::of(content::Kind::Text(Text {
            id: vec![7; 16],
            sent_at: 1_700_000_000_000,
            body: "héllo".into(),
            expire_secs: 60,
            sender_name: "Sam".into(),
            group_id: Vec::new(),
            reply_to: vec![8; 16],
        }));
        assert_eq!(Content::decode(content.encode_to_vec().as_slice()).unwrap(), content);
    }

    #[test]
    fn every_content_kind_round_trips() {
        // Each kind must be listed in the oneof's tags, or it silently decodes as nothing.
        let kinds = [
            content::Kind::Text(Text::default()),
            content::Kind::Read(Read::default()),
            content::Kind::Timer(Timer::default()),
            content::Kind::File(File::default()),
            content::Kind::GroupUpdate(GroupUpdate::default()),
            content::Kind::GroupLeave(GroupLeave::default()),
            content::Kind::DeviceList(DeviceList::default()),
            content::Kind::Provision(Provision::default()),
            content::Kind::LinkAccept(LinkAccept::default()),
            content::Kind::Transcript(Transcript::default()),
            content::Kind::ReadSync(Read::default()),
            content::Kind::ContactSync(ContactSync::default()),
            content::Kind::ProfileSync(ProfileSync::default()),
            content::Kind::CallOffer(CallOffer::default()),
            content::Kind::NostrInbox(NostrInbox { secret: vec![1; 32], relays: vec!["wss://a.io".into()] }),
            content::Kind::CallPermission(CallPermission { allowed: true, ring_key: vec![2; 32] }),
            content::Kind::WipeNomination(WipeNomination { allowed: true }),
            content::Kind::Wipe(Wipe {}),
            content::Kind::Delete(Delete { id: vec![3; 16] }),
            content::Kind::Picture(Picture { image: vec![0xff, 0xd8, 0xff] }),
            content::Kind::Online(Online {}),
            content::Kind::Cover(Cover { padding: vec![1; 40] }),
            content::Kind::GroupPicture(GroupPicture { group_id: vec![2; 16], image: Vec::new() }),
        ];
        for kind in kinds {
            let content = Content::of(kind);
            assert_eq!(Content::decode(content.encode_to_vec().as_slice()).unwrap(), content);
        }
    }

    #[test]
    fn unknown_fields_and_kinds_are_skipped_not_fatal() {
        // A frame of a kind this version doesn't know (field 15) decodes to "no kind".
        let future = [0x7a, 0x02, 0x08, 0x01];
        assert_eq!(Frame::decode(&future[..]).unwrap().kind, None);
        // An ack with a status from the future reads as unknown rather than failing.
        let ack = Ack { status: 99 };
        assert_eq!(AckStatus::try_from(ack.status).unwrap_or(AckStatus::Unknown), AckStatus::Unknown);
        assert!(Frame::decode(&[0xff, 0xff, 0xff][..]).is_err());
    }
}
