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
use niix_app::prefs::Prefs;
use niix_app::{App, AppError, NiixEngine};

uniffi::setup_scaffolding!();

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Stage {
    New,
    LockedWithPasscode,
    LockedWithoutPasscode,
    Open,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum NiixError {
    #[error("{0}")]
    WrongPasscode(String),
    #[error("{0}")]
    PasscodeTooShort(String),
    #[error("{0}")]
    WrongStage(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    KeyMismatch(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    TooLarge(String),
    #[error("{0}")]
    NotHere(String),
    #[error("{0}")]
    Failed(String),
}

// ---- NiixError ----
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

#[uniffi::export]
pub fn use_language(chosen: Option<String>, system: Vec<String>) -> String {
    let code = i18n::choose(chosen.as_deref(), &system);
    i18n::set_current(i18n::Catalog::load(code));
    code.to_owned()
}

#[uniffi::export]
pub fn translate(english: String) -> String {
    i18n::tr(&english)
}

#[uniffi::export]
pub fn translate_with(english: String, args: HashMap<String, String>) -> String {
    let pairs: Vec<(&str, &str)> = args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    i18n::trf(&english, &pairs)
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct TorProgress {
    pub percent: u8,
    pub ready: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ContactInfo {
    pub id: i64,
    pub name: String,
    pub address: String,
    pub verified: bool,
    pub blocked: bool,
    pub accepted: bool,
    pub calls: bool,
    pub they_allow_calls: bool,
    pub may_wipe: bool,
    pub can_wipe: bool,
}

// ---- ContactInfo ----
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NoticeKind {
    Created,
    Renamed,
    Added,
    Removed,
    Left,
    AddedYou,
    RemovedYou,
    CallOutgoing,
    CallIncoming,
    CallMissed,
    CallDeclined,
    AdminChanged,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct NoticeInfo {
    pub kind: NoticeKind,
    pub text: String,
}

// ---- NoticeInfo ----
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

#[derive(Debug, Clone, uniffi::Record)]
pub struct ChatInfo {
    pub conversation: i64,
    pub title: String,
    pub is_group: bool,
    pub contact: Option<ContactInfo>,
    pub members: u32,
    pub left: bool,
    pub accepted: bool,
    pub last_notice: Option<NoticeInfo>,
    pub last_sender: Option<String>,
    pub last_body: Option<String>,
    pub last_outgoing: bool,
    pub last_at: i64,
    pub last_has_file: bool,
    pub muted: bool,
}

// ---- ChatInfo ----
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
            last_has_file: c.last_has_attachment,
            muted: c.muted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MessageStatus {
    Waiting,
    Sent,
    Read,
    Received,
    Seen,
    Failed,
    Relayed,
}

// ---- MessageStatus ----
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileKind {
    File,
    Image,
    Voice,
}

// ---- FileKind ----
impl From<store::AttachmentKind> for FileKind {
    fn from(kind: store::AttachmentKind) -> Self {
        match kind {
            store::AttachmentKind::File => Self::File,
            store::AttachmentKind::Image => Self::Image,
            store::AttachmentKind::Voice => Self::Voice,
        }
    }
}

// ---- AttachmentKind ----
impl From<FileKind> for store::AttachmentKind {
    fn from(kind: FileKind) -> Self {
        match kind {
            FileKind::File => Self::File,
            FileKind::Image => Self::Image,
            FileKind::Voice => Self::Voice,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileState {
    Transferring,
    Here,
    Unavailable,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FileInfo {
    pub kind: FileKind,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub duration_ms: u32,
    pub state: FileState,
}

// ---- FileInfo ----
impl From<store::Attachment> for FileInfo {
    fn from(a: store::Attachment) -> Self {
        Self {
            kind: a.kind.into(),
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

#[derive(Debug, Clone, uniffi::Record)]
pub struct MessageInfo {
    pub id: i64,
    pub outgoing: bool,
    pub body: String,
    pub sent_at: i64,
    pub status: MessageStatus,
    pub file: Option<FileInfo>,
    pub sender_name: Option<String>,
    pub notice: Option<NoticeInfo>,
    pub reply: Option<QuoteInfo>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct QuoteInfo {
    pub id: Option<i64>,
    pub body: String,
    pub sender_name: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct GroupInfo {
    pub conversation: i64,
    pub title: String,
    pub members: Vec<ContactInfo>,
    pub admin_is_me: bool,
    pub admin: Option<i64>,
    pub left: bool,
    pub accepted: bool,
}

// ---- GroupInfo ----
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

// ---- MessageInfo ----
impl From<store::Message> for MessageInfo {
    fn from(m: store::Message) -> Self {
        Self {
            id: m.id,
            outgoing: m.outgoing,
            body: m.body,
            sent_at: m.sent_at,
            status: m.state.into(),
            file: m.attachment.map(Into::into),
            sender_name: m.sender_name,
            notice: m.notice.map(Into::into),
            reply: m.reply.map(|q| QuoteInfo { id: q.id, body: q.body, sender_name: q.sender_name }),
        }
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum NiixEvent {
    Call { call: CallDetails },
    MessageReceived { conversation: i64 },
    ContactRequest { contact: i64 },
    IdentityChanged { contact: i64 },
    Changed,
    ArrivedWhileLocked,
    Wiped,
    RingingWhileLocked { ringing: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallStatus {
    Calling,
    Ringing,
    Incoming,
    Connected,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallEndKind {
    HungUp,
    RemoteHungUp,
    Declined,
    Busy,
    NoAnswer,
    Missed,
    Unreachable,
    Lost,
    AnsweredElsewhere,
    NotPermitted,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct CallDetails {
    pub id: u64,
    pub contact: i64,
    pub conversation: i64,
    pub name: String,
    pub outgoing: bool,
    pub status: CallStatus,
    pub end: Option<CallEndKind>,
    pub connected_at: Option<i64>,
    pub muted: bool,
    pub code: String,
    pub quality: CallQualityKind,
}

// ---- CallDetails ----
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Standing {
    Main,
    Waiting,
    Linked,
    Unlinked,
}

// ---- Standing ----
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

#[derive(Debug, Clone, uniffi::Record)]
pub struct DeviceEntry {
    pub address: String,
    pub main: bool,
    pub this: bool,
}

// ---- NiixEvent ----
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
            | Event::ContactsChanged
            | Event::DevicesChanged => Self::Changed,
            Event::Call(info) => Self::Call { call: info.into() },
            Event::WipeRequested => Self::Wiped,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PrefsInfo {
    pub disconnect_when_locked: bool,
    pub ring_when_locked: bool,
    pub wipe_after_hours: u32,
    pub wipe_without_asking: bool,
    pub blur_previews: bool,
    pub block_screenshots: bool,
    pub update_over_tor: bool,
    pub prereleases: bool,
}

#[derive(uniffi::Object)]
pub struct VoiceRecording {
    inner: Mutex<Option<niix_app::core::voice::VoiceRecorder>>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct VoiceClip {
    pub ogg: Vec<u8>,
    pub duration_ms: u32,
}

fn nothing_recorded() -> NiixError {
    NiixError::Invalid(i18n::tr("Nothing was recorded. Check that a microphone is connected."))
}

fn recording_failed(e: impl std::fmt::Display) -> NiixError {
    NiixError::Failed(i18n::trf("Recording failed: {problem}", &[("problem", &e.to_string())]))
}

// ---- VoiceRecording ----
#[uniffi::export]
impl VoiceRecording {
    #[uniffi::constructor]
    pub fn new(sample_rate: u32) -> Result<Arc<Self>, NiixError> {
        let recorder = niix_app::core::voice::VoiceRecorder::new(sample_rate).map_err(recording_failed)?;
        Ok(Arc::new(Self { inner: Mutex::new(Some(recorder)) }))
    }

    pub fn push(&self, samples: Vec<i16>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.as_mut().is_some_and(|r| r.push(&samples).unwrap_or(false))
    }

    pub fn finish(&self) -> Result<VoiceClip, NiixError> {
        let recorder = self.inner.lock().unwrap_or_else(PoisonError::into_inner).take().ok_or_else(nothing_recorded)?;
        match recorder.finish() {
            Ok(clip) => Ok(VoiceClip { ogg: clip.ogg, duration_ms: clip.duration_ms }),
            Err(niix_app::core::voice::VoiceError::Empty) => Err(nothing_recorded()),
            Err(e) => Err(recording_failed(e)),
        }
    }

    pub fn cancel(&self) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

#[uniffi::export(with_foreign)]
pub trait NiixListener: Send + Sync {
    fn on_event(&self, event: NiixEvent);
}

type Listener = Mutex<Option<Arc<dyn NiixListener>>>;

fn notify(listener: &Listener, event: NiixEvent) {
    let current = listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(current) = current {
        current.on_event(event);
    }
}

#[derive(uniffi::Object)]
pub struct Niix {
    app: App,
    listener: Arc<Listener>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct UpdateOffer {
    pub version: String,
    pub notes: String,
    pub size: u64,
    pub url: String,
    pub code: u64,
    pub prerelease: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DiagLine {
    pub at: i64,
    pub text: String,
}

#[uniffi::export]
pub fn diagnostics() -> Vec<DiagLine> {
    niix_app::core::diag::lines().into_iter().map(|(at, text)| DiagLine { at, text }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallQualityKind {
    Good,
    Slow,
    Stalled,
}

// ---- Niix ----
#[uniffi::export]
impl Niix {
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
                notify(&listener, NiixEvent::RingingWhileLocked { ringing: now });
            }
        });
        let arrived = niix.app.arrived_while_locked();
        let listener = Arc::clone(&niix.listener);
        let alive = Arc::downgrade(&niix);
        niix.app.runtime().spawn(async move {
            loop {
                arrived.notified().await;
                let Some(niix) = alive.upgrade() else { return };
                if niix.app.is_open() {
                    continue;
                }
                drop(niix);
                notify(&listener, NiixEvent::ArrivedWhileLocked);
            }
        });
        Ok(niix)
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn NiixListener>>) {
        *self.listener.lock().unwrap_or_else(PoisonError::into_inner) = listener;
    }

    pub fn stage(&self) -> Stage {
        match self.app.stage() {
            niix_app::Stage::New => Stage::New,
            niix_app::Stage::Locked { passcode: true } => Stage::LockedWithPasscode,
            niix_app::Stage::Locked { passcode: false } => Stage::LockedWithoutPasscode,
            niix_app::Stage::Open => Stage::Open,
        }
    }

    pub fn prefs(&self) -> PrefsInfo {
        let prefs = self.app.prefs();
        PrefsInfo {
            disconnect_when_locked: prefs.disconnect_when_locked,
            ring_when_locked: prefs.ring_when_locked,
            wipe_after_hours: prefs.wipe_after_hours,
            wipe_without_asking: prefs.wipe_without_asking,
            blur_previews: prefs.blur_previews,
            block_screenshots: prefs.block_screenshots,
            update_over_tor: prefs.update_over_tor,
            prereleases: prefs.prereleases,
        }
    }

    pub fn set_prefs(&self, prefs: PrefsInfo) -> Result<(), NiixError> {
        let current = self.app.prefs();
        Ok(self.app.set_prefs(&Prefs {
            disconnect_when_locked: prefs.disconnect_when_locked,
            ring_when_locked: prefs.ring_when_locked,
            wipe_after_hours: prefs.wipe_after_hours,
            wipe_without_asking: prefs.wipe_without_asking,
            blur_previews: prefs.blur_previews,
            block_screenshots: prefs.block_screenshots,
            update_over_tor: prefs.update_over_tor,
            prereleases: prefs.prereleases,
            ..current
        })?)
    }

    pub fn create(&self, name: String, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.create(&name, passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    pub fn create_linked(&self, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.create_linked(passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    pub fn unlock(&self, passcode: Option<String>) -> Result<(), NiixError> {
        self.app.unlock(passcode.as_deref())?;
        self.follow();
        Ok(())
    }

    pub fn lock(&self) {
        self.app.lock_now();
    }

    pub fn receiving_while_locked(&self) -> bool {
        self.app.receiving_while_locked()
    }

    pub fn decline_locked_call(&self) {
        self.app.decline_locked_call();
    }

    pub fn answer_next_call(&self) {
        self.app.answer_next_call();
    }

    pub fn backup(&self, passphrase: String, path: String) -> Result<(), NiixError> {
        Ok(self.app.backup(&passphrase, &PathBuf::from(path))?)
    }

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

    pub fn passcode_wait(&self) -> u64 {
        self.app.passcode_wait()
    }

    pub fn has_passcode(&self) -> bool {
        self.app.has_passcode()
    }

    pub fn set_passcode(&self, passcode: Option<String>) -> Result<(), NiixError> {
        Ok(self.app.set_passcode(passcode.as_deref())?)
    }

    pub fn wipe(&self) -> Result<(), NiixError> {
        Ok(self.app.wipe()?)
    }

    pub fn wipe_everywhere(&self) -> Result<(), NiixError> {
        Ok(self.app.wipe_everywhere()?)
    }

    pub fn set_duress(&self, passcode: Option<String>, decoy_name: String) -> Result<(), NiixError> {
        Ok(self.app.set_duress(passcode.as_deref().map(|p| (p, decoy_name.as_str())))?)
    }

    pub fn tor_progress(&self) -> Option<TorProgress> {
        self.app.tor_progress().map(|p| TorProgress { percent: p.percent, ready: p.ready })
    }

    pub fn retry_now(&self) -> Result<(), NiixError> {
        Ok(self.engine()?.retry_now()?)
    }

    pub fn contact_code(&self) -> Result<String, NiixError> {
        Ok(self.engine()?.contact_code().to_string())
    }

    pub fn fingerprint(&self) -> Result<String, NiixError> {
        let key = self.engine()?.contact_code().identity_key.serialize();
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let groups: Vec<&str> = hex.as_bytes().chunks(5).filter_map(|c| std::str::from_utf8(c).ok()).collect();
        Ok(groups.join(" "))
    }

    pub fn name(&self) -> Result<String, NiixError> {
        Ok(self.engine()?.name()?)
    }

    pub fn set_name(&self, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.set_name(&name)?)
    }

    pub fn offline_delivery(&self) -> Result<bool, NiixError> {
        Ok(self.engine()?.offline_delivery())
    }

    pub fn set_offline_delivery(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_offline_delivery(on)?)
    }

    pub fn relays(&self) -> Result<Vec<String>, NiixError> {
        Ok(self.engine()?.relays().iter().map(|r| r.as_str().to_owned()).collect())
    }

    pub fn set_relays(&self, relays: Vec<String>) -> Result<(), NiixError> {
        let parsed: Option<Vec<_>> =
            relays.iter().filter(|r| !r.trim().is_empty()).map(|r| niix_app::core::nostr::RelayUrl::parse(r)).collect();
        let parsed = parsed.ok_or_else(|| {
            NiixError::Invalid(i18n::tr("Relays are written wss://… (or ws://… for an onion address), one per line."))
        })?;
        Ok(self.engine()?.set_relays(&parsed)?)
    }

    pub fn chats(&self) -> Result<Vec<ChatInfo>, NiixError> {
        Ok(self.engine()?.chats()?.into_iter().map(Into::into).collect())
    }

    pub fn chat(&self, conversation: i64) -> Result<ChatInfo, NiixError> {
        self.engine()?
            .chats()?
            .into_iter()
            .find(|c| c.conversation == conversation)
            .map(Into::into)
            .ok_or_else(|| NiixError::NotFound(i18n::tr("That isn't there any more.")))
    }

    pub fn messages(&self, conversation: i64) -> Result<Vec<MessageInfo>, NiixError> {
        Ok(self.engine()?.messages(conversation)?.into_iter().map(Into::into).collect())
    }

    pub fn start_call(&self, conversation: i64) -> Result<CallDetails, NiixError> {
        Ok(self.engine()?.start_call(conversation)?.into())
    }

    pub fn answer_call(&self, call: u64) -> Result<(), NiixError> {
        Ok(self.engine()?.answer_call(call)?)
    }

    pub fn end_call(&self, call: u64) -> Result<(), NiixError> {
        self.engine()?.end_call(call);
        Ok(())
    }

    pub fn set_call_muted(&self, call: u64, muted: bool) -> Result<(), NiixError> {
        self.engine()?.set_call_muted(call, muted);
        Ok(())
    }

    pub fn calls(&self) -> Result<Vec<CallDetails>, NiixError> {
        Ok(self.engine()?.calls().into_iter().map(Into::into).collect())
    }

    pub fn push_call_audio(&self, call: u64, pcm: Vec<u8>) {
        if let Ok(engine) = self.engine() {
            let samples: Vec<i16> =
                pcm.chunks_exact(2).map(|b| i16::from_le_bytes(b.try_into().unwrap_or([0, 0]))).collect();
            engine.push_call_audio(call, &samples);
        }
    }

    pub fn pull_call_audio(&self, call: u64, count: u32) -> Vec<u8> {
        let mut samples = vec![0i16; usize::try_from(count.min(48_000)).unwrap_or(0)];
        if let Ok(engine) = self.engine() {
            engine.pull_call_audio(call, &mut samples);
        }
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    pub fn can_update(&self) -> bool {
        niix_app::core::update::built_in_key().is_ok() && niix_app::core::update::built_in_notice_url().is_some()
    }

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

    pub fn standing(&self) -> Result<Standing, NiixError> {
        Ok(self.engine()?.standing().into())
    }

    pub fn stop_waiting(&self, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.stop_waiting(&name)?)
    }

    pub fn link_code(&self) -> Result<Option<String>, NiixError> {
        Ok(self.engine()?.link_code()?.map(|c| c.to_string()))
    }

    pub fn link_device(&self, code: String) -> Result<(), NiixError> {
        let code = LinkCode::parse(&code)
            .map_err(|_| NiixError::Invalid(i18n::tr("That isn't a link code. Check it and try again.")))?;
        Ok(self.engine()?.link_device(&code)?)
    }

    pub fn devices(&self) -> Result<Vec<DeviceEntry>, NiixError> {
        Ok(self
            .engine()?
            .devices()
            .into_iter()
            .map(|d| DeviceEntry { address: d.address.to_base32(), main: d.main, this: d.this })
            .collect())
    }

    pub fn unlink_device(&self, address: String) -> Result<(), NiixError> {
        let address =
            OnionAddress::parse(&address).map_err(|_| NiixError::Invalid(i18n::tr("That isn't a NiiX address.")))?;
        Ok(self.engine()?.unlink_device(&address)?)
    }

    pub fn add_contact(&self, code: String, name: String) -> Result<i64, NiixError> {
        let engine = self.engine()?;
        let code = ContactCode::parse(&code)
            .map_err(|_| NiixError::Invalid(i18n::tr("That isn't a contact code. Check it and try again.")))?;
        let contact = engine.add_contact(&code, &name)?;
        Ok(engine.conversation_with(contact)?)
    }

    pub fn send_text(&self, conversation: i64, body: String) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_text(conversation, &body)?)
    }

    pub fn send_reply(&self, conversation: i64, body: String, reply_to: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_reply(conversation, &body, reply_to)?)
    }

    pub fn delete_message(&self, message: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_message(message)?)
    }

    pub fn delete_for_everyone(&self, message: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_for_everyone(message)?)
    }

    pub fn send_again(&self, message: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.send_again(message)?)
    }

    pub fn set_muted(&self, conversation: i64, muted: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_muted(conversation, muted)?)
    }

    pub fn is_muted(&self, conversation: i64) -> bool {
        self.engine().is_ok_and(|e| e.is_muted(conversation))
    }

    pub fn set_picture(&self, image: Option<Vec<u8>>) -> Result<(), NiixError> {
        Ok(self.engine()?.set_picture(image.as_deref())?)
    }

    pub fn picture(&self) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.picture())
    }

    pub fn contact_picture(&self, contact: i64) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.contact_picture(contact))
    }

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
        let file = NewFile { kind: kind.into(), name: &name, mime: &mime, duration_ms, caption: &caption, reply_to };
        Ok(self.engine()?.send_file(conversation, &mut source, file)?)
    }

    pub fn file_bytes(&self, message: i64, max: u64) -> Result<Vec<u8>, NiixError> {
        Ok(self.engine()?.attachment_bytes(message, max)?)
    }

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

    pub fn mark_read(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.mark_read(conversation)?)
    }

    pub fn set_timer(&self, conversation: i64, secs: u32) -> Result<(), NiixError> {
        Ok(self.engine()?.set_timer(conversation, secs)?)
    }

    pub fn clear_chat(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.clear_chat(conversation)?)
    }

    pub fn conversation_with(&self, contact: i64) -> Result<i64, NiixError> {
        Ok(self.engine()?.conversation_with(contact)?)
    }

    pub fn contact(&self, contact: i64) -> Result<ContactInfo, NiixError> {
        Ok(self.engine()?.contact(contact)?.into())
    }

    pub fn accept_contact(&self, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.accept_contact(contact)?)
    }

    pub fn set_blocked(&self, contact: i64, blocked: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_blocked(contact, blocked)?)
    }

    pub fn rename_contact(&self, contact: i64, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.rename_contact(contact, &name)?)
    }

    pub fn set_verified(&self, contact: i64, verified: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_verified(contact, verified)?)
    }

    pub fn set_may_wipe(&self, contact: i64, allowed: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_may_wipe(contact, allowed)?)
    }

    pub fn wipe_contact(&self, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.wipe_contact(contact)?)
    }

    pub fn set_calls_allowed(&self, contact: i64, allowed: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_calls_allowed(contact, allowed)?)
    }

    pub fn safety_number(&self, contact: i64) -> Result<Option<String>, NiixError> {
        Ok(self.engine()?.safety_number(contact)?)
    }

    pub fn contacts(&self) -> Result<Vec<ContactInfo>, NiixError> {
        Ok(self.engine()?.contacts()?.into_iter().filter(|c| c.accepted && !c.blocked).map(Into::into).collect())
    }

    pub fn blocked(&self) -> Result<Vec<ContactInfo>, NiixError> {
        Ok(self.engine()?.contacts()?.into_iter().filter(|c| c.blocked).map(Into::into).collect())
    }

    pub fn create_group(&self, name: String, members: Vec<i64>) -> Result<i64, NiixError> {
        Ok(self.engine()?.create_group(&name, &members)?)
    }

    pub fn group(&self, conversation: i64) -> Result<GroupInfo, NiixError> {
        Ok(self.engine()?.group(conversation)?.into())
    }

    pub fn rename_group(&self, conversation: i64, name: String) -> Result<(), NiixError> {
        Ok(self.engine()?.rename_group(conversation, &name)?)
    }

    pub fn add_group_members(&self, conversation: i64, contacts: Vec<i64>) -> Result<(), NiixError> {
        Ok(self.engine()?.add_group_members(conversation, &contacts)?)
    }

    pub fn remove_group_member(&self, conversation: i64, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.remove_group_member(conversation, contact)?)
    }

    pub fn set_group_picture(&self, conversation: i64, image: Option<Vec<u8>>) -> Result<(), NiixError> {
        Ok(self.engine()?.set_group_picture(conversation, image.as_deref())?)
    }

    pub fn group_picture(&self, conversation: i64) -> Option<Vec<u8>> {
        self.engine().ok().and_then(|e| e.group_picture(conversation))
    }

    pub fn allowlist_only(&self) -> bool {
        self.engine().is_ok_and(|e| e.allowlist_only())
    }

    pub fn set_allowlist_only(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_allowlist_only(on)?)
    }

    pub fn announce_online(&self) -> bool {
        self.engine().is_ok_and(|e| e.announce_online())
    }

    pub fn set_announce_online(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_announce_online(on)?)
    }

    pub fn cover_traffic(&self) -> bool {
        self.engine().is_ok_and(|e| e.cover_traffic())
    }

    pub fn set_cover_traffic(&self, on: bool) -> Result<(), NiixError> {
        Ok(self.engine()?.set_cover_traffic(on)?)
    }

    pub fn make_admin(&self, conversation: i64, contact: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.make_admin(conversation, contact)?)
    }

    pub fn leave_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.leave_group(conversation)?)
    }

    pub fn delete_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.delete_group(conversation)?)
    }

    pub fn accept_group(&self, conversation: i64) -> Result<(), NiixError> {
        Ok(self.engine()?.accept_group(conversation)?)
    }
}

impl Niix {
    fn engine(&self) -> Result<NiixEngine, NiixError> {
        self.app.engine().ok_or_else(|| NiixError::WrongStage(i18n::tr("That isn't possible right now.")))
    }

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
                        Err(RecvError::Lagged(_)) => NiixEvent::Changed,
                        Err(RecvError::Closed) => return,
                    },
                    _ = stopped.changed() => return,
                };
                notify(&listener, event);
            }
        });
    }
}
