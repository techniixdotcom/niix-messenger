//! Making voice messages: sound from the microphone, warped against being located by its
//! background (see [`crate::warp`]), encoded to Opus and put in an Ogg file, all in memory.
//!
//! Every NiiX makes its voice messages here, so they are warped the same way on every device
//! and come out in the one format every NiiX plays.

use opus::{Application, Bitrate, Channels, Encoder};

use crate::engine::MAX_VOICE_MS;
use crate::random;
use crate::warp::{self, Warper};

/// Samples a second, as encoded.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
const FRAME: usize = 960;
/// Opus at this many bits a second: clear speech, about 180 KB a minute.
const BITRATE: i32 = 24_000;
/// More than an Opus frame at [`BITRATE`] ever takes.
const MAX_PACKET: usize = 1_500;
/// Packets put in one Ogg page: about a second's worth.
const PACKETS_PER_PAGE: usize = 50;

/// What can go wrong making a voice message.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    /// The operating system couldn't supply randomness.
    #[error(transparent)]
    Random(#[from] random::RandomError),
    /// The codec refused.
    #[error("sound: {0}")]
    Codec(#[from] opus::Error),
    /// Nothing was recorded.
    #[error("nothing was recorded")]
    Empty,
}

/// A finished voice message.
#[derive(Debug, Clone)]
pub struct VoiceClip {
    /// Ogg Opus, ready to send as `audio/ogg`.
    pub ogg: Vec<u8>,
    /// How long it plays, in milliseconds.
    pub duration_ms: u32,
}

/// A voice message being recorded. Give it mono 16-bit sound as it arrives, at the rate it was
/// created with; it keeps only the encoded result. Dropping it forgets everything.
pub struct VoiceRecorder {
    warper: Warper,
    encoder: Encoder,
    frame: Vec<i16>,
    ogg: Ogg,
    /// Packets not yet put in a page.
    packets: Vec<Vec<u8>>,
    /// Samples of real sound encoded so far, warped.
    sound: u64,
    /// Samples encoded in all, padding included.
    encoded: u64,
    pre_skip: u16,
    full: bool,
    heard: bool,
}

impl VoiceRecorder {
    /// Ready to record sound arriving at `input_rate` samples a second.
    pub fn new(input_rate: u32) -> Result<Self, VoiceError> {
        let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE))?;
        let pre_skip = u16::try_from(encoder.get_lookahead()?.max(0)).unwrap_or(312);
        let serial = u32::from_le_bytes(random::array::<4>()?);
        let mut ogg = Ogg::new(serial);
        ogg.page(&[opus_head(pre_skip)], 0, FLAG_FIRST);
        ogg.page(&[opus_tags()], 0, 0);
        Ok(Self {
            warper: Warper::new(warp::RECORDING, input_rate, SAMPLE_RATE)?,
            encoder,
            frame: Vec::with_capacity(FRAME),
            ogg,
            packets: Vec::new(),
            sound: 0,
            encoded: 0,
            pre_skip,
            full: false,
            heard: false,
        })
    }

    /// Adds sound. Returns false once the message has reached the longest a voice message may
    /// be: anything more is ignored, and it should be finished.
    pub fn push(&mut self, samples: &[i16]) -> Result<bool, VoiceError> {
        if self.full {
            return Ok(false);
        }
        self.heard |= !samples.is_empty();
        let warped = self.warper.process(samples);
        self.take(&warped)?;
        Ok(!self.full)
    }

    /// The length recorded so far, in milliseconds.
    pub fn duration_ms(&self) -> u32 {
        u32::try_from(self.sound.saturating_mul(1000).checked_div(u64::from(SAMPLE_RATE)).unwrap_or(0))
            .unwrap_or(u32::MAX)
    }

    fn take(&mut self, mut samples: &[i16]) -> Result<(), VoiceError> {
        let limit = u64::from(MAX_VOICE_MS).saturating_mul(u64::from(SAMPLE_RATE)) / 1000;
        while !samples.is_empty() && !self.full {
            let room = usize::try_from(limit.saturating_sub(self.sound)).unwrap_or(usize::MAX);
            let wanted = FRAME.saturating_sub(self.frame.len()).min(room);
            let (now, later) = samples.split_at(wanted.min(samples.len()));
            self.frame.extend_from_slice(now);
            self.sound = self.sound.saturating_add(now.len() as u64);
            samples = later;
            if self.sound >= limit {
                self.full = true;
            }
            if self.frame.len() == FRAME {
                self.encode_frame()?;
            }
        }
        Ok(())
    }

    fn encode_frame(&mut self) -> Result<(), VoiceError> {
        self.frame.resize(FRAME, 0);
        let mut packet = vec![0u8; MAX_PACKET];
        let length = self.encoder.encode(&self.frame, &mut packet)?;
        packet.truncate(length);
        self.frame.clear();
        self.encoded = self.encoded.saturating_add(FRAME as u64);
        self.packets.push(packet);
        if self.packets.len() >= PACKETS_PER_PAGE {
            let packets = std::mem::take(&mut self.packets);
            self.ogg.page(&packets, self.encoded, 0);
        }
        Ok(())
    }

    /// Ends the recording and returns the voice message.
    pub fn finish(mut self) -> Result<VoiceClip, VoiceError> {
        if !self.heard {
            return Err(VoiceError::Empty);
        }
        let rest = self.warper.finish();
        self.take(&rest)?;
        if !self.frame.is_empty() {
            self.encode_frame()?;
        }
        // The encoder holds back a little sound; silence pushes the last of the real sound out.
        let wanted = self.sound.saturating_add(u64::from(self.pre_skip));
        while self.encoded < wanted {
            self.frame.clear();
            self.encode_frame()?;
        }
        let packets = std::mem::take(&mut self.packets);
        // The last page says where the sound ends, so the padding isn't played.
        self.ogg.page(&packets, wanted, FLAG_LAST);
        Ok(VoiceClip { ogg: std::mem::take(&mut self.ogg.bytes), duration_ms: self.duration_ms().max(1) })
    }
}

