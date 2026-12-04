//! Recording voice messages, straight into memory.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gst::prelude::*;
use niix_app::core::voice::{self, VoiceRecorder};
use niix_app::i18n::{tr, trf};

/// A voice message being recorded: from the default microphone, warped so its background
/// is harder to use to locate it, and encoded to Opus in Ogg, kept in memory only. The warping and
/// encoding are NiiX's own, the same on every device (see `niix_app::core::voice`). Dropping it
/// stops the microphone and forgets what was recorded.
pub struct Recorder {
    pipeline: gst::Pipeline,
    recording: Arc<Mutex<Option<VoiceRecorder>>>,
    started: Instant,
}

impl Recorder {
    /// Starts recording.
    pub fn start() -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let recorder = VoiceRecorder::new(voice::SAMPLE_RATE)
            .map_err(|e| trf("Recording isn't available: {problem}", &[("problem", &e.to_string())]))?;
        let description = format!(
            "autoaudiosrc ! audioconvert ! audioresample \
             ! audio/x-raw,format=S16LE,layout=interleaved,channels=1,rate={} \
             ! appsink name=sink sync=false",
            voice::SAMPLE_RATE
        );
        let pipeline = gst::parse::launch(&description)
            .map_err(|e| trf("Recording isn't available: {problem}", &[("problem", &e.to_string())]))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| tr("Recording isn't available."))?;
        let sink = pipeline
            .by_name("sink")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .ok_or_else(|| tr("Recording isn't available."))?;
        let recording = Arc::new(Mutex::new(Some(recorder)));
        let into = Arc::clone(&recording);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let samples: Vec<i16> = map
                        .as_slice()
                        .chunks_exact(2)
                        .map(|b| <[u8; 2]>::try_from(b).map_or(0, i16::from_le_bytes))
                        .collect();
                    let mut recording = into.lock().unwrap_or_else(PoisonError::into_inner);
                    let more = recording.as_mut().is_some_and(|r| r.push(&samples).unwrap_or(false));
                    // The longest a voice message may be: the microphone stops there.
                    if more { Ok(gst::FlowSuccess::Ok) } else { Err(gst::FlowError::Eos) }
                })
                .build(),
        );
        pipeline.set_state(gst::State::Playing).map_err(|_| tr("The microphone couldn't be opened."))?;
        Ok(Self { pipeline, recording, started: Instant::now() })
    }

    /// How long it has been recording.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// A problem that stopped the recording, if one has.
    pub fn failed(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        let message = bus.pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(error) => {
                Some(trf("Recording stopped: {problem}", &[("problem", &error.error().to_string())]))
            }
            _ => None,
        }
    }

    /// Stops and returns the recording with its length in milliseconds.
    pub fn finish(self) -> Result<(Vec<u8>, u32), String> {
        self.pipeline.send_event(gst::event::Eos::new());
        if let Some(bus) = self.pipeline.bus()
            && let Some(message) = bus
                .timed_pop_filtered(gst::ClockTime::from_seconds(3), &[gst::MessageType::Eos, gst::MessageType::Error])
            && let gst::MessageView::Error(error) = message.view()
        {
            return Err(trf("Recording failed: {problem}", &[("problem", &error.error().to_string())]));
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        let recorder = self.recording.lock().unwrap_or_else(PoisonError::into_inner).take();
        let nothing = || tr("Nothing was recorded. Check that a microphone is connected.");
        let clip = recorder.ok_or_else(nothing)?.finish().map_err(|e| match e {
            voice::VoiceError::Empty => nothing(),
            other => trf("Recording failed: {problem}", &[("problem", &other.to_string())]),
        })?;
        Ok((clip.ogg, clip.duration_ms))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        self.recording.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

/// A voice message being played, from memory. Only Ogg Opus is decoded: what arrives from
/// others goes through as few parsers as possible. Dropping it stops it.
pub struct Player {
    pipeline: gst::Pipeline,
}

impl Player {
    /// Gets a recording ready to play.
    pub fn new(audio: Vec<u8>) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let pipeline = gst::parse::launch(
            "giostreamsrc name=src ! oggdemux ! opusdec ! audioconvert ! audioresample ! autoaudiosink",
        )
        .map_err(|e| trf("Playing isn't available: {problem}", &[("problem", &e.to_string())]))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| tr("Playing isn't available."))?;
        let source = pipeline.by_name("src").ok_or_else(|| "Playing isn't available.".to_owned())?;
        let stream = gtk::gio::MemoryInputStream::from_bytes(&gtk::glib::Bytes::from_owned(audio));
        source.set_property("stream", &stream);
        pipeline.set_state(gst::State::Paused).map_err(|_| tr("This voice message can't be played."))?;
        Ok(Self { pipeline })
    }

    /// Plays from where it is.
    pub fn play(&self) -> bool {
        self.pipeline.set_state(gst::State::Playing).is_ok()
    }

    /// Pauses where it is.
    pub fn pause(&self) {
        let _ = self.pipeline.set_state(gst::State::Paused);
    }

    /// True while playing.
    pub fn is_playing(&self) -> bool {
        self.pipeline.current_state() == gst::State::Playing || self.pipeline.pending_state() == gst::State::Playing
    }

    /// How far it has played, in milliseconds.
    pub fn position_ms(&self) -> u64 {
        self.pipeline.query_position::<gst::ClockTime>().map_or(0, gst::ClockTime::mseconds)
    }

    /// True once it has played to the end, or failed; it is then back at the start, paused.
    pub fn ended(&self) -> bool {
        let Some(bus) = self.pipeline.bus() else { return true };
        let Some(_) = bus.pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error]) else { return false };
        let _ = self.pipeline.set_state(gst::State::Paused);
        let _ = self.pipeline.seek_simple(gst::SeekFlags::FLUSH, gst::ClockTime::ZERO);
        true
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// A length as minutes and seconds.
pub fn clock(millis: u64) -> String {
    let secs = millis / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// A second of tone as Ogg Opus, made by the same plugins the app uses.
    fn tone() -> Option<Vec<u8>> {
        gst::init().ok()?;
        let pipeline = gst::parse::launch(
            "audiotestsrc num-buffers=50 samplesperbuffer=960 ! audio/x-raw,rate=48000,channels=1 \
             ! opusenc ! oggmux ! appsink name=sink sync=false",
        )
        .ok()?
        .downcast::<gst::Pipeline>()
        .ok()?;
        let sink = pipeline.by_name("sink")?.downcast::<gst_app::AppSink>().ok()?;
        pipeline.set_state(gst::State::Playing).ok()?;
        let mut out = Vec::new();
        while let Ok(sample) = sink.pull_sample() {
            out.extend_from_slice(sample.buffer()?.map_readable().ok()?.as_slice());
        }
        let _ = pipeline.set_state(gst::State::Null);
        Some(out)
    }

    #[test]
    fn a_recording_plays_to_the_end_and_rewinds() {
        let Some(audio) = tone() else {
            eprintln!("GStreamer's Opus and Ogg plugins aren't installed here; skipped");
            return;
        };
        assert!(!audio.is_empty());
        let player = Player::new(audio).unwrap();
        assert!(player.play());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !player.ended() {
            assert!(Instant::now() < deadline, "never ended");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!player.is_playing());
    }

    #[test]
    fn what_isnt_ogg_opus_doesnt_play() {
        if tone().is_none() {
            return;
        }
        let player = Player::new(b"<html>not audio</html>".to_vec());
        // Either refused at once, or it fails on the bus and counts as ended.
        if let Ok(player) = player {
            let _ = player.play();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !player.ended() {
                assert!(Instant::now() < deadline, "never failed");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    #[test]
    fn clock_reads_as_minutes_and_seconds() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(61_999), "1:01");
        assert_eq!(clock(900_000), "15:00");
    }
}
