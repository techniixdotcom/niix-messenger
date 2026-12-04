//! A call's sound on this computer: the microphone into the engine, the engine out to the
//! speakers, with echo cancelling when GStreamer has it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use gst::prelude::*;
use niix_app::NiixEngine;
use niix_app::core::call::{FRAME_SAMPLES, SAMPLE_RATE};
use niix_app::core::engine::CallId;
use niix_app::i18n::{tr, trf};

const RAW: &str = "audio/x-raw,format=S16LE,layout=interleaved,channels=1";
/// The name the echo canceller finds its reference signal by.
const PROBE: &str = "niixechoprobe";

/// True if GStreamer's echo canceller is installed: then the other side doesn't hear itself
/// back through these speakers.
fn echo_cancelling() -> bool {
    gst::ElementFactory::find("webrtcdsp").is_some() && gst::ElementFactory::find("webrtcechoprobe").is_some()
}

/// The microphone's pipeline and the speakers', with or without echo cancelling.
fn descriptions(cancel: bool) -> (String, String) {
    let (dsp, probe) = if cancel {
        (format!("webrtcdsp probe={PROBE} ! audioconvert ! "), format!("webrtcechoprobe name={PROBE} ! "))
    } else {
        (String::new(), String::new())
    };
    let capture = format!(
        "autoaudiosrc ! audioconvert ! audioresample ! audio/x-raw,rate={SAMPLE_RATE},channels=1 ! {dsp}\
         audioconvert ! {RAW},rate={SAMPLE_RATE} ! appsink name=sink sync=false max-buffers=8 drop=true"
    );
    let playback = format!(
        "appsrc name=src format=time block=true max-bytes={max} caps={RAW},rate={SAMPLE_RATE} \
         ! audioconvert ! audioresample ! {probe}autoaudiosink",
        max = FRAME_SAMPLES * 2 * 4
    );
    (capture, playback)
}

/// Sound flowing for one call. Dropping it stops the microphone and the speakers.
pub struct LiveAudio {
    capture: gst::Pipeline,
    playback: gst::Pipeline,
    running: Arc<AtomicBool>,
    feeder: Option<JoinHandle<()>>,
}

impl LiveAudio {
    /// Starts the microphone and the speakers for a call.
    pub fn start(engine: &NiixEngine, call: CallId) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let (capture, playback) = descriptions(echo_cancelling());
        let capture = gst::parse::launch(&capture)
            .map_err(|e| trf("The microphone isn't available: {problem}", &[("problem", &e.to_string())]))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| tr("The microphone isn't available."))?;
        // The probe must exist before the canceller looks for it, so playing is built first.
        let playback = gst::parse::launch(&playback)
            .map_err(|e| trf("The speakers aren't available: {problem}", &[("problem", &e.to_string())]))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| tr("The speakers aren't available."))?;

        let sink = capture
            .by_name("sink")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .ok_or_else(|| tr("The microphone isn't available."))?;
        let speaking = engine.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let samples: Vec<i16> = map
                        .as_slice()
                        .chunks_exact(2)
                        .map(|b| i16::from_le_bytes(b.try_into().unwrap_or([0, 0])))
                        .collect();
                    speaking.push_call_audio(call, &samples);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        let source = playback
            .by_name("src")
            .and_then(|e| e.downcast::<gst_app::AppSrc>().ok())
            .ok_or_else(|| tr("The speakers aren't available."))?;
        let running = Arc::new(AtomicBool::new(true));
        let listening = engine.clone();
        let still = Arc::clone(&running);
        // Pushing blocks while the queue is full, so the speakers' own clock sets the pace.
        let feeder = std::thread::Builder::new()
            .name("niix-call-playback".into())
            .spawn(move || {
                let frame = gst::ClockTime::from_mseconds(20);
                let mut at = gst::ClockTime::ZERO;
                while still.load(Ordering::Acquire) {
                    let mut samples = vec![0i16; FRAME_SAMPLES];
                    listening.pull_call_audio(call, &mut samples);
                    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                    let mut buffer = gst::Buffer::from_mut_slice(bytes);
                    if let Some(meta) = buffer.get_mut() {
                        meta.set_pts(at);
                        meta.set_duration(frame);
                    }
                    at = at.saturating_add(frame);
                    if source.push_buffer(buffer).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        playback.set_state(gst::State::Playing).map_err(|_| tr("The speakers couldn't be opened."))?;
        if capture.set_state(gst::State::Playing).is_err() {
            running.store(false, Ordering::Release);
            let _ = playback.set_state(gst::State::Null);
            return Err(tr("The microphone couldn't be opened."));
        }
        Ok(Self { capture, playback, running, feeder: Some(feeder) })
    }

    /// A problem that stopped the microphone or the speakers, if one has.
    pub fn failed(&self) -> Option<String> {
        for pipeline in [&self.capture, &self.playback] {
            let message = pipeline.bus()?.pop_filtered(&[gst::MessageType::Error]);
            if let Some(message) = message
                && let gst::MessageView::Error(error) = message.view()
            {
                return Some(trf("Sound stopped: {problem}", &[("problem", &error.error().to_string())]));
            }
        }
        None
    }
}

impl Drop for LiveAudio {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        let _ = self.capture.set_state(gst::State::Null);
        // Stopping the playing pipeline unblocks a push waiting for room.
        let _ = self.playback.set_state(gst::State::Null);
        if let Some(feeder) = self.feeder.take() {
            let _ = feeder.join();
        }
    }
}

/// A ring: a soft tone, on for a second, off for two. Dropping it stops it.
pub struct Ringer {
    pipeline: gst::Pipeline,
    timer: Option<gtk::glib::SourceId>,
}

impl Ringer {
    /// Starts ringing: higher for a call coming in, lower while waiting for an answer.
    pub fn start(incoming: bool) -> Option<Self> {
        gst::init().ok()?;
        let freq = if incoming { 660 } else { 425 };
        let pipeline = gst::parse::launch(&format!("audiotestsrc wave=sine freq={freq} volume=0.12 ! autoaudiosink"))
            .ok()?
            .downcast::<gst::Pipeline>()
            .ok()?;
        pipeline.set_state(gst::State::Playing).ok()?;
        let toggled = pipeline.clone();
        let mut tick = 0u8;
        let timer = gtk::glib::timeout_add_local(std::time::Duration::from_secs(1), move || {
            tick = if tick >= 2 { 0 } else { tick.saturating_add(1) };
            let state = if tick == 0 { gst::State::Playing } else { gst::State::Paused };
            let _ = toggled.set_state(state);
            gtk::glib::ControlFlow::Continue
        });
        Some(Self { pipeline, timer: Some(timer) })
    }
}

impl Drop for Ringer {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_pipelines_are_well_formed() {
        if gst::init().is_err() || gst::ElementFactory::find("appsink").is_none() {
            eprintln!("GStreamer's base plugins aren't installed here; skipped");
            return;
        }
        let mut variants = vec![false];
        if echo_cancelling() {
            variants.push(true);
        }
        for cancel in variants {
            let (capture, playback) = descriptions(cancel);
            // Playing first: the echo canceller looks for its probe by name.
            let playback = gst::parse::launch(&playback).unwrap().downcast::<gst::Pipeline>().unwrap();
            let capture = gst::parse::launch(&capture).unwrap().downcast::<gst::Pipeline>().unwrap();
            assert!(capture.by_name("sink").is_some());
            assert!(playback.by_name("src").is_some());
        }
    }
}