impl Drop for VoiceRecorder {
    fn drop(&mut self) {
        self.ogg.bytes.fill(0);
        for packet in &mut self.packets {
            packet.fill(0);
        }
        self.frame.fill(0);
    }
}

const FLAG_FIRST: u8 = 0x02;
const FLAG_LAST: u8 = 0x04;

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(1);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

/// Names no encoder version, no device and no date: only what every NiiX writes.
fn opus_tags() -> Vec<u8> {
    let vendor = b"NiiX";
    let mut tags = Vec::with_capacity(20);
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&u32::try_from(vendor.len()).unwrap_or(0).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

/// Writes Ogg pages, one logical stream.
struct Ogg {
    serial: u32,
    sequence: u32,
    bytes: Vec<u8>,
}

impl Ogg {
    fn new(serial: u32) -> Self {
        Self { serial, sequence: 0, bytes: Vec::new() }
    }

    /// Writes `packets` as pages ending at `granule`. A page holds at most 255 segments, so
    /// more packets than fit go on further pages, the last of which carries `granule`.
    fn page(&mut self, packets: &[Vec<u8>], granule: u64, flags: u8) {
        let mut start = 0usize;
        loop {
            let mut segments = 0usize;
            let mut end = start;
            while let Some(packet) = packets.get(end) {
                let needed = (packet.len() / 255).saturating_add(1);
                if segments.saturating_add(needed) > 255 {
                    break;
                }
                segments = segments.saturating_add(needed);
                end = end.saturating_add(1);
            }
            let last = end >= packets.len();
            // A packet too big for one page never happens at these sizes; it would be cut.
            let chunk = packets.get(start..end.max(start)).unwrap_or_default();
            let page_flags = if last { flags } else { flags & FLAG_FIRST };
            let page_granule = if last { granule } else { u64::MAX };
            self.write_page(chunk, page_granule, page_flags);
            if last || end == start {
                break;
            }
            start = end;
        }
    }

    fn write_page(&mut self, packets: &[Vec<u8>], granule: u64, flags: u8) {
        let mut lacing = Vec::new();
        for packet in packets {
            let mut left = packet.len();
            while left >= 255 {
                lacing.push(255u8);
                left = left.saturating_sub(255);
            }
            lacing.push(u8::try_from(left).unwrap_or(0));
        }
        let mut page = Vec::new();
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0u8; 4]);
        page.push(u8::try_from(lacing.len()).unwrap_or(255));
        page.extend_from_slice(&lacing);
        for packet in packets {
            page.extend_from_slice(packet);
        }
        let checksum = crc32(&page);
        if let Some(field) = page.get_mut(22..26) {
            field.copy_from_slice(&checksum.to_le_bytes());
        }
        self.bytes.extend_from_slice(&page);
        page.fill(0);
        self.sequence = self.sequence.wrapping_add(1);
    }
}

