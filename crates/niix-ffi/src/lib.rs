//! The core, as the Android app sees it.
//!
//! One object, [`Niix`], with plain methods and plain data: the Kotlin side holds no keys and
//! makes no decisions about them. UniFFI generates the Kotlin for everything exported here, so
//! the two sides can't disagree about a type.
//!
//! Every method is quick except [`Niix::create`] and [`Niix::unlock`], which stretch the
//! passcode and start Tor: Kotlin calls those off the main thread.

// UniFFI's generated scaffolding crosses the language boundary, which is unsafe by nature.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use niix_app::core::account::ContactCode;
use niix_app::core::devices::{self, LinkCode};
use niix_app::core::engine::{CallEnd, CallInfo, CallState, EngineError, Event, GroupDetails, NewFile};
use niix_app::core::onion::OnionAddress;
use niix_app::core::store;
use niix_app::i18n;
use niix_app::messages::Describe;
use niix_app::prefs::{Prefs, Theme};
use niix_app::{App, AppError, NiixEngine};

uniffi::setup_scaffolding!();

/// Where the app stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Stage {
    /// Nothing has been set up on this device.
    New,
    /// Set up and closed; opening needs the passcode.
    LockedWithPasscode,
    /// Set up and closed; opens without asking.
    LockedWithoutPasscode,
    /// Open and running.
    Open,
}

/// What can go wrong. Each carries a sentence saying so, in the current language, for showing.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum NiixError {
    /// The passcode is wrong.
    #[error("{0}")]
    WrongPasscode(String),
    /// The passcode is too short.
    #[error("{0}")]
    PasscodeTooShort(String),
    /// The app isn't open, or isn't in the state this needs.
    #[error("{0}")]
    WrongStage(String),
    /// What was given isn't acceptable: an empty name or message, a bad code, your own code.
    #[error("{0}")]
    Invalid(String),
    /// The address is already a contact, with a different key than the code's.
    #[error("{0}")]
    KeyMismatch(String),
    /// No such contact or chat.
    #[error("{0}")]
    NotFound(String),
    /// The file is larger than a message may carry, or than was asked for.
    #[error("{0}")]
    TooLarge(String),
    /// The message's file isn't on this device.
    #[error("{0}")]
    NotHere(String),
    /// Storage, Tor or encryption failed.
    #[error("{0}")]
    Failed(String),
}

impl From<AppError> for NiixError {
    fn from(e: AppError) -> Self {
        let said = e.describe_with_detail();
        if let Some(detail) = e.detail() {
            niix_app::core::diag::note(format!("Failed: {detail}"));
        }
        match e {
            AppError::WrongPasscode => Self::WrongPasscode(said),
            AppError::PasscodeTooShort => Self::PasscodeTooShort(said),
            AppError::WrongStage => Self::WrongStage(said),
            AppError::NameNeeded => Self::Invalid(said),
            _ => Self::Failed(said),
        }
    }
}

impl From<EngineError> for NiixError {
    fn from(e: EngineError) -> Self {
        let said = e.describe();
        match e {
            EngineError::NotFound => Self::NotFound(said),
            EngineError::Invalid(_) => Self::Invalid(said),
            EngineError::KeyMismatch => Self::KeyMismatch(said),
            EngineError::TooLarge => Self::TooLarge(said),
            EngineError::NotHere => Self::NotHere(said),
            _ => Self::Failed(said),
        }
    }
}

/// A language NiiX speaks.
#[derive(Debug, Clone, uniffi::Record)]
pub struct LanguageInfo {
    /// Its code: `de`, `zh`…
    pub code: String,
    /// Its name, in itself.
    pub name: String,
}

/// The languages NiiX speaks, in the order to offer them.
#[uniffi::export]
pub fn languages() -> Vec<LanguageInfo> {
    i18n::LANGUAGES
        .iter()
        .map(|(code, name)| LanguageInfo { code: (*code).to_owned(), name: (*name).to_owned() })
        .collect()
}

/// Picks the language to use and makes it current, for these functions and for the errors this
/// library gives: `chosen` (from the preferences) if NiiX speaks it, or else the first of the
/// phone's languages it does, or else English. Returns the language's code.
#[uniffi::export]
pub fn use_language(chosen: Option<String>, system: Vec<String>) -> String {
    let code = i18n::choose(chosen.as_deref(), &system);
    i18n::set_current(i18n::Catalog::load(code));
    code.to_owned()
}

/// True if the current language is written right to left.
#[uniffi::export]
pub fn language_is_rtl() -> bool {
    i18n::current().is_rtl()
}

/// `english` in the current language.
#[uniffi::export]
pub fn translate(english: String) -> String {
    i18n::tr(&english)
}

/// `english` in the current language, with each `{name}` filled from `args`.
#[uniffi::export]
pub fn translate_with(english: String, args: HashMap<String, String>) -> String {
    let pairs: Vec<(&str, &str)> = args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    i18n::trf(&english, &pairs)
}

/// The right form of `one`/`other` for `count` in the current language, `{count}` and `args` filled.
#[uniffi::export]
pub fn translate_count(one: String, other: String, count: u64, args: HashMap<String, String>) -> String {
    let pairs: Vec<(&str, &str)> = args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    i18n::trn(&one, &other, count, &pairs)
}

/// How far Tor has got in connecting.
#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct TorProgress {
    /// Roughly how much of the way to usable, 0 to 100.
    pub percent: u8,
    /// True once messages can travel.
    pub ready: bool,
}

/// Someone this device knows.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ContactInfo {
    /// Its id.
    pub id: i64,
    /// What the user calls them.
    pub name: String,
    /// Their address, for display.
    pub address: String,
    /// True if the user has compared safety numbers.
    pub verified: bool,
    /// True if their messages are dropped.
    pub blocked: bool,
    /// False while they are a request the user hasn't answered.
    pub accepted: bool,
    /// True if calls with them are allowed here.
    pub calls: bool,
    /// True if they said they allow calls with you.
    pub they_allow_calls: bool,
    /// True if they may erase this device from afar.
    pub may_wipe: bool,
    /// True if you may erase their devices from afar.
    pub can_wipe: bool,
    /// True if they have a profile picture (see [`Niix::contact_picture`]).
    pub has_picture: bool,
}

impl From<store::Contact> for ContactInfo {
    fn from(c: store::Contact) -> Self {
        Self {
            id: c.id,
            name: c.name,
            address: c.address.to_string(),
            verified: c.verified,
            blocked: c.blocked,
            accepted: c.accepted,
            calls: c.calls,
            they_allow_calls: c.they_allow_calls,
            may_wipe: c.may_wipe,
            can_wipe: c.can_wipe,
            has_picture: c.has_picture,
        }
    }
}

/// What a line about a change to a chat says changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NoticeKind {
    /// The group was made; the text is its name.
    Created,
    /// The group was renamed; the text is its new name.
    Renamed,
    /// People were added; the text is their names.
    Added,
    /// People were removed; the text is their names.
    Removed,
    /// Someone left.
    Left,
    /// This device was added back.
    AddedYou,
    /// This device was removed.
    RemovedYou,
    /// A call made from here; the text is its length in seconds, empty if unanswered.
    CallOutgoing,
    /// A call answered here; the text is its length in seconds.
    CallIncoming,
    /// A call that rang here unanswered.
    CallMissed,
    /// A call turned down here.
    CallDeclined,
    /// The admin role passed on; the text is the new admin's name, empty for you.
    AdminChanged,
}

