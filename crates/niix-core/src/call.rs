use std::collections::VecDeque;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use opus::{Application, Bitrate, Channels};
use prost::Message as _;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::proto::{CallAudio, CallSignal};
use crate::warp::{self, Warper};

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 960;
pub const FRAMES_PER_PACKET: usize = 2;
const BITRATE: i32 = 24_000;
const MAX_OPUS_FRAME: usize = 400;
const PREBUFFER: usize = 10;
const MAX_BUFFER: usize = 50;
const MAX_CONCEALED: u32 = 5;
pub const MAX_OUTGOING: usize = 25;

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("damaged call data")]
    Damaged,
    #[error("sound: {0}")]
    Codec(#[from] opus::Error),
    #[error(transparent)]
    Random(#[from] crate::random::RandomError),
}

pub const LEG_LEN: usize = 16;

fn derive(secret: &[u8; 32], call_id: &[u8; 16], label: &[u8], leg: &[u8]) -> Result<XChaCha20Poly1305, CallError> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(call_id), secret)
        .expand_multi_info(&[label, leg], key.as_mut())
        .map_err(|_| CallError::Damaged)?;
    XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(|_| CallError::Damaged)
}

pub fn safety_code(secret: &[u8; 32], call_id: &[u8; 16]) -> String {
    let mut code = [0u8; 8];
    if Hkdf::<Sha256>::new(Some(call_id), secret).expand(b"niix-call-safety-code-v1", &mut code).is_err() {
        return String::new();
    }
    let digits = u64::from_be_bytes(code).checked_rem(100_000_000).unwrap_or(0);
    format!("{:04} {:04}", digits.checked_div(10_000).unwrap_or(0), digits.checked_rem(10_000).unwrap_or(0))
}

fn nonce(counter: u64) -> XNonce {
    let mut nonce = [0u8; 24];
    if let Some(start) = nonce.get_mut(..8) {
        start.copy_from_slice(&counter.to_le_bytes());
    }
    XNonce::from(nonce)
}

const AAD: &[u8] = b"niix-call-v1";

pub struct Sealer {
    cipher: XChaCha20Poly1305,
    counter: u64,
}

// ---- Sealer ----
impl Sealer {
    pub fn seal(&mut self, signal: &CallSignal) -> Result<Vec<u8>, CallError> {
        let sealed = self
            .cipher
            .encrypt(&nonce(self.counter), Payload { msg: &signal.encode_to_vec(), aad: AAD })
            .map_err(|_| CallError::Damaged)?;
        self.counter = self.counter.checked_add(1).ok_or(CallError::Damaged)?;
        Ok(sealed)
    }
}

pub struct Opener {
    cipher: XChaCha20Poly1305,
    counter: u64,
}

// ---- Opener ----
impl Opener {
    pub fn open(&mut self, sealed: &[u8]) -> Result<CallSignal, CallError> {
        let plain = self
            .cipher
            .decrypt(&nonce(self.counter), Payload { msg: sealed, aad: AAD })
            .map_err(|_| CallError::Damaged)?;
        self.counter = self.counter.checked_add(1).ok_or(CallError::Damaged)?;
        CallSignal::decode(plain.as_slice()).map_err(|_| CallError::Damaged)
    }
}

pub fn keys(secret: &[u8; 32], call_id: &[u8; 16], leg: &[u8], caller: bool) -> Result<(Sealer, Opener), CallError> {
    if !(leg.is_empty() || leg.len() == LEG_LEN) {
        return Err(CallError::Damaged);
    }
    let from_caller = derive(secret, call_id, b"niix call v1: caller to callee", leg)?;
    let from_callee = derive(secret, call_id, b"niix call v1: callee to caller", leg)?;
    let (send, receive) = if caller { (from_caller, from_callee) } else { (from_callee, from_caller) };
    Ok((Sealer { cipher: send, counter: 0 }, Opener { cipher: receive, counter: 0 }))
}

pub struct Sound {
    warper: Warper,
    encoder: opus::Encoder,
    decoder: opus::Decoder,
    captured: Vec<i16>,
    pending: Vec<Vec<u8>>,
    next_seq: u32,
    muted: bool,
    arrived: VecDeque<Vec<u8>>,
    playing: bool,
    decoded: VecDeque<i16>,
    concealed: u32,
}

