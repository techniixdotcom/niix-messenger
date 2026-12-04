//! The call window: who, where the call has got to, and its buttons. It stays open beside the
//! chats for as long as the call lasts.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use niix_app::core::engine::{CallEnd, CallInfo, CallQuality, CallState};

use niix_app::i18n::{tr, trf};

use crate::call_audio::{LiveAudio, Ringer};
use crate::main_view::MainView;
use crate::voice;

/// One call's window.
pub struct CallWindow {
    main: Weak<MainView>,
    window: adw::Window,
    status: gtk::Label,
    quality: gtk::Label,
    answer: gtk::Button,
    hang_up: gtk::Button,
    mute: gtk::ToggleButton,
    info: RefCell<CallInfo>,
    audio: RefCell<Option<LiveAudio>>,
    ring: RefCell<Option<Ringer>>,
}

fn round_button(icon: &str, tooltip: &str, class: &str) -> gtk::Button {
    let button =
        gtk::Button::builder().icon_name(icon).tooltip_text(tooltip).width_request(64).height_request(64).build();
    button.add_css_class("circular");
    button.add_css_class(class);
    button
}

fn ended_text(end: CallEnd) -> String {
    match end {
        CallEnd::HungUp | CallEnd::RemoteHungUp => tr("Call ended"),
        CallEnd::Declined => tr("Declined"),
        CallEnd::Busy => tr("Busy: they are in another call"),
        CallEnd::NoAnswer => tr("No answer"),
        CallEnd::Missed => tr("Missed call"),
        CallEnd::Unreachable => tr("Couldn't reach them. They may be offline."),
        CallEnd::Lost => tr("The connection was lost"),
        CallEnd::AnsweredElsewhere => tr("Answered on another device"),
        CallEnd::NotPermitted => tr("They haven't turned calls on with you."),
    }
}

impl CallWindow {
    /// Opens the window for a call.
    pub fn open(main: &Rc<MainView>, info: CallInfo) -> Rc<Self> {
        let name = gtk::Label::builder().label(&info.name).ellipsize(gtk::pango::EllipsizeMode::End).build();
        name.add_css_class("title-1");
        let avatar = adw::Avatar::new(96, Some(&info.name), true);
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        status.add_css_class("numeric");
        let quality = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).visible(false).build();
        quality.add_css_class("warning");
        quality.add_css_class("caption");
        let code = gtk::Label::builder()
            .label(trf("Call code {code}: check it matches theirs", &[("code", &info.code)]))
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        code.add_css_class("numeric");
        let note = gtk::Label::builder().label(tr("End-to-end encrypted, over Tor")).build();
        note.add_css_class("caption");
        note.add_css_class("dim-label");

        let mute = gtk::ToggleButton::builder()
            .icon_name("microphone-sensitivity-muted-symbolic")
            .tooltip_text(tr("Mute"))
            .width_request(64)
            .height_request(64)
            .visible(false)
            .build();
        mute.add_css_class("circular");
        let answer = round_button("call-start-symbolic", "Answer", "suggested-action");
        let hang_up = round_button("call-stop-symbolic", "Hang up", "destructive-action");
        let buttons = gtk::Box::builder().spacing(28).halign(gtk::Align::Center).margin_top(24).build();
        buttons.append(&mute);
        buttons.append(&hang_up);
        buttons.append(&answer);

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .valign(gtk::Align::Center)
            .margin_top(32)
            .margin_bottom(32)
            .margin_start(32)
            .margin_end(32)
            .build();
        column.append(&avatar);
        column.append(&name);
        column.append(&status);
        column.append(&quality);
        column.append(&code);
        column.append(&buttons);
        column.append(&note);
        let content = adw::ToolbarView::new();
        content.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        content.set_content(Some(&column));

        let window = adw::Window::builder()
            .title(trf("Call with {name}", &[("name", &info.name)]))
            .default_width(360)
            .default_height(480)
            .content(&content)
            .build();
        if let Some(shell) = main.shell.upgrade() {
            window.set_transient_for(Some(&shell.window));
            window.set_application(shell.window.application().as_ref());
        }

