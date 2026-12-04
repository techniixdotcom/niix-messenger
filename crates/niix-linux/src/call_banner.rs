//! The call in progress, above the chat list: who, how it's going, the safety code to compare,
//! and the buttons to answer, decline, mute and hang up. It stays there while the chats are used.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use niix_app::NiixEngine;
use niix_app::core::engine::{CallEnd, CallInfo, CallQuality, CallState};

use crate::call_audio::LiveAudio;
use crate::res::{s, sf};
use crate::ui::{hbox, toast, vbox, wrapping_label};

/// How long how a call ended stays on show.
const END_SHOWN: Duration = Duration::from_secs(4);

/// The banner.
pub struct CallBanner {
    engine: NiixEngine,
    panel: gtk::Box,
    name: gtk::Label,
    status: gtk::Label,
    quality: gtk::Label,
    code: gtk::Label,
    code_hint: gtk::Label,
    answer: gtk::Button,
    mute: gtk::Button,
    end: gtk::Button,
    info: RefCell<Option<CallInfo>>,
    audio: RefCell<Option<LiveAudio>>,
    /// Changes with every update, so a timer from an earlier one stops.
    generation: Cell<u64>,
}

impl CallBanner {
    pub fn new(engine: NiixEngine) -> Rc<Self> {
        let panel = vbox(6);
        panel.add_css_class("call-panel");
        let name = gtk::Label::new(None);
        name.add_css_class("title-4");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        let quality = gtk::Label::new(None);
        quality.add_css_class("danger");
        quality.set_visible(false);
        let code = gtk::Label::new(None);
        code.add_css_class("monospace");
        code.set_selectable(true);
        code.set_visible(false);
        let code_hint = wrapping_label(&s("call_safety_hint"), &["dim-label", "caption"]);
        code_hint.set_visible(false);
        code_hint.set_justify(gtk::Justification::Center);
        code_hint.set_xalign(0.5);
        let answer = gtk::Button::with_label(&s("call_answer"));
        answer.add_css_class("suggested-action");
        let mute = gtk::Button::with_label(&s("call_mute"));
        let end = gtk::Button::with_label(&s("call_hang_up"));
        end.add_css_class("destructive-action");
        let buttons = hbox(8);
        buttons.set_halign(gtk::Align::Center);
        buttons.append(&answer);
        buttons.append(&mute);
        buttons.append(&end);
        for part in [
            name.upcast_ref::<gtk::Widget>(),
            status.upcast_ref(),
            quality.upcast_ref(),
            code.upcast_ref(),
            code_hint.upcast_ref(),
            buttons.upcast_ref(),
        ] {
            panel.append(part);
        }
        panel.set_visible(false);
        let banner = Rc::new(Self {
            engine,
            panel,
            name,
            status,
            quality,
            code,
            code_hint,
            answer,
            mute,
            end,
            info: RefCell::new(None),
            audio: RefCell::new(None),
            generation: Cell::new(0),
        });
        let weak = Rc::downgrade(&banner);
        banner.answer.connect_clicked(move |_| {
            if let Some(banner) = weak.upgrade() {
                banner.answer();
            }
        });
        let weak = Rc::downgrade(&banner);
        banner.mute.connect_clicked(move |_| {
            let Some(banner) = weak.upgrade() else { return };
            let Some(info) = banner.info.borrow().clone() else { return };
            banner.engine.set_call_muted(info.id, !info.muted);
        });
        let weak = Rc::downgrade(&banner);
        banner.end.connect_clicked(move |_| {
            let Some(banner) = weak.upgrade() else { return };
            let Some(info) = banner.info.borrow().clone() else { return };
            banner.engine.end_call(info.id);
        });
        banner
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.panel
    }

    /// Picks up the call that's ringing.
    pub fn answer(&self) {
        let Some(info) = self.info.borrow().clone() else { return };
        if info.state == CallState::Incoming
            && let Err(problem) = self.engine.answer_call(info.id)
        {
            toast(&niix_app::messages::Describe::describe(&problem));
        }
    }

    /// True while a call is ringing here.
    pub fn is_ringing(&self) -> bool {
        self.info.borrow().as_ref().is_some_and(|i| i.state == CallState::Incoming)
    }

