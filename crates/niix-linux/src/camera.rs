//! Taking a photo or recording a video to send, with GStreamer.
//!
//! In the Flatpak the camera comes through the camera portal, which asks the user and hands over
//! a PipeWire connection that only shows cameras. Outside it, a V4L2 device or PipeWire is used
//! directly. A photo never touches the disk. A video is written to a private folder only while
//! it is being recorded and sent, and is deleted after.

use std::cell::{Cell, RefCell};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gst::prelude::*;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::{gdk, glib};
use niix_app::core::warp::{self, Warper};
use niix_app::i18n::{tr, trf};

/// The sound of a video, in samples a second.
const SOUND_RATE: u32 = 48_000;

use crate::chat_page::Outgoing;
use crate::ui::toast;

/// Where a photo or video goes once taken: the file, its name and its type.
pub type Send = Rc<dyn Fn(Outgoing, String, String)>;

/// The longest video, after which recording stops by itself.
const MAX_VIDEO: Duration = Duration::from_secs(5 * 60);
/// How often the preview is redrawn.
const FRAME_EVERY: Duration = Duration::from_millis(66);
/// How long a finished recording may take to be written out.
const FINISH_WITHIN: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// Where the camera comes from.
enum Source {
    /// The portal's PipeWire connection, kept open while it is used.
    Portal(OwnedFd),
    /// A V4L2 device.
    Device,
    /// PipeWire's own choice of camera.
    PipeWire,
}

impl Source {
    fn element(&self) -> String {
        match self {
            Self::Portal(fd) => format!("pipewiresrc fd={} do-timestamp=true", fd.as_raw_fd()),
            Self::Device => "v4l2src do-timestamp=true".to_owned(),
            Self::PipeWire => "pipewiresrc do-timestamp=true".to_owned(),
        }
    }
}

fn has(element: &str) -> bool {
    gst::ElementFactory::find(element).is_some()
}

/// True if a recording can be encoded here: VP8 and Opus in WebM.
fn can_record() -> bool {
    ["vp8enc", "webmmux", "filesink"].into_iter().all(has)
}

/// Finds a camera. Asks the portal in the Flatpak, so the user is asked first.
async fn find_source() -> Result<Source, String> {
    gst::init().map_err(|e| e.to_string())?;
    if crate::updates::in_flatpak() {
        if !has("pipewiresrc") {
            return Err(tr("The camera can't be used: PipeWire's GStreamer plugin is missing."));
        }
        return match ashpd::desktop::camera::request().await {
            Ok(Some(fd)) => Ok(Source::Portal(fd)),
            Ok(None) => Err(tr("No camera found.")),
            Err(_) => Err(tr("Access to the camera was not allowed.")),
        };
    }
    let device = std::fs::read_dir("/dev")
        .map(|dir| dir.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("video")))
        .unwrap_or(false);
    if device && has("v4l2src") {
        Ok(Source::Device)
    } else if has("pipewiresrc") {
        Ok(Source::PipeWire)
    } else {
        Err(tr("No camera found."))
    }
}

/// The private folder recordings are written to while they are made and sent.
pub fn capture_dir() -> PathBuf {
    crate::util::data_dir().join("capture")
}

/// Deletes recordings left behind if NiiX stopped while one was being sent.
pub fn clear_leftovers() {
    let _ = std::fs::remove_dir_all(capture_dir());
}

fn new_capture_path() -> Result<PathBuf, String> {
    let dir = capture_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let mut random = [0u8; 12];
    niix_app::core::random::fill(&mut random).map_err(|e| e.to_string())?;
    let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
    Ok(dir.join(format!("{name}.webm")))
}

/// What the camera window is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Preview,
    Recording,
    Finishing,
}

struct Camera {
    send: Send,
    source: Source,
    pipeline: RefCell<Option<gst::Pipeline>>,
    preview: RefCell<Option<gst_app::AppSink>>,
    frame: RefCell<Option<Pixbuf>>,
    picture: gtk::Picture,
    status: gtk::Label,
    shoot: gtk::Button,
    record: gtk::Button,
    dialog: adw::Dialog,
    mode: Cell<Mode>,
    recording: RefCell<Option<PathBuf>>,
    started: Cell<i64>,
}

/// The preview branch: frames as RGBA, at most 1280 pixels a side, the newest only.
const PREVIEW: &str = "videoconvert ! videoscale ! video/x-raw,width=[16,1280],height=[16,1280],pixel-aspect-ratio=1/1 ! videoconvert ! video/x-raw,format=RGBA ! appsink name=preview max-buffers=1 drop=true sync=false";

