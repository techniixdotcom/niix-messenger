use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use prost::Message as _;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::mpsc;

use super::{
    Arc, Contact, Content, Duration, Engine, EngineError, Event, Id, Mutex, NoticeKind, OnionAddress, PoisonError,
    SealedKind, Sessions, Transport, content, frame, now_millis, proto, receive, send, store, timeout, wire,
};
use crate::call::{self, MAX_OUTGOING, Opener, Sealer, Sound};
use crate::proto::{CallAudio, CallEndReason, CallSignal, Empty, call_signal};

pub type CallId = u64;

const RING_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(20);
const PING_EVERY: Duration = Duration::from_secs(5);
const OFFER_MAX_AGE_MS: u64 = 60_000;
const QUALITY_CHECK_EVERY: Duration = Duration::from_millis(500);
const SLOW_AFTER: Duration = Duration::from_millis(1500);
const STALLED_AFTER: Duration = Duration::from_secs(6);
const LOCKED_RETRY: Duration = Duration::from_secs(3);
const RING_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallQuality {
    #[default]
    Good,
    Slow,
    Stalled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    Calling,
    Ringing,
    Incoming,
    Connected,
    Ended(CallEnd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallEnd {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallInfo {
    pub id: CallId,
    pub contact: Id,
    pub conversation: Id,
    pub name: String,
    pub outgoing: bool,
    pub state: CallState,
    pub connected_at: Option<i64>,
    pub muted: bool,
    pub code: String,
    pub quality: CallQuality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Nothing,
    Answer,
    End,
}

pub(super) struct Call {
    info: Mutex<CallInfo>,
    sound: Mutex<Sound>,
    outgoing: mpsc::Sender<CallAudio>,
    control: tokio::sync::watch::Sender<Control>,
}

#[derive(Default)]
pub(super) struct Calls {
    live: Mutex<HashMap<CallId, Arc<Call>>>,
    next: AtomicU64,
    answer_next: Mutex<Option<tokio::time::Instant>>,
}

struct Offer {
    sent_at: u64,
    secret: [u8; 32],
    call_id: [u8; 16],
}

enum Leg<S> {
    Open(usize, WriteHalf<S>, Sealer),
    Said(usize, CallSignal),
    Gone(usize),
}

struct Tasks(Vec<tokio::task::JoinHandle<()>>);

// ---- Tasks ----
impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

fn signal(kind: call_signal::Kind) -> CallSignal {
    CallSignal { kind: Some(kind) }
}

async fn say<S: tokio::io::AsyncWrite>(
    writer: &mut WriteHalf<S>,
    sealer: &mut Sealer,
    kind: call_signal::Kind,
) -> bool {
    let Ok(sealed) = sealer.seal(&signal(kind)) else { return false };
    matches!(timeout(SILENCE_TIMEOUT, wire::write_frame(writer, &sealed)).await, Ok(Ok(())))
}

async fn listen<S: tokio::io::AsyncRead>(index: usize, reader: ReadHalf<S>, opener: Opener, to: mpsc::Sender<Leg<S>>) {
    if hear(index, reader, opener, &to).await.is_some() {
        let _ = to.send(Leg::Gone(index)).await;
    }
}

async fn hear<S: tokio::io::AsyncRead>(
    index: usize,
    mut reader: ReadHalf<S>,
    mut opener: Opener,
    to: &mpsc::Sender<Leg<S>>,
) -> Option<bool> {
    let mut said_anything = false;
    loop {
        let Ok(Ok(bytes)) = timeout(SILENCE_TIMEOUT, wire::read_frame(&mut reader)).await else { break };
        let Ok(said) = opener.open(&bytes) else { break };
        said_anything = true;
        if to.send(Leg::Said(index, said)).await.is_err() {
            return None;
        }
    }
    Some(said_anything)
}

// ---- Calls ----
impl Calls {
    fn get(&self, id: CallId) -> Option<Arc<Call>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned()
    }

    fn busy(&self) -> bool {
        !self.live.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }
}

// ---- Call ----
impl Call {
    fn info(&self) -> CallInfo {
        self.info.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn connected(&self) -> bool {
        self.info.lock().unwrap_or_else(PoisonError::into_inner).state == CallState::Connected
    }
}

// ---- Engine ----
impl<T: Transport> Engine<T> {
    pub fn start_call(&self, conversation: Id) -> Result<CallInfo, EngineError> {
        let runtime = self.inner.runtime.get().cloned().ok_or(EngineError::Invalid("not started"))?;
        if self.inner.calls.busy() {
            return Err(EngineError::Invalid("already in a call"));
        }
        let call_id: [u8; 16] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
        let secret: [u8; 32] = crate::random::array().map_err(|_| EngineError::Invalid("no randomness"))?;
        let (contact, targets) = self.with(|s| {
            super::sendable(&s.me)?;
            let conn = s.db.connection();
            let id = store::contact_of(conn, conversation)?.ok_or(EngineError::Invalid("calls are one to one"))?;
            let contact = store::contact(conn, id)?.ok_or(EngineError::NotFound)?;
            if !contact.accepted || contact.blocked {
                return Err(EngineError::Invalid("only accepted contacts can be called"));
            }
            if !super::consent::allowed(&contact) {
                return Err(EngineError::Invalid("calls not allowed"));
            }
            let targets: Vec<(OnionAddress, Option<zeroize::Zeroizing<[u8; 32]>>)> =
                store::contact_targets(conn, &contact)?
                    .into_iter()
                    .map(|device| (device, super::consent::ring_key_for(conn, &device)))
                    .collect();
            Ok::<_, EngineError>((contact, targets))
        })?;
        let offer = Offer { sent_at: u64::try_from(now_millis()).unwrap_or(0), secret, call_id };
        let code = call::safety_code(&secret, &call_id);
        let (call, audio) = self.new_call(&contact, conversation, true, CallState::Calling, code)?;
        let info = call.info();
        let engine = self.clone();
        runtime.spawn(async move { engine.run_outgoing(call, audio, targets, offer).await });
        self.emit(Event::Call(info.clone()));
        Ok(info)
    }

    pub fn answer_call(&self, call: CallId) -> Result<(), EngineError> {
        let call = self.inner.calls.get(call).ok_or(EngineError::NotFound)?;
        if call.info().state != CallState::Incoming {
            return Err(EngineError::Invalid("not ringing"));
        }
        call.control.send_replace(Control::Answer);
        Ok(())
    }

    pub fn answer_next_call(&self, within: Duration) {
        *self.inner.calls.answer_next.lock().unwrap_or_else(PoisonError::into_inner) =
            tokio::time::Instant::now().checked_add(within);
    }

    pub(super) fn end_calls_with(&self, contact: Id) {
        let live: Vec<Arc<Call>> =
            self.inner.calls.live.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
        for call in live {
            if call.info().contact == contact {
                call.control.send_replace(Control::End);
            }
        }
    }

    pub fn end_call(&self, call: CallId) {
        if let Some(call) = self.inner.calls.get(call) {
            call.control.send_replace(Control::End);
        }
    }

    pub fn set_call_muted(&self, call: CallId, muted: bool) {
        let Some(call) = self.inner.calls.get(call) else { return };
        call.sound.lock().unwrap_or_else(PoisonError::into_inner).set_muted(muted);
        let info = {
            let mut info = call.info.lock().unwrap_or_else(PoisonError::into_inner);
            info.muted = muted;
            info.clone()
        };
        self.emit(Event::Call(info));
    }

    pub fn call_info(&self, call: CallId) -> Option<CallInfo> {
        self.inner.calls.get(call).map(|c| c.info())
    }

    pub fn calls(&self) -> Vec<CallInfo> {
        self.inner.calls.live.lock().unwrap_or_else(PoisonError::into_inner).values().map(|c| c.info()).collect()
    }

    pub fn push_call_audio(&self, call: CallId, samples: &[i16]) {
        let Some(call) = self.inner.calls.get(call).filter(|c| c.connected()) else { return };
        let packets = call.sound.lock().unwrap_or_else(PoisonError::into_inner).capture(samples).unwrap_or_default();
        for packet in packets {
            let _ = call.outgoing.try_send(packet);
        }
    }

    pub fn pull_call_audio(&self, call: CallId, out: &mut [i16]) {
        match self.inner.calls.get(call).filter(|c| c.connected()) {
            Some(call) => call.sound.lock().unwrap_or_else(PoisonError::into_inner).play(out),
            None => out.fill(0),
        }
    }

    fn new_call(
        &self,
        contact: &Contact,
        conversation: Id,
        outgoing: bool,
        state: CallState,
        code: String,
    ) -> Result<(Arc<Call>, mpsc::Receiver<CallAudio>), EngineError> {
        let sound = Sound::new().map_err(|_| EngineError::Invalid("sound isn't available"))?;
        let (to_network, audio) = mpsc::channel(MAX_OUTGOING);
        let id = self.inner.calls.next.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let call = Arc::new(Call {
            info: Mutex::new(CallInfo {
                id,
                contact: contact.id,
                conversation,
                name: contact.name.clone(),
                outgoing,
                state,
                connected_at: None,
                muted: false,
                code,
                quality: CallQuality::Good,
            }),
            sound: Mutex::new(sound),
            outgoing: to_network,
            control: tokio::sync::watch::Sender::new(Control::Nothing),
        });
        self.inner.calls.live.lock().unwrap_or_else(PoisonError::into_inner).insert(id, Arc::clone(&call));
        Ok((call, audio))
    }

    fn set_quality(&self, call: &Call, quality: CallQuality) {
        let info = {
            let mut info = call.info.lock().unwrap_or_else(PoisonError::into_inner);
            if info.quality == quality {
                return;
            }
            if quality != CallQuality::Good {
                crate::diag::note(format!("Call sound {quality:?}"));
            }
            info.quality = quality;
            info.clone()
        };
        self.emit(Event::Call(info));
    }

    fn set_state(&self, call: &Call, state: CallState) {
        let info = {
            let mut info = call.info.lock().unwrap_or_else(PoisonError::into_inner);
            if info.state == state {
                return;
            }
            info.state = state;
            if state == CallState::Connected {
                info.connected_at = Some(now_millis());
            }
            info.clone()
        };
        self.emit(Event::Call(info));
    }

    fn end_call_as(&self, call: &Call, end: CallEnd) {
        let info = {
            let mut info = call.info.lock().unwrap_or_else(PoisonError::into_inner);
            info.state = CallState::Ended(end);
            info.clone()
        };
        crate::diag::note(format!("Call ended: {end:?}"));
        self.inner.calls.live.lock().unwrap_or_else(PoisonError::into_inner).remove(&info.id);
        let now = now_millis();
        let seconds = info.connected_at.map(|at| (now.saturating_sub(at) / 1000).to_string()).unwrap_or_default();
        let (kind, by) = match (info.outgoing, info.connected_at.is_some(), end) {
            (true, _, _) => (NoticeKind::CallOutgoing, None),
            (false, true, _) => (NoticeKind::CallIncoming, Some(info.contact)),
            (false, false, CallEnd::Declined) => (NoticeKind::CallDeclined, Some(info.contact)),
            (false, false, _) => (NoticeKind::CallMissed, Some(info.contact)),
        };
        let _ = self.with(|s| super::notice(s.db.connection(), info.conversation, by, kind, seconds, now));
        self.emit(Event::Synced { conversation: info.conversation });
        self.emit(Event::Call(info));
    }

    pub(super) fn seal_now(&self, recipient: &OnionAddress, payload: &[u8]) -> Option<proto::Deliver> {
        self.with(|s| {
            let sealed = Sessions::new(&s.db, &s.account).encrypt(recipient, payload).ok()?;
            let handshake = sealed.kind == SealedKind::Handshake;
            Some(proto::Deliver {
                sender: s.account.address().public_key_bytes().to_vec(),
                handshake,
                ciphertext: sealed.bytes,
                certificate: if handshake { s.account.certificate().to_vec() } else { Vec::new() },
            })
        })
    }

    async fn reach(
        &self,
        device: OnionAddress,
        offer: &Offer,
    ) -> Option<(ReadHalf<T::Stream>, WriteHalf<T::Stream>, Sealer, Opener)> {
        let leg: [u8; call::LEG_LEN] = crate::random::array().ok()?;
        let content = Content::of(content::Kind::CallOffer(proto::CallOffer {
            call_id: offer.call_id.to_vec(),
            key: offer.secret.to_vec(),
            sent_at: offer.sent_at,
            leg: leg.to_vec(),
        }))
        .encode_to_vec();
        let mut stream = timeout(CALL_CONNECT_TIMEOUT, self.inner.transport.connect(device)).await.ok()?.ok()?;
        let ready = self.with(|s| Sessions::new(&s.db, &s.account).has_session(&device)).ok()?;
        if !ready {
            send(&mut stream, frame::Kind::BundleRequest(proto::BundleRequest {})).await.ok()?;
            let Some(frame::Kind::Bundle(bundle)) = receive(&mut stream).await.ok()? else { return None };
            self.begin_session(&device, &bundle).ok()?;
        }
        let deliver = self.seal_now(&device, &content)?;
        send(&mut stream, frame::Kind::CallOpen(deliver)).await.ok()?;
        let (sealer, opener) = call::keys(&offer.secret, &offer.call_id, &leg, true).ok()?;
        let (reader, writer) = tokio::io::split(stream);
        Some((reader, writer, sealer, opener))
    }

    async fn ring_locked(&self, device: OnionAddress, key: &[u8; 32]) -> Option<T::Stream> {
        let now = u64::try_from(now_millis()).unwrap_or(0);
        let token = crate::ring::token(key, &device, now)?;
        let mut stream = timeout(CALL_CONNECT_TIMEOUT, self.inner.transport.connect(device)).await.ok()?.ok()?;
        send(&mut stream, frame::Kind::CallRing(proto::CallRing { token })).await.ok()?;
        let bytes = timeout(RING_ANSWER_TIMEOUT, wire::read_frame(&mut stream)).await.ok()?.ok()?;
        match proto::Frame::decode(bytes.as_slice()).ok()?.kind {
            Some(frame::Kind::RingAnswer(answer)) if answer.ringing => Some(stream),
            _ => None,
        }
    }

    async fn call_device(
        &self,
        index: usize,
        device: OnionAddress,
        ring_key: Option<zeroize::Zeroizing<[u8; 32]>>,
        offer: Arc<Offer>,
        to: mpsc::Sender<Leg<T::Stream>>,
    ) {
        let (verdict, mut ring_verdict) = tokio::sync::watch::channel(ring_key.as_ref().map(|_| None::<bool>));
        let declined = Arc::new(AtomicBool::new(false));
        let _ring = ring_key.map(|key| {
            let (engine, to, declined) = (self.clone(), to.clone(), Arc::clone(&declined));
            Tasks(vec![tokio::spawn(async move {
                let Some(mut stream) = engine.ring_locked(device, &key).await else {
                    verdict.send_replace(Some(Some(false)));
                    return;
                };
                verdict.send_replace(Some(Some(true)));
                let _ = to.send(Leg::Said(index, signal(call_signal::Kind::Ringing(Empty {})))).await;
                if let Ok(bytes) = wire::read_frame(&mut stream).await
                    && let Ok(proto::Frame { kind: Some(frame::Kind::RingAnswer(answer)) }) =
                        proto::Frame::decode(bytes.as_slice())
                    && answer.declined
                {
                    declined.store(true, Ordering::Relaxed);
                    let end = signal(call_signal::Kind::End(CallEndReason::Declined as i32));
                    let _ = to.send(Leg::Said(index, end)).await;
                }
                std::future::pending::<()>().await;
            })])
        });
        let deadline = tokio::time::Instant::now().checked_add(RING_TIMEOUT);
        loop {
            let mut said = false;
            if let Some((reader, writer, sealer, opener)) = self.reach(device, &offer).await {
                if to.send(Leg::Open(index, writer, sealer)).await.is_err() {
                    return;
                }
                match hear(index, reader, opener, &to).await {
                    Some(heard) => said = heard,
                    None => return,
                }
            }
            if declined.load(Ordering::Relaxed) {
                return;
            }
            let rings = if said {
                false
            } else {
                let decided = timeout(RING_ANSWER_TIMEOUT, ring_verdict.wait_for(|v| !matches!(v, Some(None)))).await;
                matches!(decided.ok().and_then(Result::ok).map(|v| *v), Some(Some(Some(true))))
            };
            let time_left = deadline.is_some_and(|d| tokio::time::Instant::now() < d);
            if !rings || !time_left {
                let _ = to.send(Leg::Gone(index)).await;
                return;
            }
            tokio::time::sleep(LOCKED_RETRY).await;
        }
    }

    async fn run_outgoing(
        &self,
        call: Arc<Call>,
        audio: mpsc::Receiver<CallAudio>,
        targets: Vec<(OnionAddress, Option<zeroize::Zeroizing<[u8; 32]>>)>,
        offer: Offer,
    ) {
        let (to_coordinator, mut legs) = mpsc::channel::<Leg<T::Stream>>(64);
        let mut tasks = Tasks(Vec::with_capacity(targets.len()));
        let offer = Arc::new(offer);
        let count = targets.len();
        for (index, (device, ring_key)) in targets.into_iter().enumerate() {
            let engine = self.clone();
            let (offer, to) = (Arc::clone(&offer), to_coordinator.clone());
            tasks.0.push(tokio::spawn(async move {
                engine.call_device(index, device, ring_key, offer, to).await;
            }));
        }
        drop(to_coordinator);
        let mut open: HashMap<usize, (WriteHalf<T::Stream>, Sealer)> = HashMap::new();
        let mut finished: HashSet<usize> = HashSet::new();
        let mut refused: Option<CallEnd> = None;
        let mut control = call.control.subscribe();
        let mut stop = self.stopped();
        let ring = tokio::time::sleep(RING_TIMEOUT);
        tokio::pin!(ring);
        let winner = loop {
            tokio::select! {
                leg = legs.recv() => match leg {
                    Some(Leg::Open(index, writer, sealer)) => {
                        open.insert(index, (writer, sealer));
                    }
                    Some(Leg::Said(index, said)) => match said.kind {
                        Some(call_signal::Kind::Ringing(_)) => self.set_state(&call, CallState::Ringing),
                        Some(call_signal::Kind::Accept(_)) => {
                            if let Some(chosen) = open.remove(&index) {
                                break (index, chosen);
                            }
                        }
                        Some(call_signal::Kind::End(reason)) => {
                            let end = match CallEndReason::try_from(reason).unwrap_or(CallEndReason::Unknown) {
                                CallEndReason::Busy => CallEnd::Busy,
                                CallEndReason::NotPermitted => CallEnd::NotPermitted,
                                _ => CallEnd::Declined,
                            };
                            refused = Some(match refused {
                                Some(earlier) if end == CallEnd::NotPermitted => earlier,
                                _ => end,
                            });
                            open.remove(&index);
                            finished.insert(index);
                            if finished.len() >= count {
                                self.refused(&call, refused.unwrap_or(CallEnd::Declined));
                                return;
                            }
                        }
                        _ => {}
                    },
                    Some(Leg::Gone(index)) => {
                        open.remove(&index);
                        finished.insert(index);
                        if finished.len() >= count {
                            self.refused(&call, refused.unwrap_or(CallEnd::Unreachable));
                            return;
                        }
                    }
                    None => {
                        self.refused(&call, refused.unwrap_or(CallEnd::Unreachable));
                        return;
                    }
                },
                () = &mut ring => {
                    for (writer, sealer) in open.values_mut() {
                        say(writer, sealer, call_signal::Kind::End(CallEndReason::NoAnswer as i32)).await;
                    }
                    self.end_call_as(&call, CallEnd::NoAnswer);
                    return;
                }
                changed = control.changed() => {
                    if changed.is_err() || *control.borrow() == Control::End {
                        for (writer, sealer) in open.values_mut() {
                            say(writer, sealer, call_signal::Kind::End(CallEndReason::HungUp as i32)).await;
                        }
                        self.end_call_as(&call, CallEnd::HungUp);
                        return;
                    }
                }
                _ = stop.changed() => {
                    self.end_call_as(&call, CallEnd::Lost);
                    return;
                }
            }
        };
        for (writer, sealer) in open.values_mut() {
            say(writer, sealer, call_signal::Kind::End(CallEndReason::AnsweredElsewhere as i32)).await;
        }
        drop(open);
        let (index, (writer, sealer)) = winner;
        for (other, task) in tasks.0.iter().enumerate() {
            if other != index {
                task.abort();
            }
        }
        self.talk(&call, audio, index, writer, sealer, legs).await;
        drop(tasks);
    }

    fn refused(&self, call: &Call, end: CallEnd) {
        if end == CallEnd::NotPermitted {
            let contact = call.info().contact;
            let _ = self.with(|s| store::set_they_allow_calls(s.db.connection(), contact, false));
            self.emit(Event::ContactsChanged);
        }
        self.end_call_as(call, end);
    }

    pub(super) async fn take_call(&self, stream: T::Stream, deliver: proto::Deliver) {
        let Some((contact, conversation, offer)) = self.open_offer(&deliver) else { return };
        let (Ok(call_id), Ok(secret)) =
            (<[u8; 16]>::try_from(offer.call_id.as_slice()), <[u8; 32]>::try_from(offer.key.as_slice()))
        else {
            return;
        };
        let Ok((mut sealer, opener)) = call::keys(&secret, &call_id, &offer.leg, false) else { return };
        let (reader, mut writer) = tokio::io::split(stream);
        if !super::consent::allowed(&contact) {
            say(&mut writer, &mut sealer, call_signal::Kind::End(CallEndReason::NotPermitted as i32)).await;
            return;
        }
        if self.inner.calls.busy() {
            say(&mut writer, &mut sealer, call_signal::Kind::End(CallEndReason::Busy as i32)).await;
            return;
        }
        let code = call::safety_code(&secret, &call_id);
        let Ok((call, audio)) = self.new_call(&contact, conversation, false, CallState::Incoming, code) else {
            return;
        };
        self.emit(Event::Call(call.info()));
        if !say(&mut writer, &mut sealer, call_signal::Kind::Ringing(Empty {})).await {
            self.end_call_as(&call, CallEnd::Missed);
            return;
        }
        let (to_coordinator, mut legs) = mpsc::channel::<Leg<T::Stream>>(64);
        let _listener = Tasks(vec![tokio::spawn(listen(0, reader, opener, to_coordinator))]);
        let mut control = call.control.subscribe();
        let answer_now = self
            .inner
            .calls
            .answer_next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some_and(|until| tokio::time::Instant::now() < until);
        if answer_now {
            call.control.send_replace(Control::Answer);
        }
        let mut stop = self.stopped();
        let ring = tokio::time::sleep(RING_TIMEOUT.saturating_add(Duration::from_secs(10)));
        tokio::pin!(ring);
        loop {
            tokio::select! {
                changed = control.changed() => {
                    let wanted = if changed.is_err() { Control::End } else { *control.borrow() };
                    match wanted {
                        Control::Answer => {
                            if say(&mut writer, &mut sealer, call_signal::Kind::Accept(Empty {})).await {
                                self.talk(&call, audio, 0, writer, sealer, legs).await;
                            } else {
                                self.end_call_as(&call, CallEnd::Lost);
                            }
                            return;
                        }
                        Control::End => {
                            say(&mut writer, &mut sealer, call_signal::Kind::End(CallEndReason::Declined as i32)).await;
                            self.end_call_as(&call, CallEnd::Declined);
                            return;
                        }
                        Control::Nothing => {}
                    }
                }
                leg = legs.recv() => match leg {
                    Some(Leg::Said(_, said)) => {
                        if let Some(call_signal::Kind::End(reason)) = said.kind {
                            let end = match CallEndReason::try_from(reason).unwrap_or(CallEndReason::Unknown) {
                                CallEndReason::AnsweredElsewhere => CallEnd::AnsweredElsewhere,
                                _ => CallEnd::Missed,
                            };
                            self.end_call_as(&call, end);
                            return;
                        }
                    }
                    Some(Leg::Gone(_)) | None => {
                        self.end_call_as(&call, CallEnd::Missed);
                        return;
                    }
                    Some(Leg::Open(..)) => {}
                },
                () = &mut ring => {
                    self.end_call_as(&call, CallEnd::Missed);
                    return;
                }
                _ = stop.changed() => {
                    self.end_call_as(&call, CallEnd::Missed);
                    return;
                }
            }
        }
    }

    fn open_offer(&self, deliver: &proto::Deliver) -> Option<(Contact, Id, proto::CallOffer)> {
        let sender = OnionAddress::from_public_key_bytes(&deliver.sender).ok()?;
        if sender == self.inner.address {
            return None;
        }
        let sealed = super::Sealed {
            kind: if deliver.handshake { SealedKind::Handshake } else { SealedKind::Message },
            bytes: deliver.ciphertext.clone(),
        };
        self.with(|s| {
            if !s.me.can_send() || s.me.is_own(&sender) {
                return None;
            }
            let contact = store::contact_for_sender(s.db.connection(), &sender).ok()??;
            if !contact.accepted || contact.blocked {
                return None;
            }
            let certificate = deliver.handshake.then_some(deliver.certificate.as_slice());
            let plain = Sessions::new(&s.db, &s.account).decrypt(&sender, &sealed, certificate).ok()?;
            let Some(content::Kind::CallOffer(offer)) = Content::decode(plain.as_slice()).ok()?.kind else {
                return None;
            };
            let now = u64::try_from(now_millis()).unwrap_or(0);
            if now.abs_diff(offer.sent_at) > OFFER_MAX_AGE_MS {
                return None;
            }
            let conversation = store::conversation_of(s.db.connection(), contact.id).ok()?;
            Some((contact, conversation, offer))
        })
    }

    async fn talk(
        &self,
        call: &Call,
        mut audio: mpsc::Receiver<CallAudio>,
        index: usize,
        mut writer: WriteHalf<T::Stream>,
        mut sealer: Sealer,
        mut legs: mpsc::Receiver<Leg<T::Stream>>,
    ) {
        self.set_state(call, CallState::Connected);
        let mut control = call.control.subscribe();
        let mut stop = self.stopped();
        let mut ping = tokio::time::interval(PING_EVERY);
        let mut check = tokio::time::interval(QUALITY_CHECK_EVERY);
        let mut heard_at = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = check.tick() => {
                    let quiet = heard_at.elapsed();
                    let quality = if quiet >= STALLED_AFTER {
                        CallQuality::Stalled
                    } else if quiet >= SLOW_AFTER {
                        CallQuality::Slow
                    } else {
                        CallQuality::Good
                    };
                    self.set_quality(call, quality);
                }
                packet = audio.recv() => {
                    let Some(packet) = packet else { break };
                    if !say(&mut writer, &mut sealer, call_signal::Kind::Audio(packet)).await {
                        self.end_call_as(call, CallEnd::Lost);
                        return;
                    }
                }
                leg = legs.recv() => match leg {
                    Some(Leg::Said(from, said)) if from == index => match said.kind {
                        Some(call_signal::Kind::Audio(heard)) => {
                            heard_at = tokio::time::Instant::now();
                            call.sound.lock().unwrap_or_else(PoisonError::into_inner).receive(heard);
                        }
                        Some(call_signal::Kind::End(_)) => {
                            self.end_call_as(call, CallEnd::RemoteHungUp);
                            return;
                        }
                        _ => {}
                    },
                    Some(Leg::Gone(from)) if from == index => {
                        self.end_call_as(call, CallEnd::Lost);
                        return;
                    }
                    None => {
                        self.end_call_as(call, CallEnd::Lost);
                        return;
                    }
                    Some(_) => {}
                },
                _ = ping.tick() => {
                    if !say(&mut writer, &mut sealer, call_signal::Kind::Ping(Empty {})).await {
                        self.end_call_as(call, CallEnd::Lost);
                        return;
                    }
                }
                changed = control.changed() => {
                    if changed.is_err() || *control.borrow() == Control::End {
                        say(&mut writer, &mut sealer, call_signal::Kind::End(CallEndReason::HungUp as i32)).await;
                        self.end_call_as(call, CallEnd::HungUp);
                        return;
                    }
                }
                _ = stop.changed() => break,
            }
        }
        self.end_call_as(call, CallEnd::Lost);
    }
}