/// A change to a chat, shown as a line of its own.
#[derive(Debug, Clone, uniffi::Record)]
pub struct NoticeInfo {
    /// What changed.
    pub kind: NoticeKind,
    /// The name or names it concerns; may be empty.
    pub text: String,
}

impl From<store::Notice> for NoticeInfo {
    fn from(n: store::Notice) -> Self {
        let kind = match n.kind {
            store::NoticeKind::Created => NoticeKind::Created,
            store::NoticeKind::Renamed => NoticeKind::Renamed,
            store::NoticeKind::Added => NoticeKind::Added,
            store::NoticeKind::Removed => NoticeKind::Removed,
            store::NoticeKind::Left => NoticeKind::Left,
            store::NoticeKind::AddedYou => NoticeKind::AddedYou,
            store::NoticeKind::RemovedYou => NoticeKind::RemovedYou,
            store::NoticeKind::CallOutgoing => NoticeKind::CallOutgoing,
            store::NoticeKind::CallIncoming => NoticeKind::CallIncoming,
            store::NoticeKind::CallMissed => NoticeKind::CallMissed,
            store::NoticeKind::CallDeclined => NoticeKind::CallDeclined,
            store::NoticeKind::AdminChanged => NoticeKind::AdminChanged,
        };
        Self { kind, text: n.text }
    }
}

/// A chat as the chat list shows it.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ChatInfo {
    /// The chat's id.
    pub conversation: i64,
    /// What it is called: the contact's name, or the group's.
    pub title: String,
    /// True for a group.
    pub is_group: bool,
    /// Who it is with, for a one-to-one chat.
    pub contact: Option<ContactInfo>,
    /// For a group, how many others are in it.
    pub members: u32,
    /// For a group, true once this device has left it.
    pub left: bool,
    /// False while the chat is a request the user hasn't answered.
    pub accepted: bool,
    /// If the newest message is a line about a change, what changed.
    pub last_notice: Option<NoticeInfo>,
    /// Who wrote the newest message, if someone else did.
    pub last_sender: Option<String>,
    /// The newest message's text, if there is one.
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
    pub last_has_file: bool,
    /// True if the newest message is a voice message.
    pub last_voice: bool,
    /// True if its notifications are muted.
    pub muted: bool,
    /// For a group, true if it has a picture (see [`Niix::group_picture`]).
    pub has_picture: bool,
}

impl From<store::Chat> for ChatInfo {
    fn from(c: store::Chat) -> Self {
        Self {
            conversation: c.conversation,
            is_group: c.is_group(),
            title: c.title,
            contact: c.contact.map(Into::into),
            members: c.members,
            left: c.left,
            accepted: c.accepted,
            last_notice: c.last_notice.map(Into::into),
            last_sender: c.last_sender,
            last_body: c.last_body,
            last_outgoing: c.last_outgoing,
            last_at: c.last_at,
            unread: c.unread,
            disappear_secs: c.disappear_secs,
            last_has_file: c.last_has_attachment,
            last_voice: c.last_voice,
            muted: c.muted,
            has_picture: c.has_picture,
        }
    }
}

/// Where a message is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MessageStatus {
    /// Written here, not yet on the other device.
    Waiting,
    /// Stored on the other device.
    Sent,
    /// Read on the other device.
    Read,
    /// Received, not yet read here.
    Received,
    /// Received and read here.
    Seen,
    /// Refused by the other device.
    Failed,
    /// Left on Nostr relays for the other device to fetch, not yet confirmed there.
    Relayed,
}

impl From<store::MessageState> for MessageStatus {
    fn from(s: store::MessageState) -> Self {
        match s {
            store::MessageState::Queued => Self::Waiting,
            store::MessageState::Sent => Self::Sent,
            store::MessageState::Read => Self::Read,
            store::MessageState::Received => Self::Received,
            store::MessageState::Seen => Self::Seen,
            store::MessageState::Failed => Self::Failed,
            store::MessageState::Relayed => Self::Relayed,
        }
    }
}

/// How a file is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileKind {
    /// Any file: shown by name, to be saved.
    File,
    /// A picture: shown in the chat.
    Image,
    /// A voice message: played in the chat.
    Voice,
}

/// Whether a file's bytes are on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileState {
    /// Being received, or waiting for the sender to come online.
    Transferring,
    /// Here, and can be opened.
    Here,
    /// Not here and not coming.
    Unavailable,
}

/// The file a message carries.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FileInfo {
    /// How it is shown.
    pub kind: FileKind,
    /// Its name, without a path.
    pub name: String,
    /// Its media type.
    pub mime: String,
    /// Its size in bytes.
    pub size: u64,
    /// For a voice message, its length in milliseconds.
    pub duration_ms: u32,
    /// Whether its bytes are on this device.
    pub state: FileState,
}

impl From<store::Attachment> for FileInfo {
    fn from(a: store::Attachment) -> Self {
        Self {
            kind: match a.kind {
                store::AttachmentKind::File => FileKind::File,
                store::AttachmentKind::Image => FileKind::Image,
                store::AttachmentKind::Voice => FileKind::Voice,
            },
            name: a.name,
            mime: a.mime,
            size: a.size,
            duration_ms: a.duration_ms,
            state: match a.state {
                store::AttachmentState::Transferring => FileState::Transferring,
                store::AttachmentState::Here => FileState::Here,
                store::AttachmentState::Unavailable => FileState::Unavailable,
            },
        }
    }
}

/// A message in a chat.
#[derive(Debug, Clone, uniffi::Record)]
pub struct MessageInfo {
    /// Its id.
    pub id: i64,
    /// True if this device wrote it.
    pub outgoing: bool,
    /// The text.
    pub body: String,
    /// When it was written, in milliseconds since 1970.
    pub sent_at: i64,
    /// Where it is in its life.
    pub status: MessageStatus,
    /// When it disappears, if it does.
    pub expires_at: Option<i64>,
    /// The file it carries, if it carries one; `body` is then its caption.
    pub file: Option<FileInfo>,
    /// Who wrote it, for a received message; who made the change, for a notice.
    pub sender_name: Option<String>,
    /// For a line about a change to the chat rather than a message, what changed.
    pub notice: Option<NoticeInfo>,
    /// The message this answers, if it is a reply.
    pub reply: Option<QuoteInfo>,
}

/// The message a reply answers, as it is on this device.
#[derive(Debug, Clone, uniffi::Record)]
pub struct QuoteInfo {
    /// Its id, or `None` if it isn't on this device any more.
    pub id: Option<i64>,
    /// Its text, or its file's name.
    pub body: String,
    /// Who wrote it; `None` for you.
    pub sender_name: Option<String>,
}

/// A group and who is in it.
#[derive(Debug, Clone, uniffi::Record)]
pub struct GroupInfo {
    /// Its chat.
    pub conversation: i64,
    /// What it is called.
    pub title: String,
    /// Everyone in it but this device.
    pub members: Vec<ContactInfo>,
    /// True if this device may remove members.
    pub admin_is_me: bool,
    /// The member who is the admin, if it is one of them.
    pub admin: Option<i64>,
    /// True once this device has left it.
    pub left: bool,
    /// False while it is a request the user hasn't answered.
    pub accepted: bool,
}

