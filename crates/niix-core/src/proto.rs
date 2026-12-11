use prost::{Message, Oneof};

#[derive(Clone, PartialEq, Message)]
pub struct Frame {
    #[prost(oneof = "frame::Kind", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11")]
    pub kind: Option<frame::Kind>,
}

pub mod frame {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Kind {
        #[prost(message, tag = "1")]
        BundleRequest(BundleRequest),
        #[prost(bytes, tag = "2")]
        Bundle(Vec<u8>),
        #[prost(message, tag = "3")]
        Deliver(Deliver),
        #[prost(message, tag = "4")]
        Ack(Ack),
        #[prost(message, tag = "5")]
        BlobOffer(BlobOffer),
        #[prost(message, tag = "6")]
        BlobWant(BlobWant),
        #[prost(message, tag = "7")]
        BlobChunk(BlobChunk),
        #[prost(message, tag = "8")]
        BlobDone(BlobDone),
        #[prost(message, tag = "9")]
        CallOpen(Deliver),
        #[prost(message, tag = "10")]
        CallRing(CallRing),
        #[prost(message, tag = "11")]
        RingAnswer(RingAnswer),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct BundleRequest {}

#[derive(Clone, PartialEq, Message)]
pub struct Deliver {
    #[prost(bytes = "vec", tag = "1")]
    pub sender: Vec<u8>,
    #[prost(bool, tag = "2")]
    pub handshake: bool,
    #[prost(bytes = "vec", tag = "3")]
    pub ciphertext: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub certificate: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Ack {
    #[prost(enumeration = "AckStatus", tag = "1")]
    pub status: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum AckStatus {
    Unknown = 0,
    Stored = 1,
    Reset = 2,
    Rejected = 3,
}

#[derive(Clone, PartialEq, Message)]
pub struct BlobOffer {
    #[prost(bytes = "vec", tag = "1")]
    pub digest: Vec<u8>,
    #[prost(uint64, tag = "2")]
    pub size: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct BlobWant {
    #[prost(enumeration = "BlobAnswer", tag = "1")]
    pub answer: i32,
    #[prost(uint64, tag = "2")]
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum BlobAnswer {
    Unknown = 0,
    Send = 1,
    Have = 2,
    Refuse = 3,
}

#[derive(Clone, PartialEq, Message)]
pub struct BlobChunk {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
    #[prost(bool, tag = "2")]
    pub last: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct BlobDone {
    #[prost(bool, tag = "1")]
    pub ok: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Content {
    #[prost(
        oneof = "content::Kind",
        tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23"
    )]
    pub kind: Option<content::Kind>,
}

pub mod content {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Kind {
        #[prost(message, tag = "1")]
        Text(Text),
        #[prost(message, tag = "2")]
        Read(Read),
        #[prost(message, tag = "3")]
        Timer(Timer),
        #[prost(message, tag = "4")]
        File(File),
        #[prost(message, tag = "5")]
        GroupUpdate(GroupUpdate),
        #[prost(message, tag = "6")]
        GroupLeave(GroupLeave),
        #[prost(message, tag = "7")]
        DeviceList(DeviceList),
        #[prost(message, tag = "8")]
        Provision(Provision),
        #[prost(message, tag = "9")]
        LinkAccept(LinkAccept),
        #[prost(message, tag = "10")]
        Transcript(Transcript),
        #[prost(message, tag = "11")]
        ReadSync(Read),
        #[prost(message, tag = "12")]
        ContactSync(ContactSync),
        #[prost(message, tag = "13")]
        ProfileSync(ProfileSync),
        #[prost(message, tag = "14")]
        CallOffer(CallOffer),
        #[prost(message, tag = "15")]
        NostrInbox(NostrInbox),
        #[prost(message, tag = "16")]
        CallPermission(CallPermission),
        #[prost(message, tag = "17")]
        WipeNomination(WipeNomination),
        #[prost(message, tag = "18")]
        Wipe(Wipe),
        #[prost(message, tag = "19")]
        Delete(Delete),
        #[prost(message, tag = "20")]
        Picture(Picture),
        #[prost(message, tag = "21")]
        Online(Online),
        #[prost(message, tag = "22")]
        Cover(Cover),
        #[prost(message, tag = "23")]
        GroupPicture(GroupPicture),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Text {
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    #[prost(string, tag = "3")]
    pub body: String,
    #[prost(uint32, tag = "4")]
    pub expire_secs: u32,
    #[prost(string, tag = "5")]
    pub sender_name: String,
    #[prost(bytes = "vec", tag = "6")]
    pub group_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "7")]
    pub reply_to: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct File {
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    #[prost(string, tag = "3")]
    pub caption: String,
    #[prost(uint32, tag = "4")]
    pub expire_secs: u32,
    #[prost(string, tag = "5")]
    pub sender_name: String,
    #[prost(uint32, tag = "6")]
    pub kind: u32,
    #[prost(string, tag = "7")]
    pub name: String,
    #[prost(string, tag = "8")]
    pub mime: String,
    #[prost(uint64, tag = "9")]
    pub size: u64,
    #[prost(bytes = "vec", tag = "10")]
    pub key: Vec<u8>,
    #[prost(bytes = "vec", tag = "11")]
    pub digest: Vec<u8>,
    #[prost(uint32, tag = "12")]
    pub duration_ms: u32,
    #[prost(bytes = "vec", tag = "13")]
    pub group_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "14")]
    pub reply_to: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Member {
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    #[prost(string, tag = "2")]
    pub name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct GroupUpdate {
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(message, repeated, tag = "3")]
    pub members: Vec<Member>,
    #[prost(uint64, tag = "4")]
    pub revision: u64,
    #[prost(bytes = "vec", tag = "5")]
    pub admin: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GroupLeave {
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct DeviceEntry {
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub endorsement: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct DeviceList {
    #[prost(bytes = "vec", tag = "1")]
    pub account: Vec<u8>,
    #[prost(uint64, tag = "2")]
    pub revision: u64,
    #[prost(message, repeated, tag = "3")]
    pub devices: Vec<DeviceEntry>,
    #[prost(bytes = "vec", tag = "4")]
    pub signature: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Provision {
    #[prost(bytes = "vec", tag = "1")]
    pub secret: Vec<u8>,
    #[prost(message, optional, tag = "2")]
    pub devices: Option<DeviceList>,
    #[prost(bytes = "vec", tag = "3")]
    pub account_identity: Vec<u8>,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(message, repeated, tag = "5")]
    pub contacts: Vec<ContactSync>,
    #[prost(message, repeated, tag = "6")]
    pub groups: Vec<GroupSnapshot>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GroupSnapshot {
    #[prost(message, optional, tag = "1")]
    pub state: Option<GroupUpdate>,
    #[prost(bool, tag = "2")]
    pub accepted: bool,
    #[prost(bool, tag = "3")]
    pub left: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct LinkAccept {
    #[prost(bytes = "vec", tag = "1")]
    pub endorsement: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Transcript {
    #[prost(bytes = "vec", tag = "1")]
    pub peer: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub content: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ContactSync {
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(bytes = "vec", tag = "3")]
    pub identity_key: Vec<u8>,
    #[prost(bool, tag = "4")]
    pub accepted: bool,
    #[prost(bool, tag = "5")]
    pub blocked: bool,
    #[prost(bool, tag = "6")]
    pub verified: bool,
    #[prost(bool, tag = "7")]
    pub deleted: bool,
    #[prost(message, optional, tag = "8")]
    pub devices: Option<DeviceList>,
    #[prost(bool, tag = "9")]
    pub calls: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProfileSync {
    #[prost(string, tag = "1")]
    pub name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct NostrInbox {
    #[prost(bytes = "vec", tag = "1")]
    pub secret: Vec<u8>,
    #[prost(string, repeated, tag = "2")]
    pub relays: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CallPermission {
    #[prost(bool, tag = "1")]
    pub allowed: bool,
    #[prost(bytes = "vec", tag = "2")]
    pub ring_key: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct WipeNomination {
    #[prost(bool, tag = "1")]
    pub allowed: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Wipe {}

#[derive(Clone, PartialEq, Message)]
pub struct Online {}

#[derive(Clone, PartialEq, Message)]
pub struct Cover {
    #[prost(bytes = "vec", tag = "1")]
    pub padding: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GroupPicture {
    #[prost(bytes = "vec", tag = "1")]
    pub group_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub image: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Delete {
    #[prost(bytes = "vec", tag = "1")]
    pub id: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Picture {
    #[prost(bytes = "vec", tag = "1")]
    pub image: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CallRing {
    #[prost(bytes = "vec", tag = "1")]
    pub token: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RingAnswer {
    #[prost(bool, tag = "1")]
    pub ringing: bool,
    #[prost(bool, tag = "2")]
    pub declined: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct LockedState {
    #[prost(bytes = "vec", tag = "1")]
    pub onion_seed: Vec<u8>,
    #[prost(message, repeated, tag = "2")]
    pub mailboxes: Vec<LockedMailbox>,
    #[prost(string, repeated, tag = "3")]
    pub relays: Vec<String>,
    #[prost(bytes = "vec", tag = "4")]
    pub decoy_seed: Vec<u8>,
    #[prost(message, repeated, tag = "5")]
    pub caught_up: Vec<LockedCaughtUp>,
    #[prost(bytes = "vec", repeated, tag = "6")]
    pub ring_keys: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LockedMailbox {
    #[prost(string, tag = "1")]
    pub device: String,
    #[prost(bytes = "vec", tag = "2")]
    pub secret: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LockedCaughtUp {
    #[prost(string, tag = "1")]
    pub relay: String,
    #[prost(uint64, tag = "2")]
    pub at: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct CallOffer {
    #[prost(bytes = "vec", tag = "1")]
    pub call_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub key: Vec<u8>,
    #[prost(uint64, tag = "3")]
    pub sent_at: u64,
    #[prost(bytes = "vec", tag = "4")]
    pub leg: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum CallEndReason {
    Unknown = 0,
    HungUp = 1,
    Declined = 2,
    Busy = 3,
    AnsweredElsewhere = 4,
    NoAnswer = 5,
    NotPermitted = 6,
}

#[derive(Clone, PartialEq, Message)]
pub struct CallSignal {
    #[prost(oneof = "call_signal::Kind", tags = "1, 2, 3, 4, 5")]
    pub kind: Option<call_signal::Kind>,
}

pub mod call_signal {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Kind {
        #[prost(message, tag = "1")]
        Ringing(super::Empty),
        #[prost(message, tag = "2")]
        Accept(super::Empty),
        #[prost(enumeration = "super::CallEndReason", tag = "3")]
        End(i32),
        #[prost(message, tag = "4")]
        Audio(super::CallAudio),
        #[prost(message, tag = "5")]
        Ping(super::Empty),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Empty {}

#[derive(Clone, PartialEq, Message)]
pub struct CallAudio {
    #[prost(uint32, tag = "1")]
    pub seq: u32,
    #[prost(bytes = "vec", repeated, tag = "2")]
    pub frames: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Read {
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub ids: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Timer {
    #[prost(uint32, tag = "1")]
    pub expire_secs: u32,
    #[prost(uint64, tag = "2")]
    pub sent_at: u64,
    #[prost(bytes = "vec", tag = "3")]
    pub group_id: Vec<u8>,
}

// ---- Frame ----
impl Frame {
    pub fn of(kind: frame::Kind) -> Self {
        Self { kind: Some(kind) }
    }
}

// ---- Content ----
impl Content {
    pub fn of(kind: content::Kind) -> Self {
        Self { kind: Some(kind) }
    }
}

// ---- Tests ----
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
        let future = [0x7a, 0x02, 0x08, 0x01];
        assert_eq!(Frame::decode(&future[..]).unwrap().kind, None);
        let ack = Ack { status: 99 };
        assert_eq!(AckStatus::try_from(ack.status).unwrap_or(AckStatus::Unknown), AckStatus::Unknown);
        assert!(Frame::decode(&[0xff, 0xff, 0xff][..]).is_err());
    }
}