    /// Shows the call as it is now.
    pub fn update(self: &Rc<Self>, info: &CallInfo) {
        // News of another call (one refused as busy, say) doesn't replace the one shown.
        let shown = self.info.borrow().clone();
        if let Some(shown) = &shown
            && shown.id != info.id
            && !matches!(shown.state, CallState::Ended(_))
        {
            return;
        }
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        *self.info.borrow_mut() = Some(info.clone());
        self.name.set_label(&info.name);
        match info.state {
            CallState::Ended(end) => {
                *self.audio.borrow_mut() = None;
                self.status.set_label(&s(ended_text(end)));
                for widget in [
                    self.answer.upcast_ref::<gtk::Widget>(),
                    self.mute.upcast_ref(),
                    self.end.upcast_ref(),
                    self.code.upcast_ref(),
                    self.code_hint.upcast_ref(),
                    self.quality.upcast_ref(),
                ] {
                    widget.set_visible(false);
                }
                let weak = Rc::downgrade(self);
                glib::timeout_add_local_once(END_SHOWN, move || {
                    if let Some(banner) = weak.upgrade()
                        && banner.generation.get() == generation
                    {
                        banner.panel.set_visible(false);
                        banner.info.borrow_mut().take();
                    }
                });
            }
            state => {
                let talking = state == CallState::Connected;
                self.answer.set_visible(state == CallState::Incoming);
                self.mute.set_visible(talking);
                self.mute.set_label(&s(if info.muted { "call_unmute" } else { "call_mute" }));
                self.end.set_visible(true);
                self.end.set_label(&s(if state == CallState::Incoming { "call_decline" } else { "call_hang_up" }));
                let safety = (talking && !info.code.is_empty()).then(|| sf("call_safety_code", &[&info.code]));
                self.code.set_label(safety.as_deref().unwrap_or_default());
                self.code.set_visible(safety.is_some());
                self.code_hint.set_visible(safety.is_some());
                let trouble = match (talking, info.quality) {
                    (true, CallQuality::Slow) => Some(s("call_quality_poor")),
                    (true, CallQuality::Stalled) => Some(s("call_quality_stalled")),
                    _ => None,
                };
                self.quality.set_label(trouble.as_deref().unwrap_or_default());
                self.quality.set_visible(trouble.is_some());
                match state {
                    CallState::Calling | CallState::Ringing => self.status.set_label(&s("call_status_calling")),
                    CallState::Incoming => self.status.set_label(&s("call_status_incoming")),
                    _ => {
                        if self.audio.borrow().is_none() {
                            match LiveAudio::start(&self.engine, info.id) {
                                Ok(audio) => *self.audio.borrow_mut() = Some(audio),
                                Err(problem) => toast(&problem),
                            }
                        }
                        self.tick(generation, info.connected_at);
                    }
                }
            }
        }
        self.panel.set_visible(true);
    }

    /// The call's length, every second while it lasts.
    fn tick(self: &Rc<Self>, generation: u64, since: Option<i64>) {
        let start = since.unwrap_or_else(|| glib::real_time() / 1000);
        let weak = Rc::downgrade(self);
        let show = move |banner: &Self| {
            let seconds = (glib::real_time() / 1000).saturating_sub(start).max(0) / 1000;
            banner.status.set_label(&format!("{}:{:02}", seconds / 60, seconds % 60));
        };
        show(self);
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(banner) = weak.upgrade() else { return glib::ControlFlow::Break };
            if banner.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            show(&banner);
            let problem = banner.audio.borrow().as_ref().and_then(LiveAudio::failed);
            if problem.is_some() {
                toast(&s("call_audio_failed"));
                banner.audio.borrow_mut().take();
            }
            glib::ControlFlow::Continue
        });
    }

    /// Stops the sound, when the chats screen goes.
    pub fn dispose(&self) {
        self.audio.borrow_mut().take();
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

fn ended_text(end: CallEnd) -> &'static str {
    match end {
        CallEnd::HungUp | CallEnd::RemoteHungUp => "call_ended",
        CallEnd::Declined => "call_declined",
        CallEnd::Busy => "call_busy",
        CallEnd::NotPermitted => "call_not_permitted",
        CallEnd::NoAnswer => "call_no_answer",
        CallEnd::Missed => "call_missed",
        CallEnd::AnsweredElsewhere => "call_answered_elsewhere",
        CallEnd::Unreachable => "call_unreachable",
        CallEnd::Lost => "call_connection_lost",
    }
}