/// Joins the microphone to the recording through NiiX's warping (see `niix_app::core::warp`):
/// sound comes in at `mic`, is warped, and goes on from `warped` with timestamps that follow
/// the microphone's, so it stays with the picture to within a tenth of a second or so.
fn warp_sound(pipeline: &gst::Pipeline) -> Result<(), String> {
    let (Some(mic), Some(warped)) = (pipeline.by_name("mic"), pipeline.by_name("warped")) else {
        // No microphone branch: a silent video.
        return Ok(());
    };
    let mic = mic.downcast::<gst_app::AppSink>().map_err(|_| tr("The camera could not be started."))?;
    let warped = warped.downcast::<gst_app::AppSrc>().map_err(|_| tr("The camera could not be started."))?;
    let warper =
        Warper::new(warp::VIDEO, SOUND_RATE, SOUND_RATE).map_err(|_| tr("The camera could not be started."))?;
    let state = std::sync::Mutex::new((warper, None::<gst::ClockTime>, 0u64));
    mic.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let input: Vec<i16> = map
                    .as_slice()
                    .chunks_exact(2)
                    .map(|b| <[u8; 2]>::try_from(b).map_or(0, i16::from_le_bytes))
                    .collect();
                let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let (warper, start, made) = &mut *state;
                let start = *start.get_or_insert(buffer.pts().unwrap_or(gst::ClockTime::ZERO));
                let output = warper.process(&input);
                if output.is_empty() {
                    return Ok(gst::FlowSuccess::Ok);
                }
                let at = start.saturating_add(gst::ClockTime::from_nseconds(
                    made.saturating_mul(1_000_000_000).checked_div(u64::from(SOUND_RATE)).unwrap_or(0),
                ));
                *made = made.saturating_add(output.len() as u64);
                let length = gst::ClockTime::from_nseconds(
                    (output.len() as u64).saturating_mul(1_000_000_000).checked_div(u64::from(SOUND_RATE)).unwrap_or(0),
                );
                let bytes: Vec<u8> = output.iter().flat_map(|s| s.to_le_bytes()).collect();
                let mut out = gst::Buffer::from_mut_slice(bytes);
                if let Some(out) = out.get_mut() {
                    out.set_pts(at);
                    out.set_duration(length);
                }
                warped.push_buffer(out).map(|_| gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(())
}

impl Camera {
    fn start(self: &Rc<Self>, mode: Mode) -> Result<(), String> {
        self.stop_pipeline();
        let description = match mode {
            Mode::Recording => {
                // The sound goes out to NiiX and back in warped (see `warp_sound`), so a video's
                // background is as hard to locate by as a voice message's.
                let audio = if has("autoaudiosrc") && has("opusenc") {
                    " autoaudiosrc ! queue ! audioconvert ! audioresample \
                     ! audio/x-raw,format=S16LE,layout=interleaved,channels=1,rate=48000 \
                     ! appsink name=mic sync=false async=false \
                     appsrc name=warped format=time is-live=true \
                     caps=audio/x-raw,format=S16LE,layout=interleaved,channels=1,rate=48000 \
                     ! queue ! audioconvert ! opusenc ! queue ! mux."
                } else {
                    ""
                };
                format!(
                    "{} ! videoconvert ! videoscale ! video/x-raw,width=[16,1280],height=[16,1280],pixel-aspect-ratio=1/1 ! tee name=t \
                     t. ! queue leaky=downstream max-size-buffers=2 ! {PREVIEW} \
                     t. ! queue ! videoconvert ! vp8enc deadline=1 cpu-used=8 end-usage=cbr target-bitrate=1200000 keyframe-max-dist=60 \
                     ! queue ! webmmux name=mux ! filesink name=file async=false{audio}",
                    self.source.element(),
                )
            }
            Mode::Preview | Mode::Finishing => format!("{} ! {PREVIEW}", self.source.element()),
        };
        let pipeline = gst::parse::launch(&description)
            .map_err(|e| e.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| tr("The camera could not be started."))?;
        if mode == Mode::Recording {
            let path = new_capture_path()?;
            let file = pipeline.by_name("file").ok_or_else(|| tr("The camera could not be started."))?;
            file.set_property("location", path.to_string_lossy().as_ref());
            *self.recording.borrow_mut() = Some(path);
            self.started.set(glib::monotonic_time());
            warp_sound(&pipeline)?;
        }
        let sink = pipeline
            .by_name("preview")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .ok_or_else(|| tr("The camera could not be started."))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| tr("The camera could not be started."))?;
        *self.preview.borrow_mut() = Some(sink);
        *self.pipeline.borrow_mut() = Some(pipeline);
        self.mode.set(mode);
        self.show_mode();
        Ok(())
    }

    fn stop_pipeline(&self) {
        if let Some(pipeline) = self.pipeline.borrow_mut().take() {
            let _ = pipeline.set_state(gst::State::Null);
        }
        self.preview.borrow_mut().take();
    }

    fn show_mode(&self) {
        let mode = self.mode.get();
        self.shoot.set_sensitive(mode == Mode::Preview);
        self.record.set_sensitive(mode != Mode::Finishing && can_record());
        self.record.set_icon_name(if mode == Mode::Recording {
            "media-playback-stop-symbolic"
        } else {
            "media-record-symbolic"
        });
        self.record.set_tooltip_text(Some(&if mode == Mode::Recording {
            tr("Stop and send")
        } else {
            tr("Record a video")
        }));
        if mode == Mode::Preview {
            self.status.set_label("");
        }
    }

    /// Shows the newest frame, and the recording's length.
    fn tick(self: &Rc<Self>) {
        let sample = self.preview.borrow().as_ref().and_then(|sink| sink.try_pull_sample(gst::ClockTime::ZERO));
        if let Some(pixbuf) = sample.as_ref().and_then(frame_of) {
            self.picture.set_paintable(Some(&gdk::Texture::for_pixbuf(&pixbuf)));
            *self.frame.borrow_mut() = Some(pixbuf);
        }
        if let Some(problem) = self.pipeline_error() {
            self.stop_pipeline();
            self.discard_recording();
            self.status.set_label(&problem);
            self.mode.set(Mode::Preview);
            self.shoot.set_sensitive(false);
            self.record.set_sensitive(false);
            return;
        }
        if self.mode.get() == Mode::Recording {
            let millis = glib::monotonic_time().saturating_sub(self.started.get()).checked_div(1000).unwrap_or(0);
            let millis = u64::try_from(millis).unwrap_or(0);
            self.status.set_label(&trf("Recording {time}", &[("time", &crate::voice::clock(millis))]));
            if Duration::from_millis(millis) >= MAX_VIDEO {
                self.finish_recording();
            }
        }
    }

    fn pipeline_error(&self) -> Option<String> {
        let pipeline = self.pipeline.borrow().clone()?;
        let bus = pipeline.bus()?;
        while let Some(message) = bus.pop() {
            if let gst::MessageView::Error(error) = message.view() {
                niix_app::core::diag::note(format!("Camera: {}", error.error()));
                return Some(tr("The camera stopped working."));
            }
        }
        None
    }

    fn take_photo(self: &Rc<Self>) {
        let Some(frame) = self.frame.borrow().clone() else { return };
        match frame.save_to_bufferv("jpeg", &[("quality", "88")]) {
            Ok(bytes) => {
                let name = format!(
                    "photo-{}.jpg",
                    glib::DateTime::now_local()
                        .ok()
                        .and_then(|t| t.format("%Y%m%d-%H%M%S").ok())
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                );
                (self.send)(Outgoing::Bytes(bytes), name, "image/jpeg".to_owned());
                self.close();
            }
            Err(_) => self.status.set_label(&tr("The photo could not be taken.")),
        }
    }

    fn toggle_recording(self: &Rc<Self>) {
        match self.mode.get() {
            Mode::Preview => {
                if let Err(problem) = self.start(Mode::Recording) {
                    self.discard_recording();
                    self.status.set_label(&problem);
                    let _ = self.start(Mode::Preview);
                }
            }
            Mode::Recording => self.finish_recording(),
            Mode::Finishing => {}
        }
    }

    /// Ends the recording, lets the file be written out, and sends it.
    fn finish_recording(self: &Rc<Self>) {
        let Some(pipeline) = self.pipeline.borrow().clone() else { return };
        self.mode.set(Mode::Finishing);
        self.show_mode();
        self.status.set_label(&tr("Finishing…"));
        // Held until the file is written and sent, even if the window is closed meanwhile.
        let camera = Rc::clone(self);
        glib::spawn_future_local(async move {
            let written = gtk::gio::spawn_blocking(move || {
                pipeline.send_event(gst::event::Eos::new());
                let finished = pipeline.bus().and_then(|bus| {
                    bus.timed_pop_filtered(FINISH_WITHIN, &[gst::MessageType::Eos, gst::MessageType::Error])
                });
                let ok = finished.is_some_and(|m| matches!(m.view(), gst::MessageView::Eos(_)));
                let _ = pipeline.set_state(gst::State::Null);
                ok
            })
            .await
            .unwrap_or(false);
            camera.pipeline.borrow_mut().take();
            camera.preview.borrow_mut().take();
            let path = camera.recording.borrow_mut().take();
            match (written, path) {
                (true, Some(path)) => {
                    let name = format!(
                        "video-{}.webm",
                        glib::DateTime::now_local()
                            .ok()
                            .and_then(|t| t.format("%Y%m%d-%H%M%S").ok())
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                    );
                    (camera.send)(Outgoing::Captured(path), name, "video/webm".to_owned());
                    camera.close();
                }
                (_, path) => {
                    if let Some(path) = path {
                        let _ = std::fs::remove_file(path);
                    }
                    camera.status.set_label(&tr("The video could not be saved."));
                    let _ = camera.start(Mode::Preview);
                }
            }
        });
    }

    fn discard_recording(&self) {
        if let Some(path) = self.recording.borrow_mut().take() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn close(&self) {
        self.dialog.close();
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop_pipeline();
        self.discard_recording();
    }
}

/// A frame from the preview branch as a picture.
fn frame_of(sample: &gst::Sample) -> Option<Pixbuf> {
    let caps = sample.caps()?;
    let structure = caps.structure(0)?;
    let width = structure.get::<i32>("width").ok()?;
    let height = structure.get::<i32>("height").ok()?;
    let buffer = sample.buffer()?;
    let map = buffer.map_readable().ok()?;
    let stride = width.checked_mul(4)?;
    let needed = usize::try_from(stride.checked_mul(height)?).ok()?;
    let bytes = map.as_slice().get(..needed)?;
    Some(Pixbuf::from_bytes(&glib::Bytes::from(bytes), Colorspace::Rgb, true, 8, width, height, stride))
}

/// Opens the camera over `parent`; what is taken goes to `send`.
pub fn open(parent: &impl IsA<gtk::Widget>, send: Send) {
    let parent: gtk::Widget = parent.clone().upcast();
    glib::spawn_future_local(async move {
        match find_source().await {
            Ok(source) => show(&parent, send, source),
            Err(problem) => toast(&problem),
        }
    });
}

fn show(parent: &gtk::Widget, send: Send, source: Source) {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .vexpand(true)
        .hexpand(true)
        .build();
    picture.add_css_class("camera");
    let status = gtk::Label::new(None);
    status.add_css_class("numeric");
    let shoot = gtk::Button::builder()
        .icon_name("camera-photo-symbolic")
        .tooltip_text(tr("Take a photo and send it"))
        .width_request(64)
        .height_request(64)
        .sensitive(false)
        .build();
    shoot.add_css_class("circular");
    shoot.add_css_class("suggested-action");
    let record = gtk::Button::builder().icon_name("media-record-symbolic").width_request(64).height_request(64).build();
    record.add_css_class("circular");
    record.add_css_class("destructive-action");
    let buttons = gtk::Box::builder().spacing(24).halign(gtk::Align::Center).margin_bottom(12).build();
    buttons.append(&shoot);
    buttons.append(&record);
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
    column.append(&picture);
    column.append(&status);
    column.append(&buttons);
    let content = adw::ToolbarView::new();
    content.add_top_bar(&adw::HeaderBar::new());
    content.set_content(Some(&column));
    let dialog =
        adw::Dialog::builder().title(tr("Camera")).content_width(640).content_height(560).child(&content).build();

    let camera = Rc::new(Camera {
        send,
        source,
        pipeline: RefCell::new(None),
        preview: RefCell::new(None),
        frame: RefCell::new(None),
        picture,
        status,
        shoot: shoot.clone(),
        record: record.clone(),
        dialog: dialog.clone(),
        mode: Cell::new(Mode::Preview),
        recording: RefCell::new(None),
        started: Cell::new(0),
    });
    if let Err(problem) = camera.start(Mode::Preview) {
        toast(&problem);
        return;
    }
    shoot.connect_clicked(glib::clone!(
        #[weak]
        camera,
        move |_| camera.take_photo()
    ));
    record.connect_clicked(glib::clone!(
        #[weak]
        camera,
        move |_| camera.toggle_recording()
    ));
    let first_frame = Cell::new(false);
    let ticking = Rc::clone(&camera);
    let timer = glib::timeout_add_local(FRAME_EVERY, move || {
        ticking.tick();
        if !first_frame.get() && ticking.frame.borrow().is_some() {
            first_frame.set(true);
            ticking.shoot.set_sensitive(ticking.mode.get() == Mode::Preview);
        }
        glib::ControlFlow::Continue
    });
    let timer = RefCell::new(Some(timer));
    let held = RefCell::new(Some(camera));
    dialog.connect_closed(move |_| {
        if let Some(timer) = timer.borrow_mut().take() {
            timer.remove();
        }
        // While finishing, the recording keeps its own reference and is sent when written.
        if let Some(camera) = held.borrow_mut().take()
            && camera.mode.get() != Mode::Finishing
        {
            camera.stop_pipeline();
            camera.discard_recording();
        }
    });
    dialog.present(Some(parent));
}