impl From<GroupDetails> for GroupInfo {
    fn from(g: GroupDetails) -> Self {
        Self {
            conversation: g.group.conversation,
            title: g.group.title,
            admin: g.group.admin.as_ref().and_then(|a| g.members.iter().find(|m| &m.address == a)).map(|m| m.id),
            members: g.members.into_iter().map(Into::into).collect(),
            admin_is_me: g.admin_is_me,
            left: g.group.left,
            accepted: g.group.accepted,
        }
    }
}

impl From<store::Message> for MessageInfo {
    fn from(m: store::Message) -> Self {
        Self {
            id: m.id,
            outgoing: m.outgoing,
            body: m.body,
            sent_at: m.sent_at,
            status: m.state.into(),
            expires_at: m.expires_at,
            file: m.attachment.map(Into::into),
            sender_name: m.sender_name,
            notice: m.notice.map(Into::into),
            reply: m.reply.map(|q| QuoteInfo { id: q.id, body: q.body, sender_name: q.sender_name }),
        }
    }
}

/// Something that changed, for the app to show.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum NiixEvent {
    /// A call started, changed or ended.
    Call {
        /// Where it stands.
        call: CallDetails,
    },
    /// A message arrived in this chat.
    MessageReceived {
        /// The chat.
        conversation: i64,
    },
    /// Someone new wrote.
    ContactRequest {
        /// The new contact.
        contact: i64,
    },
    /// A contact's identity key changed; nothing more is exchanged until the user accepts it.
    IdentityChanged {
        /// The contact.
        contact: i64,
    },
    /// This account's devices changed, or this device was linked or unlinked.
    DevicesChanged,
    /// Something else changed (a message was sent or read, a timer, messages expired): read
    /// what is on screen again.
    Changed,
    /// Something arrived while locked. What, and from whom, can't be known until unlocking.
    ArrivedWhileLocked,
    /// A wipe from afar was honoured: everything on this device has been erased.
    Wiped,
    /// A call started or stopped ringing while locked. Who is calling can't be known until
    /// unlocking; then [`Niix::answer_next_call`] answers it.
    RingingWhileLocked {
        /// True while it rings.
        ringing: bool,
    },
}

/// Where a call has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallStatus {
    /// Calling out, reaching the contact's devices.
    Calling,
    /// Calling out, ringing at the other end.
    Ringing,
    /// Someone is calling this device.
    Incoming,
    /// Talking.
    Connected,
    /// Over; `end` says how.
    Ended,
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallEndKind {
    /// This side hung up or cancelled.
    HungUp,
    /// The other side hung up.
    RemoteHungUp,
    /// Turned down.
    Declined,
    /// The other side was in another call.
    Busy,
    /// Nobody answered.
    NoAnswer,
    /// Rang here unanswered.
    Missed,
    /// None of their devices could be reached.
    Unreachable,
    /// The connection was lost.
    Lost,
    /// Answered on another device.
    AnsweredElsewhere,
    /// They haven't allowed calls with you.
    NotPermitted,
}

/// A call, as the screen shows it.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CallDetails {
    /// Names it on this device.
    pub id: u64,
    /// Who it is with.
    pub contact: i64,
    /// The chat with them.
    pub conversation: i64,
    /// What the user calls them.
    pub name: String,
    /// True if this side called.
    pub outgoing: bool,
    /// Where it has got to.
    pub status: CallStatus,
    /// How it ended, once it has.
    pub end: Option<CallEndKind>,
    /// When it was answered, in milliseconds since 1970.
    pub connected_at: Option<i64>,
    /// True while this side is muted.
    pub muted: bool,
    /// The eight digits both screens show; if they differ, someone is in the middle.
    pub code: String,
    /// How well sound gets through.
    pub quality: CallQualityKind,
}

impl From<CallInfo> for CallDetails {
    fn from(c: CallInfo) -> Self {
        let (status, end) = match c.state {
            CallState::Calling => (CallStatus::Calling, None),
            CallState::Ringing => (CallStatus::Ringing, None),
            CallState::Incoming => (CallStatus::Incoming, None),
            CallState::Connected => (CallStatus::Connected, None),
            CallState::Ended(end) => (
                CallStatus::Ended,
                Some(match end {
                    CallEnd::HungUp => CallEndKind::HungUp,
                    CallEnd::RemoteHungUp => CallEndKind::RemoteHungUp,
                    CallEnd::Declined => CallEndKind::Declined,
                    CallEnd::Busy => CallEndKind::Busy,
                    CallEnd::NoAnswer => CallEndKind::NoAnswer,
                    CallEnd::Missed => CallEndKind::Missed,
                    CallEnd::Unreachable => CallEndKind::Unreachable,
                    CallEnd::Lost => CallEndKind::Lost,
                    CallEnd::AnsweredElsewhere => CallEndKind::AnsweredElsewhere,
                    CallEnd::NotPermitted => CallEndKind::NotPermitted,
                }),
            ),
        };
        Self {
            id: c.id,
            contact: c.contact,
            conversation: c.conversation,
            name: c.name,
            outgoing: c.outgoing,
            status,
            end,
            connected_at: c.connected_at,
            muted: c.muted,
            code: c.code,
            quality: match c.quality {
                niix_app::core::engine::CallQuality::Good => CallQualityKind::Good,
                niix_app::core::engine::CallQuality::Slow => CallQualityKind::Slow,
                niix_app::core::engine::CallQuality::Stalled => CallQualityKind::Stalled,
            },
        }
    }
}

/// Where this device stands in its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Standing {
    /// The account's main device.
    Main,
    /// Waiting for a main device to link it.
    Waiting,
    /// Linked to an account.
    Linked,
    /// Was linked, and has been unlinked.
    Unlinked,
}

impl From<devices::Standing> for Standing {
    fn from(s: devices::Standing) -> Self {
        match s {
            devices::Standing::Main => Self::Main,
            devices::Standing::Waiting => Self::Waiting,
            devices::Standing::Linked => Self::Linked,
            devices::Standing::Unlinked => Self::Unlinked,
        }
    }
}

/// One of this account's devices.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DeviceEntry {
    /// Its address.
    pub address: String,
    /// True for the main device.
    pub main: bool,
    /// True for this device.
    pub this: bool,
}

impl From<Event> for NiixEvent {
    fn from(e: Event) -> Self {
        match e {
            Event::MessageReceived { conversation, .. } => Self::MessageReceived { conversation },
            Event::ContactRequest { contact } => Self::ContactRequest { contact },
            Event::IdentityChanged { contact } => Self::IdentityChanged { contact },
            Event::MessageChanged { .. }
            | Event::TimerChanged { .. }
            | Event::MessagesExpired
            | Event::AttachmentChanged { .. }
            | Event::GroupChanged { .. }
            | Event::Synced { .. }
            | Event::MessageDeleted { .. }
            | Event::ContactOnline
            | Event::ContactsChanged => Self::Changed,
            Event::DevicesChanged => Self::DevicesChanged,
            Event::Call(info) => Self::Call { call: info.into() },
            Event::WipeRequested => Self::Wiped,
        }
    }
}