/// Ogg's checksum: CRC-32 with polynomial 0x04C11DB7, not reflected, starting at zero.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss
    )]

    use super::*;

    struct Page {
        flags: u8,
        granule: u64,
        sequence: u32,
        packets: Vec<Vec<u8>>,
        complete: bool,
    }

    /// Reads pages back, checking every checksum.
    fn pages(mut data: &[u8]) -> Vec<Page> {
        let mut out = Vec::new();
        while !data.is_empty() {
            assert_eq!(&data[..4], b"OggS");
            let count = usize::from(data[26]);
            let lacing = &data[27..27 + count];
            let body: usize = lacing.iter().map(|&l| usize::from(l)).sum();
            let length = 27 + count + body;
            let mut copy = data[..length].to_vec();
            copy[22..26].fill(0);
            assert_eq!(crc32(&copy), u32::from_le_bytes(data[22..26].try_into().unwrap()), "checksum");
            let mut packets = Vec::new();
            let mut current = Vec::new();
            let mut at = 27 + count;
            for &l in lacing {
                current.extend_from_slice(&data[at..at + usize::from(l)]);
                at += usize::from(l);
                if l < 255 {
                    packets.push(std::mem::take(&mut current));
                }
            }
            out.push(Page {
                flags: data[5],
                granule: u64::from_le_bytes(data[6..14].try_into().unwrap()),
                sequence: u32::from_le_bytes(data[18..22].try_into().unwrap()),
                packets,
                complete: current.is_empty(),
            });
            data = &data[length..];
        }
        out
    }

    #[test]
    fn checksum_matches_the_ogg_reference() {
        // The checksum of "123456789" under Ogg's CRC parameters.
        assert_eq!(crc32(b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn records_a_playable_ogg_opus_file() {
        let mut recorder = VoiceRecorder::new(48_000).unwrap();
        // Syllables: a quarter second of voice, then a short gap, as in speech.
        let tone: Vec<i16> = (0..48_000 * 3)
            .map(|n| {
                let voiced = n % 12_000 < 8_000;
                let wave = (n as f64 * 2.0 * std::f64::consts::PI * 300.0 / 48_000.0).sin() * 9000.0;
                if voiced { wave as i16 } else { 0 }
            })
            .collect();
        for chunk in tone.chunks(1234) {
            assert!(recorder.push(chunk).unwrap());
        }
        let clip = recorder.finish().unwrap();
        // About three seconds, give or take the warping's drift.
        assert!((2_800..=3_200).contains(&clip.duration_ms), "{}", clip.duration_ms);

        let pages = pages(&clip.ogg);
        assert_eq!(pages[0].flags, FLAG_FIRST);
        assert_eq!(&pages[0].packets[0][..8], b"OpusHead");
        assert_eq!(&pages[1].packets[0][..8], b"OpusTags");
        assert!(!pages[1].packets[0].windows(6).any(|w| w == b"libopu"), "no encoder version");
        assert_eq!(pages.last().unwrap().flags, FLAG_LAST);
        for (i, page) in pages.iter().enumerate() {
            assert_eq!(page.sequence, i as u32);
            assert!(page.complete);
        }

        let pre_skip = u64::from(u16::from_le_bytes(pages[0].packets[0][10..12].try_into().unwrap()));
        let mut decoder = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut decoded = Vec::new();
        for page in &pages[2..] {
            for packet in &page.packets {
                let mut out = vec![0i16; 5760];
                let n = decoder.decode(packet, &mut out, false).unwrap();
                decoded.extend_from_slice(&out[..n]);
            }
        }
        let end = pages.last().unwrap().granule;
        assert!(end <= decoded.len() as u64);
        let playable = &decoded[pre_skip as usize..end as usize];
        assert_eq!(playable.len() as u64 * 1000 / 48_000, u64::from(clip.duration_ms));
        let loud = playable.iter().filter(|s| s.unsigned_abs() > 2000).count();
        assert!(loud > playable.len() / 3, "the tone came through");
    }

    #[test]
    fn stops_at_the_longest_a_voice_message_may_be() {
        let mut recorder = VoiceRecorder::new(8_000).unwrap();
        let second = vec![1000i16; 8_000];
        let mut seconds = 0u32;
        while recorder.push(&second).unwrap() {
            seconds += 1;
            assert!(seconds <= MAX_VOICE_MS / 1000 + 5);
        }
        assert!(!recorder.push(&second).unwrap());
        let clip = recorder.finish().unwrap();
        assert_eq!(clip.duration_ms, MAX_VOICE_MS);
    }

    #[test]
    fn nothing_recorded_is_an_error() {
        assert!(matches!(VoiceRecorder::new(48_000).unwrap().finish(), Err(VoiceError::Empty)));
    }
}