// ---- Sound ----
impl Sound {
    pub fn new() -> Result<Self, CallError> {
        let mut encoder = opus::Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE))?;
        encoder.set_vbr(false)?;
        encoder.set_dtx(false)?;
        encoder.set_complexity(8)?;
        let decoder = opus::Decoder::new(SAMPLE_RATE, Channels::Mono)?;
        Ok(Self {
            warper: Warper::new(warp::LIVE, SAMPLE_RATE, SAMPLE_RATE)?,
            encoder,
            decoder,
            captured: Vec::with_capacity(FRAME_SAMPLES * 2),
            pending: Vec::with_capacity(FRAMES_PER_PACKET),
            next_seq: 0,
            muted: false,
            arrived: VecDeque::with_capacity(MAX_BUFFER),
            playing: false,
            decoded: VecDeque::with_capacity(FRAME_SAMPLES * 2),
            concealed: 0,
        })
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn capture(&mut self, samples: &[i16]) -> Result<Vec<CallAudio>, CallError> {
        let mut ready = Vec::new();
        let warped = self.warper.process(samples);
        let mut rest = warped.as_slice();
        while !rest.is_empty() {
            let wanted = FRAME_SAMPLES.saturating_sub(self.captured.len());
            let (now, later) = rest.split_at(wanted.min(rest.len()));
            self.captured.extend_from_slice(now);
            rest = later;
            if self.captured.len() < FRAME_SAMPLES {
                break;
            }
            if self.muted {
                self.captured.fill(0);
            }
            let mut frame = vec![0u8; MAX_OPUS_FRAME];
            let len = self.encoder.encode(&self.captured, &mut frame)?;
            frame.truncate(len);
            self.captured.clear();
            self.pending.push(frame);
            if self.pending.len() == FRAMES_PER_PACKET {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(u32::try_from(FRAMES_PER_PACKET).unwrap_or(2));
                ready.push(CallAudio { seq, frames: std::mem::take(&mut self.pending) });
            }
        }
        Ok(ready)
    }

    pub fn receive(&mut self, audio: CallAudio) {
        for frame in audio.frames.into_iter().take(FRAMES_PER_PACKET * 4) {
            if frame.len() <= MAX_OPUS_FRAME {
                self.arrived.push_back(frame);
            }
        }
        if self.arrived.len() > MAX_BUFFER {
            let drop = self.arrived.len().saturating_sub(PREBUFFER);
            self.arrived.drain(..drop);
        }
    }

    pub fn play(&mut self, out: &mut [i16]) {
        while self.decoded.len() < out.len() {
            let mut frame = [0i16; FRAME_SAMPLES];
            if !self.playing && self.arrived.len() >= PREBUFFER {
                self.playing = true;
            }
            if self.playing {
                match self.arrived.pop_front() {
                    Some(packet) => {
                        if self.decoder.decode(&packet, &mut frame, false).is_err() {
                            frame.fill(0);
                        }
                        self.concealed = 0;
                    }
                    None => {
                        if self.concealed < MAX_CONCEALED {
                            if self.decoder.decode(&[], &mut frame, false).is_err() {
                                frame.fill(0);
                            }
                            self.concealed = self.concealed.saturating_add(1);
                        } else {
                            self.playing = false;
                        }
                    }
                }
            }
            self.decoded.extend(frame);
        }
        let wanted = out.len();
        for (slot, sample) in out.iter_mut().zip(self.decoded.drain(..wanted)) {
            *slot = sample;
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;
    use crate::proto::{Empty, call_signal};

    #[test]
    fn each_side_reads_the_other_and_nothing_can_be_replayed_or_forged() {
        let secret = [7u8; 32];
        let id = [1u8; 16];
        let (mut caller_out, mut caller_in) = keys(&secret, &id, &[], true).unwrap();
        let (mut callee_out, mut callee_in) = keys(&secret, &id, &[], false).unwrap();
        let ring = CallSignal { kind: Some(call_signal::Kind::Ringing(Empty {})) };
        let accept = CallSignal { kind: Some(call_signal::Kind::Accept(Empty {})) };

        let first = callee_out.seal(&ring).unwrap();
        let second = callee_out.seal(&accept).unwrap();
        assert_ne!(first, second);
        assert_eq!(caller_in.open(&first).unwrap(), ring);
        assert!(caller_in.open(&first).is_err(), "a replay fails");
        assert_eq!(caller_in.open(&second).unwrap(), accept);

        let hello = caller_out.seal(&ring).unwrap();
        let (_, mut wrong_way) = keys(&secret, &id, &[], false).unwrap();
        assert!(wrong_way.open(&first).is_err());
        let mut forged = hello.clone();
        forged[0] ^= 1;
        assert!(callee_in.open(&forged).is_err());
        let (_, mut other) = keys(&[8u8; 32], &id, &[], false).unwrap();
        assert!(other.open(&hello).is_err());
    }

    #[test]
    fn each_leg_of_a_call_has_its_own_keys() {
        let secret = [7u8; 32];
        let id = [1u8; 16];
        let ring = CallSignal { kind: Some(call_signal::Kind::Ringing(Empty {})) };
        let (mut first, _) = keys(&secret, &id, &[1u8; LEG_LEN], true).unwrap();
        let (mut second, _) = keys(&secret, &id, &[2u8; LEG_LEN], true).unwrap();
        let sealed = first.seal(&ring).unwrap();
        assert_ne!(sealed, second.seal(&ring).unwrap());
        let (_, mut right) = keys(&secret, &id, &[1u8; LEG_LEN], false).unwrap();
        let (_, mut wrong) = keys(&secret, &id, &[2u8; LEG_LEN], false).unwrap();
        assert!(wrong.open(&sealed).is_err());
        assert_eq!(right.open(&sealed).unwrap(), ring);
        assert!(keys(&secret, &id, &[1u8; 5], true).is_err());
    }

    fn tone(len: usize, start: usize) -> Vec<i16> {
        (start..start + len)
            .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 8000.0) as i16)
            .collect()
    }

    #[test]
    fn sound_goes_through_at_a_constant_size_and_plays_after_a_short_buffer() {
        let mut caller = Sound::new().unwrap();
        let mut callee = Sound::new().unwrap();
        let mut packets = Vec::new();
        let mut at = 0;
        for piece in [100, 2000, 37, 5000, 3000, 9763] {
            packets.extend(caller.capture(&tone(piece, at)).unwrap());
            at += piece;
        }
        assert_eq!(packets.len(), at / (FRAME_SAMPLES * FRAMES_PER_PACKET));
        let sizes: Vec<usize> = packets.iter().flat_map(|p| p.frames.iter().map(Vec::len)).collect();
        assert!(sizes.windows(2).all(|w| w[0] == w[1]), "constant bitrate: every frame the same size");
        assert!(packets.windows(2).all(|w| w[1].seq == w[0].seq + 2));

        let mut out = vec![1i16; FRAME_SAMPLES];
        callee.play(&mut out);
        assert!(out.iter().all(|s| *s == 0), "silence before anything arrives");
        for packet in packets {
            callee.receive(packet);
        }
        let mut heard = vec![0i16; FRAME_SAMPLES * 8];
        callee.play(&mut heard);
        let loud = heard.iter().map(|s| i64::from(*s).abs()).max().unwrap();
        assert!(loud > 2000, "the tone comes through: {loud}");

        caller.set_muted(true);
        let quiet = caller.capture(&tone(FRAME_SAMPLES * 2, 0)).unwrap();
        assert_eq!(quiet.len(), 1);
        assert_eq!(quiet[0].frames[0].len(), sizes[0]);
    }

    #[test]
    fn a_backlog_is_skipped_and_a_dry_spell_is_smoothed_then_silent() {
        let mut caller = Sound::new().unwrap();
        let mut callee = Sound::new().unwrap();
        let packets = caller.capture(&tone(FRAME_SAMPLES * 200, 0)).unwrap();
        for packet in packets {
            callee.receive(packet);
        }
        assert!(callee.arrived.len() <= MAX_BUFFER);
        let mut out = vec![0i16; FRAME_SAMPLES * 60];
        callee.play(&mut out);
        assert!(!callee.playing, "ran dry, waits to fill up again");
        let tail = &out[out.len() - FRAME_SAMPLES..];
        assert!(tail.iter().all(|s| *s == 0));
    }
}