/// The six looks. See [`palette`] for their colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ThemeKind {
    /// Black, with NiiX's pink.
    Pink,
    /// Black, with green.
    Green,
    /// Black, with orange.
    Orange,
    /// Black, with royal blue.
    RoyalBlue,
    /// White, with pink.
    Light,
    /// Dark grey, with pink.
    Dark,
}

impl From<Theme> for ThemeKind {
    fn from(theme: Theme) -> Self {
        match theme {
            Theme::Pink => Self::Pink,
            Theme::Green => Self::Green,
            Theme::Orange => Self::Orange,
            Theme::RoyalBlue => Self::RoyalBlue,
            Theme::Light => Self::Light,
            Theme::Dark => Self::Dark,
        }
    }
}

impl From<ThemeKind> for Theme {
    fn from(theme: ThemeKind) -> Self {
        match theme {
            ThemeKind::Pink => Self::Pink,
            ThemeKind::Green => Self::Green,
            ThemeKind::Orange => Self::Orange,
            ThemeKind::RoyalBlue => Self::RoyalBlue,
            ThemeKind::Light => Self::Light,
            ThemeKind::Dark => Self::Dark,
        }
    }
}

/// A theme's colours, each as `0xRRGGBB`: the same ones the Linux app uses.
#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct PaletteInfo {
    /// Light text on dark backgrounds, or the reverse.
    pub dark: bool,
    /// Buttons, badges, the selection.
    pub accent: u32,
    /// Text and icons on the accent.
    pub on_accent: u32,
    /// The accent as text on the background.
    pub accent_text: u32,
    /// Behind everything.
    pub background: u32,
    /// Top bars.
    pub surface: u32,
    /// Message bubbles, the message box, cards.
    pub card: u32,
    /// Menus and dialogs.
    pub raised: u32,
    /// Text.
    pub text: u32,
    /// Quieter text.
    pub muted: u32,
    /// Warnings and destructive buttons.
    pub danger: u32,
}

/// This device's preferences.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PrefsInfo {
    /// The look.
    pub theme: ThemeKind,
    /// On a desktop, closing the window keeps NiiX in the tray. Kept so both apps store the
    /// same file; the phone has no tray.
    pub close_to_tray: bool,
    /// The language chosen in the settings, or `None` to follow the phone's.
    pub language: Option<String>,
    /// While locked, stay off the network instead of receiving.
    pub disconnect_when_locked: bool,
    /// While locked, calls from contacts allowed to call still ring.
    pub ring_when_locked: bool,
    /// With a passcode, lock a minute after leaving the app.
    pub auto_lock: bool,
    /// Erase everything if NiiX hasn't been open for this many hours; 0 for never. One of
    /// [`wipe_after_choices`].
    pub wipe_after_hours: u32,
    /// The wipe button erases at once, without asking.
    pub wipe_without_asking: bool,
    /// Pictures in chats are blurred until tapped.
    pub blur_previews: bool,
    /// Screenshots and screen recordings of NiiX are blocked.
    pub block_screenshots: bool,
    /// Updates are looked for and fetched over Tor.
    pub update_over_tor: bool,
    /// Pre-releases are offered as updates too.
    pub prereleases: bool,
    /// NiiX's own keyboard is used instead of the phone's.
    pub own_keyboard: bool,
}

/// The choices offered for "wipe if not used", in hours.
#[uniffi::export]
pub fn wipe_after_choices() -> Vec<u32> {
    niix_app::prefs::WIPE_AFTER_CHOICES.to_vec()
}

/// A QR code: `size` modules a side, row by row, 1 for dark. Draw it with a light margin of
/// four modules.
#[derive(Debug, Clone, uniffi::Record)]
pub struct QrInfo {
    /// Modules along each side.
    pub size: u32,
    /// `size * size` modules, 1 dark and 0 light.
    pub modules: Vec<u8>,
}

/// The colours of `theme`.
#[uniffi::export]
pub fn palette(theme: ThemeKind) -> PaletteInfo {
    let p = Theme::from(theme).palette();
    PaletteInfo {
        dark: p.dark,
        accent: p.accent,
        on_accent: p.on_accent,
        accent_text: p.accent_text,
        background: p.background,
        surface: p.surface,
        card: p.card,
        raised: p.raised,
        text: p.text,
        muted: p.muted,
        danger: p.danger,
    }
}

/// The QR code for `text`, or `None` if it is empty or too long.
#[uniffi::export]
pub fn qr_code(text: String) -> Option<QrInfo> {
    let qr = niix_app::core::qr::Qr::new(&text)?;
    Some(QrInfo { size: qr.size, modules: qr.modules.into_iter().map(u8::from).collect() })
}

/// A voice message being recorded. Give it the microphone's 16-bit mono sound as it comes;
/// it warps the sound so its background is harder to use to locate the recording, and encodes
/// it, all in memory. See `niix_app::core::warp`.
#[derive(uniffi::Object)]
pub struct VoiceRecording {
    inner: Mutex<Option<niix_app::core::voice::VoiceRecorder>>,
}

/// A finished voice message, ready to send with [`Niix::send_voice`].
#[derive(Debug, Clone, uniffi::Record)]
pub struct VoiceClip {
    /// Ogg Opus.
    pub ogg: Vec<u8>,
    /// How long it plays.
    pub duration_ms: u32,
}

#[uniffi::export]
impl VoiceRecording {
    /// Ready for sound arriving at `sample_rate` samples a second.
    #[uniffi::constructor]
    pub fn new(sample_rate: u32) -> Result<Arc<Self>, NiixError> {
        let recorder = niix_app::core::voice::VoiceRecorder::new(sample_rate)
            .map_err(|e| NiixError::Failed(i18n::trf("Recording failed: {problem}", &[("problem", &e.to_string())])))?;
        Ok(Arc::new(Self { inner: Mutex::new(Some(recorder)) }))
    }

    /// Adds sound. False once the longest a voice message may be is reached, or after it is
    /// finished: then nothing more is taken.
    pub fn push(&self, samples: Vec<i16>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.as_mut().is_some_and(|r| r.push(&samples).unwrap_or(false))
    }

    /// The length recorded so far.
    pub fn duration_ms(&self) -> u32 {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, |r| r.duration_ms())
    }

    /// Ends the recording and returns it.
    pub fn finish(&self) -> Result<VoiceClip, NiixError> {
        let recorder = self.inner.lock().unwrap_or_else(PoisonError::into_inner).take().ok_or_else(|| {
            NiixError::Invalid(i18n::tr("Nothing was recorded. Check that a microphone is connected."))
        })?;
        match recorder.finish() {
            Ok(clip) => Ok(VoiceClip { ogg: clip.ogg, duration_ms: clip.duration_ms }),
            Err(niix_app::core::voice::VoiceError::Empty) => {
                Err(NiixError::Invalid(i18n::tr("Nothing was recorded. Check that a microphone is connected.")))
            }
            Err(e) => Err(NiixError::Failed(i18n::trf("Recording failed: {problem}", &[("problem", &e.to_string())]))),
        }
    }

    /// Throws the recording away.
    pub fn cancel(&self) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