        let view = Rc::new(Self {
            main: Rc::downgrade(main),
            window,
            status,
            quality,
            answer,
            hang_up,
            mute,
            info: RefCell::new(info.clone()),
            audio: RefCell::new(None),
            ring: RefCell::new(None),
        });
        view.answer.connect_clicked(glib::clone!(
            #[weak]
            view,
            move |_| {
                let id = view.info.borrow().id;
                if let Some(main) = view.main.upgrade()
                    && main.engine.answer_call(id).is_err()
                {
                    main.toast(&tr("This call isn't ringing any more."));
                }
            }
        ));
        view.hang_up.connect_clicked(glib::clone!(
            #[weak]
            view,
            move |_| view.hang_up()
        ));
        view.mute.connect_toggled(glib::clone!(
            #[weak]
            view,
            move |button| {
                let id = view.info.borrow().id;
                if let Some(main) = view.main.upgrade() {
                    main.engine.set_call_muted(id, button.is_active());
                }
                button.set_tooltip_text(Some(&if button.is_active() { tr("Unmute") } else { tr("Mute") }));
            }
        ));
        // Closing the window ends the call: nothing goes on unseen.
        view.window.connect_close_request(glib::clone!(
            #[weak]
            view,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                if !matches!(view.info.borrow().state, CallState::Ended(_)) {
                    view.hang_up();
                }
                glib::Propagation::Proceed
            }
        ));
        view.show(&info);
        view.window.present();
        view
    }

    /// The call this window shows.
    pub fn id(&self) -> u64 {
        self.info.borrow().id
    }

    fn hang_up(&self) {
        let id = self.info.borrow().id;
        if let Some(main) = self.main.upgrade() {
            main.engine.end_call(id);
        }
    }

    /// Shows where the call has got to, starting and stopping sound to match.
    pub fn update(self: &Rc<Self>, info: CallInfo) {
        let before = self.info.borrow().state;
        *self.info.borrow_mut() = info.clone();
        self.show_quality(&info);
        if before != info.state {
            self.show(&info);
        }
    }

    fn show(self: &Rc<Self>, info: &CallInfo) {
        let ringing = match info.state {
            CallState::Incoming => Some(true),
            CallState::Ringing => Some(false),
            _ => None,
        };
        *self.ring.borrow_mut() = ringing.and_then(Ringer::start);
        self.answer.set_visible(info.state == CallState::Incoming);
        self.hang_up.set_tooltip_text(Some(&if info.state == CallState::Incoming {
            tr("Decline")
        } else {
            tr("Hang up")
        }));
        self.mute.set_visible(info.state == CallState::Connected);
        match info.state {
            CallState::Calling => self.status.set_label(&tr("Calling…")),
            CallState::Ringing => self.status.set_label(&tr("Ringing…")),
            CallState::Incoming => {
                self.status.set_label(&tr("Incoming call"));
                self.window.present();
            }
            CallState::Connected => {
                self.status.set_label("0:00");
                self.start_sound(info.id);
                self.start_ticker();
            }
            CallState::Ended(end) => self.close_after(end),
        }
    }

    fn show_quality(&self, info: &CallInfo) {
        let text = match (info.state, info.quality) {
            (CallState::Connected, CallQuality::Slow) => Some(tr("Slow connection: Tor is congested")),
            (CallState::Connected, CallQuality::Stalled) => Some(tr("Connection stalled, waiting for Tor…")),
            _ => None,
        };
        self.quality.set_visible(text.is_some());
        self.quality.set_label(&text.unwrap_or_default());
    }

    fn start_sound(self: &Rc<Self>, id: u64) {
        let Some(main) = self.main.upgrade() else { return };
        match LiveAudio::start(&main.engine, id) {
            Ok(audio) => *self.audio.borrow_mut() = Some(audio),
            Err(problem) => main.toast(&problem),
        }
    }

    fn start_ticker(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        // Stops by itself once the call is no longer connected.
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            let info = view.info.borrow().clone();
            if info.state != CallState::Connected {
                return glib::ControlFlow::Break;
            }
            if let Some(at) = info.connected_at {
                let now = glib::real_time() / 1000;
                view.status.set_label(&voice::clock(u64::try_from(now.saturating_sub(at)).unwrap_or(0)));
            }
            let problem = view.audio.borrow().as_ref().and_then(LiveAudio::failed);
            if let Some(problem) = problem
                && let Some(main) = view.main.upgrade()
            {
                main.toast(&problem);
                *view.audio.borrow_mut() = None;
            }
            glib::ControlFlow::Continue
        });
    }

    fn close_after(self: &Rc<Self>, end: CallEnd) {
        *self.audio.borrow_mut() = None;
        *self.ring.borrow_mut() = None;
        self.status.set_label(&ended_text(end));
        self.answer.set_visible(false);
        self.mute.set_visible(false);
        self.hang_up.set_sensitive(false);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
            if let Some(view) = weak.upgrade() {
                view.window.destroy();
                if let Some(main) = view.main.upgrade() {
                    main.call_closed(view.id());
                }
            }
        });
    }
}
