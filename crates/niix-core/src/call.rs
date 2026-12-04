//! Voice calls: a call's own encryption, and its sound.
//!
//! A call starts with an offer sealed like a message, so only the callee can read it and only
//! the caller can have sent it. The offer carries a fresh secret; each direction of the call
//! gets its own key from it, and every signal and every packet of sound is encrypted on its
//! own, in order. Sound is Opus at a constant bitrate, sent in packets of the same size at the
//! same pace whether anyone is speaking or not, so the traffic says nothing about what is said.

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

/// Samples a second, in and out.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
pub const FRAME_SAMPLES: usize = 960;
/// Frames sent together: every 40 ms, one packet.
pub const FRAMES_PER_PACKET: usize = 2;
/// Opus at this many bits a second, constant: clear speech, little traffic.
const BITRATE: i32 = 24_000;
/// More than an Opus frame at [`BITRATE`] ever takes.
const MAX_OPUS_FRAME: usize = 400;
/// Frames held before playing starts, and again after running dry: Tor's delays vary.
const PREBUFFER: usize = 10;
/// More frames than this waiting means the sound has fallen behind: it skips ahead.
const MAX_BUFFER: usize = 50;
/// Missing frames made up by Opus before falling silent.
const MAX_CONCEALED: u32 = 5;
/// Frames waiting to go out before new ones are dropped: a stalled connection mustn't grow
/// memory, and old sound isn't worth sending.
pub const MAX_OUTGOING: usize = 25;

/// What can go wrong with a call's encryption or sound.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// A signal that doesn't decrypt or doesn't parse: the call can't go on.
    #[error("damaged call data")]
    Damaged,
    /// The codec refused.
    #[error("sound: {0}")]
    Codec(#[from] opus::Error),
    /// The operating system couldn't supply randomness.
    #[error(transparent)]
    Random(#[from] crate::random::RandomError),
}

fn derive(secret: &[u8; 32], call_id: &[u8; 16], label: &[u8]) -> Result<XChaCha20Poly1305, CallError> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(call_id), secret).expand(label, key.as_mut()).map_err(|_| CallError::Damaged)?;
    XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(|_| CallError::Damaged)
}

/// The eight digits both screens show during a call. They come from the call's key, so they
/// match only if nobody stands between the two devices.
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

/// Encrypts the signals going one way. Each gets the next number as its nonce, so none can be
/// replayed, dropped or reordered without the other side noticing.
pub struct Sealer {
    cipher: XChaCha20Poly1305,
    counter: u64,
}

impl Sealer {
    /// Encrypts the next signal.
    pub fn seal(&mut self, signal: &CallSignal) -> Result<Vec<u8>, CallError> {
        let sealed = self
            .cipher
            .encrypt(&nonce(self.counter), Payload { msg: &signal.encode_to_vec(), aad: AAD })
            .map_err(|_| CallError::Damaged)?;
        self.counter = self.counter.checked_add(1).ok_or(CallError::Damaged)?;
        Ok(sealed)
    }
}

/// Decrypts the signals coming the other way, in the order they were sent.
pub struct Opener {
    cipher: XChaCha20Poly1305,
    counter: u64,
}

impl Opener {
    /// Decrypts the next signal.
    pub fn open(&mut self, sealed: &[u8]) -> Result<CallSignal, CallError> {
        let plain = self
            .cipher
            .decrypt(&nonce(self.counter), Payload { msg: sealed, aad: AAD })
            .map_err(|_| CallError::Damaged)?;
        self.counter = self.counter.checked_add(1).ok_or(CallError::Damaged)?;
        CallSignal::decode(plain.as_slice()).map_err(|_| CallError::Damaged)
    }
}

/// The two keys of a call, for one side of it.
pub fn keys(secret: &[u8; 32], call_id: &[u8; 16], caller: bool) -> Result<(Sealer, Opener), CallError> {
    let from_caller = derive(secret, call_id, b"niix call v1: caller to callee")?;
    let from_callee = derive(secret, call_id, b"niix call v1: callee to caller")?;
    let (send, receive) = if caller { (from_caller, from_callee) } else { (from_callee, from_caller) };
    Ok((Sealer { cipher: send, counter: 0 }, Opener { cipher: receive, counter: 0 }))
}

/// A call's sound: what the microphone gives, encoded, and what arrives, decoded.
pub struct Sound {
    /// Bends the background of what is said, so it is harder to locate the call by: see
    /// [`crate::warp`]. It adds up to a fifth of a second of delay.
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

impl Sound {
    /// Ready for a call.
    pub fn new() -> Result<Self, CallError> {
        let mut encoder = opus::Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE))?;
        // Constant bitrate: with variable rates, packet sizes give words away even encrypted.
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

    /// Mutes or unmutes. Muted, silence is sent in place of sound: the traffic doesn't change.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// True while muted.
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Takes in sound from the microphone: 48 kHz, mono, any number of samples. Returns the
    /// packets now ready to send.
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

    /// Takes in a packet from the other side.
    pub fn receive(&mut self, audio: CallAudio) {
        for frame in audio.frames.into_iter().take(FRAMES_PER_PACKET * 4) {
            if frame.len() <= MAX_OPUS_FRAME {
                self.arrived.push_back(frame);
            }
        }
        if self.arrived.len() > MAX_BUFFER {
            // Fallen behind: what is old is let go, so the call stays close to live.
            let drop = self.arrived.len().saturating_sub(PREBUFFER);
            self.arrived.drain(..drop);
        }
    }

    /// Fills `out` with sound to play: 48 kHz, mono. Silence until enough has arrived to play
    /// smoothly; gaps are smoothed over briefly, then silent.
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
        let (mut caller_out, mut caller_in) = keys(&secret, &id, true).unwrap();
        let (mut callee_out, mut callee_in) = keys(&secret, &id, false).unwrap();
        let ring = CallSignal { kind: Some(call_signal::Kind::Ringing(Empty {})) };
        let accept = CallSignal { kind: Some(call_signal::Kind::Accept(Empty {})) };

        let first = callee_out.seal(&ring).unwrap();
        let second = callee_out.seal(&accept).unwrap();
        assert_ne!(first, second);
        assert_eq!(caller_in.open(&first).unwrap(), ring);
        assert!(caller_in.open(&first).is_err(), "a replay fails");
        assert_eq!(caller_in.open(&second).unwrap(), accept);

        let hello = caller_out.seal(&ring).unwrap();
        // The callee's own key doesn't open what it sent: each direction has its own.
        let (_, mut wrong_way) = keys(&secret, &id, false).unwrap();
        assert!(wrong_way.open(&first).is_err());
        let mut forged = hello.clone();
        forged[0] ^= 1;
        assert!(callee_in.open(&forged).is_err());
        // Another call's secret opens nothing.
        let (_, mut other) = keys(&[8u8; 32], &id, false).unwrap();
        assert!(other.open(&hello).is_err());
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
        // The microphone hands over odd-sized pieces.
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

        // Muted, the same amount still goes, but it is silence.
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