/// Implemented in Kotlin to hear about changes. Called on a background thread.
#[uniffi::export(with_foreign)]
pub trait NiixListener: Send + Sync {
    /// Something changed.
    fn on_event(&self, event: NiixEvent);
}

/// The app.
#[derive(uniffi::Object)]
pub struct Niix {
    app: App,
    listener: Arc<Mutex<Option<Arc<dyn NiixListener>>>>,
}

/// A newer version, found and checked.
#[derive(Debug, Clone, uniffi::Record)]
pub struct UpdateOffer {
    /// Its version, as people read it.
    pub version: String,
    /// What changed.
    pub notes: String,
    /// How large the download is, in bytes.
    pub size: u64,
    /// Where to download it: an https address from the signed notice. NiiX doesn't download or
    /// install it; the user does, and Android accepts it only if it is signed by the same
    /// developer as the installed app.
    pub url: String,
    /// Its version code: the installed APK must say the same.
    pub code: u64,
    /// True for a pre-release.
    pub prerelease: bool,
}

/// What the About screen shows.
#[derive(Debug, Clone, uniffi::Record)]
pub struct AboutInfo {
    /// This version.
    pub version: String,
    /// Where the source code is.
    pub source_url: String,
    /// Where to report a bug or ask for a feature.
    pub feedback_url: String,
    /// The Monero address for donations.
    pub donation_address: String,
}

/// The version, and where the source, the issues and the donation address are.
#[uniffi::export]
pub fn about() -> AboutInfo {
    AboutInfo {
        version: niix_app::VERSION.to_owned(),
        source_url: niix_app::SOURCE_URL.to_owned(),
        feedback_url: niix_app::FEEDBACK_URL.to_owned(),
        donation_address: niix_app::DONATION_ADDRESS.to_owned(),
    }
}

/// One line of diagnostics.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DiagLine {
    /// When, in milliseconds since 1970.
    pub at: i64,
    /// What happened.
    pub text: String,
}

/// What NiiX has been doing lately: kept in memory only, erased when it locks.
#[uniffi::export]
pub fn diagnostics() -> Vec<DiagLine> {
    niix_app::core::diag::lines().into_iter().map(|(at, text)| DiagLine { at, text }).collect()
}

/// How well a call's sound gets through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallQualityKind {
    /// Fine.
    Good,
    /// Slow: Tor is congested.
    Slow,
    /// Stalled: waiting for Tor.
    Stalled,
}

#[uniffi::export]
impl Niix {
    /// The app over `dir`, a directory only this app can read, with the 32-byte device secret
    /// the Android Keystore guards.
    #[uniffi::constructor]
    pub fn new(dir: String, device_secret: Vec<u8>) -> Result<Arc<Self>, NiixError> {
        let secret: [u8; 32] = device_secret
            .as_slice()
            .try_into()
            .map_err(|_| NiixError::Invalid(i18n::tr("The stored data can't be opened. It may be damaged.")))?;
        let niix = Arc::new(Self { app: App::new(&PathBuf::from(dir), secret)?, listener: Arc::new(Mutex::new(None)) });
        let mut ringing = niix.app.ringing_while_locked();
        let listener = Arc::clone(&niix.listener);
        niix.app.runtime().spawn(async move {
            while ringing.changed().await.is_ok() {
                let now = *ringing.borrow_and_update();
                let current = listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if let Some(current) = current {
                    current.on_event(NiixEvent::RingingWhileLocked { ringing: now });
                }
            }
        });
        let arrived = niix.app.arrived_while_locked();
        let listener = Arc::clone(&niix.listener);
        let alive = Arc::downgrade(&niix);
        niix.app.runtime().spawn(async move {
            loop {
                arrived.notified().await;
                let Some(niix) = alive.upgrade() else { return };
                // Taken in on unlocking already: nothing to say.
                if niix.app.stage() == niix_app::Stage::Open {
                    continue;
                }
                drop(niix);
                let current = listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if let Some(current) = current {
                    current.on_event(NiixEvent::ArrivedWhileLocked);
                }
            }
        });
        Ok(niix)
    }

    /// Sets who hears about changes, replacing any earlier listener. `None` stops the calls.
    pub fn set_listener(&self, listener: Option<Arc<dyn NiixListener>>) {
        *self.listener.lock().unwrap_or_else(PoisonError::into_inner) = listener;
    }

    /// Where the app stands.
    pub fn stage(&self) -> Stage {
        match self.app.stage() {
            niix_app::Stage::New => Stage::New,
            niix_app::Stage::Locked { passcode: true } => Stage::LockedWithPasscode,
            niix_app::Stage::Locked { passcode: false } => Stage::LockedWithoutPasscode,
            niix_app::Stage::Open => Stage::Open,
        }
    }

    /// This device's preferences. Readable whether locked or not.
    pub fn prefs(&self) -> PrefsInfo {
        let prefs = self.app.prefs();
        PrefsInfo {
            theme: prefs.theme.into(),
            close_to_tray: prefs.close_to_tray,
            language: prefs.language.map(str::to_owned),
            disconnect_when_locked: prefs.disconnect_when_locked,
            ring_when_locked: prefs.ring_when_locked,
            auto_lock: prefs.auto_lock,
            wipe_after_hours: prefs.wipe_after_hours,
            wipe_without_asking: prefs.wipe_without_asking,
            blur_previews: prefs.blur_previews,
            block_screenshots: prefs.block_screenshots,
            update_over_tor: prefs.update_over_tor,
            prereleases: prefs.prereleases,
            own_keyboard: prefs.own_keyboard,
        }
    }

    /// Changes this device's preferences.
    pub fn set_prefs(&self, prefs: PrefsInfo) -> Result<(), NiixError> {
        let language = prefs
            .language
            .as_deref()
            .and_then(|chosen| i18n::LANGUAGES.iter().map(|(code, _)| *code).find(|code| *code == chosen));
        Ok(self.app.set_prefs(&Prefs {
            theme: prefs.theme.into(),
            close_to_tray: prefs.close_to_tray,
            language,
            disconnect_when_locked: prefs.disconnect_when_locked,
            ring_when_locked: prefs.ring_when_locked,
            auto_lock: prefs.auto_lock,
            wipe_after_hours: if niix_app::prefs::WIPE_AFTER_CHOICES.contains(&prefs.wipe_after_hours) {
                prefs.wipe_after_hours
            } else {
                0
            },
            wipe_without_asking: prefs.wipe_without_asking,
            blur_previews: prefs.blur_previews,
            block_screenshots: prefs.block_screenshots,
            start_at_login: self.app.prefs().start_at_login,
            update_over_tor: prefs.update_over_tor,
            prereleases: prefs.prereleases,
            own_keyboard: prefs.own_keyboard,
        })?)
    }

    /// Sets the app up with a new account. Slow: call off the main thread.
    pub fn create(&self, name: String, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.create(&name, passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    /// Sets this phone up to be linked to an account on another device. Slow: call off the
    /// main thread.
    pub fn create_linked(&self, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.create_linked(passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    /// Opens the app. Slow: call off the main thread.
    pub fn unlock(&self, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.unlock(passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    /// Closes the app: the engine stops and the keys leave memory. Unless "disconnect when
    /// locked" is on, receiving carries on (see [`NiixEvent::ArrivedWhileLocked`]).
    pub fn lock(&self) {
        self.app.lock_now();
    }

    /// True while receiving goes on though locked.
    pub fn receiving_while_locked(&self) -> bool {
        self.app.receiving_while_locked()
    }

    /// Turns down the call ringing while locked.
    pub fn decline_locked_call(&self) {
        self.app.decline_locked_call();
    }

    /// After unlocking to answer a call that rang while locked: answers it as it comes through.
    pub fn answer_next_call(&self) {
        self.app.answer_next_call();
    }

    /// Writes an encrypted backup to `path`, with a passphrase of at least twelve characters.
    /// Slow: call off the main thread.
    pub fn backup(&self, passphrase: String, path: String) -> Result<(), NiixError> {
        Ok(self.app.backup(&passphrase, &PathBuf::from(path))?)
    }

    /// Sets the app up from the backup at `path`, with a new passcode if one is given. Slow:
    /// call off the main thread.
    pub fn restore(&self, passphrase: String, path: String, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.restore(&passphrase, &PathBuf::from(path), passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    /// Replaces the account here with the one in the backup at `path`, with a new passcode if one
    /// is given. Checks the backup first, so a wrong passphrase changes nothing. Slow: call off
    /// the main thread.
    pub fn replace_from_backup(
        &self,
        passphrase: String,
        path: String,
        passcode: Option<String>,
    ) -> Result<(), NiixError> {
        self.app.replace_from_backup(&passphrase, &PathBuf::from(path), passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    /// Seconds until a passcode may be tried again, after too many wrong ones; 0 if now.
    pub fn passcode_wait(&self) -> u64 {
        self.app.passcode_wait()
    }

    /// True if opening the app needs a passcode.
    pub fn has_passcode(&self) -> bool {
        self.app.has_passcode()
    }

    /// Sets, changes or removes (`None`) the passcode. The app must be open.
    pub fn set_passcode(&self, passcode: Option<String>) -> Result<(), NiixError> {
        Ok(self.app.set_passcode(passcode.as_deref())?)
    }

    /// Deletes everything on this device.
    pub fn wipe(&self) -> Result<(), NiixError> {
        Ok(self.app.wipe()?)
    }

    /// Asks this account's other devices to erase themselves, then deletes everything here.
    /// Slow: call off the main thread.
    pub fn wipe_everywhere(&self) -> Result<(), NiixError> {
        Ok(self.app.wipe_everywhere()?)
    }

    /// Sets the duress passcode and the decoy account's name, or takes it away (`None`).
    pub fn set_duress(&self, passcode: Option<String>, decoy_name: String) -> Result<(), NiixError> {
        Ok(self.app.set_duress(passcode.as_deref().map(|p| (p, decoy_name.as_str())))?)
    }

    /// True if a duress passcode is set. Only known while open.
    pub fn has_duress(&self) -> bool {
        self.app.has_duress()
    }

    /// How far Tor has got, while the app is open.
    pub fn tor_progress(&self) -> Option<TorProgress> {
        self.app.tor_progress().map(|p| TorProgress { percent: p.percent, ready: p.ready })
    }

    /// Tries everything waiting to be sent again now. For when the network has just come back.
    pub fn retry_now(&self) -> Result<(), NiixError> {
        Ok(self.engine()?.retry_now()?)
    }

    /// The code to give someone so they can add this device.
    pub fn contact_code(&self) -> Result<String, NiixError> {
        Ok(self.engine()?.contact_code().to_string())
    }

    /// This account's identity key as hex in groups of five, for comparing by eye.
    pub fn fingerprint(&self) -> Result<String, NiixError> {
        let key = self.engine()?.contact_code().identity_key.serialize();
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let groups: Vec<&str> = hex.as_bytes().chunks(5).filter_map(|c| std::str::from_utf8(c).ok()).collect();
        Ok(groups.join(" "))
    }

    /// The name this device's user goes by.
    pub fn name(&self) -> Result<String, NiixError> {
        Ok(self.engine()?.name()?)
    }

    /// Sets the name this device's user goes by.
    pub fn set_name(&self, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.set_name(&name)?)
    }

    /// Whether read receipts are sent.
    pub fn read_receipts(&self) -> Result<bool, NiixError> {
        Ok(self.engine()?.read_receipts()?)
    }

    /// Turns read receipts on or off.
    pub fn set_read_receipts(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_read_receipts(on)?)
    }

    /// True unless offline delivery through Nostr relays has been turned off.
    pub fn offline_delivery(&self) -> Result<bool, NiixError> {
        Ok(self.engine()?.offline_delivery())
    }

    /// Turns offline delivery through Nostr relays on or off.
    pub fn set_offline_delivery(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_offline_delivery(on)?)
    }

    /// The relays this device listens on.
    pub fn relays(&self) -> Result<Vec<String>, NiixError> {
        Ok(self.engine()?.relays().iter().map(|r| r.as_str().to_owned()).collect())
    }

    /// Chooses the relays this device listens on, at most six; none means the defaults. Fails,
    /// changing nothing, if any isn't a relay address (`wss://`, or `ws://` for an onion service).
    pub fn set_relays(&self, relays: Vec<String>) -> Result<(), NiixError> {
        let parsed: Option<Vec<_>> =
            relays.iter().filter(|r| !r.trim().is_empty()).map(|r| niix_app::core::nostr::RelayUrl::parse(r)).collect();
        let parsed = parsed.ok_or_else(|| {
            NiixError::Invalid(i18n::tr("Relays are written wss://… (or ws://… for an onion address), one per line."))
        })?;
        Ok(self.engine()?.set_relays(&parsed)?)
    }

    /// Every chat, most recently active first.
    pub fn chats(&self) -> Result<Vec<ChatInfo>, NiixError> {
        Ok(self.engine()?.chats()?.into_iter().map(Into::into).collect())
    }

    /// One chat.
    pub fn chat(&self, conversation: i64) -> Result<ChatInfo, NiixError> {
        self.engine()?
            .chats()?
            .into_iter()
            .find(|c| c.conversation == conversation)
            .map(Into::into)
            .ok_or_else(|| NiixError::NotFound(i18n::tr("That isn't there any more.")))
    }

    /// The messages of a chat, oldest first.
    pub fn messages(&self, conversation: i64) -> Result<Vec<MessageInfo>, NiixError> {
        Ok(self.engine()?.messages(conversation)?.into_iter().map(Into::into).collect())
    }

    /// Calls the contact of a one-to-one chat.
    pub fn start_call(&self, conversation: i64) -> Result<CallDetails, NiixError> {
        Ok(self.engine()?.start_call(conversation)?.into())
    }

    /// Answers a ringing call.
    pub fn answer_call(&self, call: u64) -> Result<(), NiixError> {
        Ok(self.engine()?.answer_call(call)?)
    }

    /// Hangs up, cancels or declines a call.
    pub fn end_call(&self, call: u64) -> Result<(), NiixError> {
        self.engine()?.end_call(call);
        Ok(())
    }

    /// Mutes or unmutes this side of a call.
    pub fn set_call_muted(&self, call: u64, muted: bool) -> Result<(), NiixError> {
        self.engine()?.set_call_muted(call, muted);
        Ok(())
    }

    /// The calls in progress.
    pub fn calls(&self) -> Result<Vec<CallDetails>, NiixError> {
        Ok(self.engine()?.calls().into_iter().map(Into::into).collect())
    }

    /// Hands over microphone sound: 48 kHz, mono, 16-bit little-endian. Call from the recording
    /// thread.
    pub fn push_call_audio(&self, call: u64, pcm: Vec<u8>) {
        if let Ok(engine) = self.engine() {
            let samples: Vec<i16> =
                pcm.chunks_exact(2).map(|b| i16::from_le_bytes(b.try_into().unwrap_or([0, 0]))).collect();
            engine.push_call_audio(call, &samples);
        }
    }

    /// Sound to play: `count` samples, 48 kHz, mono, 16-bit little-endian. Call from the playing
    /// thread.
    pub fn pull_call_audio(&self, call: u64, count: u32) -> Vec<u8> {
        let mut samples = vec![0i16; usize::try_from(count.min(48_000)).unwrap_or(0)];
        if let Ok(engine) = self.engine() {
            engine.pull_call_audio(call, &mut samples);
        }
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// True if this build can check for updates: it was built with the update key and the
    /// place to look.
    pub fn can_update(&self) -> bool {
        niix_app::core::update::built_in_key().is_ok() && niix_app::core::update::built_in_notice_url().is_some()
    }

    /// Looks for a newer version, over Tor. Slow: call off the main thread.
    pub fn check_for_update(&self) -> Result<Option<UpdateOffer>, NiixError> {
        let found = self.app.check_update("android")?;
        Ok(found.map(|f| UpdateOffer {
            version: f.notice.version,
            notes: f.notice.notes,
            size: f.notice.size,
            url: f.notice.url,
            code: f.notice.code,
            prerelease: f.prerelease,
        }))
    }

    /// Where this device stands in its account.
    pub fn standing(&self) -> Result<Standing, NiixError> {
        Ok(self.engine()?.standing().into())
    }

    /// While waiting to be linked: stops waiting, and makes this device an account of its own,
    /// called `name`.
    pub fn stop_waiting(&self, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.stop_waiting(&name)?)
    }

    /// While waiting to be linked: the code to type into the main device.
    pub fn link_code(&self) -> Result<Option<String>, NiixError> {
        Ok(self.engine()?.link_code()?.map(|c| c.to_string()))
    }

    /// On the main device: links the device showing this code.
    pub fn link_device(&self, code: String) -> Result<(), NiixError> {
        let code = LinkCode::parse(&code)
            .map_err(|_| NiixError::Invalid(i18n::tr("That isn't a link code. Check it and try again.")))?;
        Ok(self.engine()?.link_device(&code)?)
    }

    /// This account's devices, the main one first.
    pub fn devices(&self) -> Result<Vec<DeviceEntry>, NiixError> {
        Ok(self
            .engine()?
            .devices()
            .into_iter()
            .map(|d| DeviceEntry { address: d.address.to_base32(), main: d.main, this: d.this })
            .collect())
    }

    /// On the main device: unlinks a device.
    pub fn unlink_device(&self, address: String) -> Result<(), NiixError> {
        let address =
            OnionAddress::parse(&address).map_err(|_| NiixError::Invalid(i18n::tr("That isn't a NiiX address.")))?;
        Ok(self.engine()?.unlink_device(&address)?)
    }

    /// Adds a contact from their code. Returns the chat with them.
    pub fn add_contact(&self, code: String, name: String) -> Result<i64, NiixError> {
        let engine = self.engine()?;
        let code = ContactCode::parse(&code)
            .map_err(|_| NiixError::Invalid(i18n::tr("That isn't a contact code. Check it and try again.")))?;
        let contact = engine.add_contact(&code, &name)?;
        Ok(engine.conversation_with(contact)?)
    }

    /// Writes a text message into a chat and queues it. Returns the message's id.
    pub fn send_text(&self, conversation: i64, body: String) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_text(conversation, &body)?)
    }

    /// Sends a text answering the message `reply_to`.
    pub fn send_reply(&self, conversation: i64, body: String, reply_to: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_reply(conversation, &body, reply_to)?)
    }

    /// Deletes a message from this device only.
    pub fn delete_message(&self, message: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_message(message)?)
    }

    /// Deletes a message you wrote, here and for everyone it went to.
    pub fn delete_for_everyone(&self, message: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_for_everyone(message)?)
    }

    /// Sends a failed text again.
    pub fn send_again(&self, message: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_again(message)?)
    }

    /// The messages of a chat holding `query`, newest first.
    pub fn search(&self, conversation: i64, query: String) -> Result<Vec<i64>, NiixError> {
        Ok(self.engine()?.search(conversation, &query)?)
    }

    /// Mutes a chat's notifications, or stops.
    pub fn set_muted(&self, conversation: i64, muted: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_muted(conversation, muted)?)
    }

    /// True if a chat is muted.
    pub fn is_muted(&self, conversation: i64) -> bool {
        self.engine().is_ok_and(|e| e.is_muted(conversation))
    }

    /// Sets your profile picture: a square JPEG or PNG of at most 64 KiB. `None` removes it.
    pub fn set_picture(&self, image: Option<Vec<u8>>) -> Result<(), NiixError> {
        Ok(self.engine()?.set_picture(image.as_deref())?)
    }

    /// Your profile picture.
    pub fn picture(&self) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.picture())
    }

    /// A contact's profile picture.
    pub fn contact_picture(&self, contact: i64) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.contact_picture(contact))
    }

    /// Sends a voice message from memory: it is never written out unencrypted. Call it off the
    /// main thread.
    pub fn send_voice(&self, conversation: i64, clip: VoiceClip, reply_to: Option<i64>) -> Result<i64, NiixError> {
        let file = NewFile {
            kind: store::AttachmentKind::Voice,
            name: "voice.ogg",
            mime: "audio/ogg",
            duration_ms: clip.duration_ms.max(1),
            caption: "",
            reply_to,
        };
        let mut audio = clip.ogg;
        let sent = self.engine().map(|engine| engine.send_file(conversation, &mut audio.as_slice(), file));
        audio.fill(0);
        Ok(sent??)
    }

    /// Sends the file at `path` into a chat. The file is read and encrypted before this
    /// returns: call it off the main thread. `path` itself is left alone.
    #[allow(clippy::too_many_arguments)]
    pub fn send_file(
        &self,
        conversation: i64,
        path: String,
        name: String,
        mime: String,
        kind: FileKind,
        duration_ms: u32,
        caption: String,
        reply_to: Option<i64>,
    ) -> Result<i64, NiixError> {
        let mut source = std::fs::File::open(&path)
            .map_err(|_| NiixError::Failed(i18n::tr("Something couldn't be read or saved on this device.")))?;
        let file = NewFile {
            kind: match kind {
                FileKind::File => store::AttachmentKind::File,
                FileKind::Image => store::AttachmentKind::Image,
                FileKind::Voice => store::AttachmentKind::Voice,
            },
            name: &name,
            mime: &mime,
            duration_ms,
            caption: &caption,
            reply_to,
        };
        Ok(self.engine()?.send_file(conversation, &mut source, file)?)
    }

    /// The file a message carries, decrypted into memory; refused above `max` bytes. For
    /// pictures shown in the chat.
    pub fn file_bytes(&self, message: i64, max: u64) -> Result<Vec<u8>, NiixError> {
        Ok(self.engine()?.attachment_bytes(message, max)?)
    }

    /// Decrypts the file a message carries into a new file at `path`.
    pub fn save_file(&self, message: i64, path: String) -> Result<(), NiixError> {
        let engine = self.engine()?;
        let mut out = std::fs::File::create(&path)
            .map_err(|_| NiixError::Failed(i18n::tr("Something couldn't be read or saved on this device.")))?;
        match engine.save_attachment(message, &mut out) {
            Ok(_) => Ok(()),
            Err(problem) => {
                drop(out);
                let _ = std::fs::remove_file(&path);
                Err(problem.into())
            }
        }
    }

    /// Marks everything received in a chat as read.
    pub fn mark_read(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.mark_read(conversation)?)
    }

    /// Sets a chat's disappearing-message timer in seconds; 0 turns it off.
    pub fn set_timer(&self, conversation: i64, secs: u32) -> Result<(), NiixError> {
        Ok(self.engine()?.set_timer(conversation, secs)?)
    }

    /// Deletes a chat's messages on this device.
    pub fn clear_chat(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.clear_chat(conversation)?)
    }

    /// The chat with a contact, made if there isn't one yet.
    pub fn conversation_with(&self, contact: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.conversation_with(contact)?)
    }

    /// One contact, as it stands now.
    pub fn contact(&self, contact: i64) -> Result<ContactInfo, NiixError> {
        Ok(self.engine()?.contact(contact)?.into())
    }

    /// Accepts a contact's request, or adds someone met in a group to the contacts.
    pub fn accept_contact(&self, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.accept_contact(contact)?)
    }

    /// Blocks or unblocks a contact.
    pub fn set_blocked(&self, contact: i64, blocked: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_blocked(contact, blocked)?)
    }

    /// Changes what a contact is called.
    pub fn rename_contact(&self, contact: i64, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.rename_contact(contact, &name)?)
    }

    /// Records that the user compared safety numbers, or takes that back.
    pub fn set_verified(&self, contact: i64, verified: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_verified(contact, verified)?)
    }

    /// Lets a contact erase this device from afar, or stops letting them.
    pub fn set_may_wipe(&self, contact: i64, allowed: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_may_wipe(contact, allowed)?)
    }

    /// Erases a contact's devices, if they let you.
    pub fn wipe_contact(&self, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.wipe_contact(contact)?)
    }

    /// Allows calls with a verified contact, or stops.
    pub fn set_calls_allowed(&self, contact: i64, allowed: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_calls_allowed(contact, allowed)?)
    }

    /// Removes a contact with their chat.
    pub fn delete_contact(&self, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_contact(contact)?)
    }

    /// The safety number shared with a contact, once their key is known.
    pub fn safety_number(&self, contact: i64) -> Result<Option<String>, NiixError> {
        Ok(self.engine()?.safety_number(contact)?)
    }

    /// Everyone the user has accepted and not blocked, by name: who can be put in a group.
    pub fn contacts(&self) -> Result<Vec<ContactInfo>, NiixError> {
        Ok(self.engine()?.contacts()?.into_iter().filter(|c| c.accepted && !c.blocked).map(Into::into).collect())
    }

    /// Everyone the user has blocked, by name, to unblock.
    pub fn blocked(&self) -> Result<Vec<ContactInfo>, NiixError> {
        Ok(self.engine()?.contacts()?.into_iter().filter(|c| c.blocked).map(Into::into).collect())
    }

    /// Makes a group with the given contacts. Returns its chat.
    pub fn create_group(&self, name: String, members: Vec<i64>) -> Result<i64, NiixError> {
        Ok(self.engine()?.create_group(&name, &members)?)
    }

    /// A group and who is in it.
    pub fn group(&self, conversation: i64) -> Result<GroupInfo, NiixError> {
        Ok(self.engine()?.group(conversation)?.into())
    }

    /// Renames a group for everyone in it.
    pub fn rename_group(&self, conversation: i64, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.rename_group(conversation, &name)?)
    }

    /// Adds contacts to a group.
    pub fn add_group_members(&self, conversation: i64, contacts: Vec<i64>) -> Result<(), NiixError> {
        Ok(self.engine()?.add_group_members(conversation, &contacts)?)
    }

    /// Removes someone from a group; only its admin may.
    pub fn remove_group_member(&self, conversation: i64, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.remove_group_member(conversation, contact)?)
    }

    /// Sets a group's picture (a square JPEG or PNG of at most 64 KiB), or removes it.
    pub fn set_group_picture(&self, conversation: i64, image: Option<Vec<u8>>) -> Result<(), NiixError> {
        Ok(self.engine()?.set_group_picture(conversation, image.as_deref())?)
    }

    /// A group's picture.
    pub fn group_picture(&self, conversation: i64) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.group_picture(conversation))
    }

    /// True if only contacts may write.
    pub fn allowlist_only(&self) -> bool {
        self.engine().is_ok_and(|e| e.allowlist_only())
    }

    /// Lets only contacts write, or anyone.
    pub fn set_allowlist_only(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_allowlist_only(on)?)
    }

    /// True if contacts are told when this device is back online.
    pub fn announce_online(&self) -> bool {
        self.engine().is_ok_and(|e| e.announce_online())
    }

    /// Tells contacts when this device is back online, or stops.
    pub fn set_announce_online(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_announce_online(on)?)
    }

    /// True if cover traffic is sent.
    pub fn cover_traffic(&self) -> bool {
        self.engine().is_ok_and(|e| e.cover_traffic())
    }

    /// Sends cover traffic, or stops.
    pub fn set_cover_traffic(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_cover_traffic(on)?)
    }

    /// Hands the admin role of a group to another member.
    pub fn make_admin(&self, conversation: i64, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.make_admin(conversation, contact)?)
    }

    /// Leaves a group. Its chat stays.
    pub fn leave_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.leave_group(conversation)?)
    }

    /// Leaves a group if still in it, and deletes its chat.
    pub fn delete_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_group(conversation)?)
    }

    /// Takes up a group someone new added this device to.
    pub fn accept_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.accept_group(conversation)?)
    }
}

impl Niix {
    fn engine(&self) -> Result<NiixEngine, NiixError> {
        self.app.engine().ok_or_else(|| NiixError::WrongStage(i18n::tr("That isn't possible right now.")))
    }

    /// Passes the engine's events on to the listener for as long as the engine runs.
    fn follow(&self) {
        let Some(engine) = self.app.engine() else { return };
        let mut events = engine.events();
        let mut stopped = engine.stopped();
        drop(engine);
        let listener = Arc::clone(&self.listener);
        self.app.runtime().spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let event = tokio::select! {
                    event = events.recv() => match event {
                        Ok(event) => NiixEvent::from(event),
                        // Events were dropped under load: have everything read again.
                        Err(RecvError::Lagged(_)) => NiixEvent::Changed,
                        Err(RecvError::Closed) => return,
                    },
                    _ = stopped.changed() => return,
                };
                let current = listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if let Some(current) = current {
                    current.on_event(event);
                }
            }
        });
    }
}
