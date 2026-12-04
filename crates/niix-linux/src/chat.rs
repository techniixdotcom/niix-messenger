//! One open chat: its messages, and the box to write in.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use niix_app::NiixEngine;
use niix_app::core::engine::{EngineError, MAX_VOICE_MS, NewFile};
use niix_app::core::store::{Attachment, AttachmentKind, AttachmentState, Chat, Contact, Id, Message, MessageState};
use niix_app::i18n::{tr, trf, trn};
use niix_app::messages::Describe;

use crate::main_view::MainView;
use crate::voice::{self, Player, Recorder};
use crate::{dialogs, util};

/// The right-hand pane.
pub struct ChatPane {
    /// The view it belongs to.
    pub main: Weak<MainView>,
    /// The engine.
    pub engine: NiixEngine,
    /// The chat shown.
    pub conversation: Id,
    /// Who it is with, as last read; `None` for a group.
    pub contact: RefCell<Option<Contact>>,
    /// True for a group.
    pub is_group: bool,
    root: adw::ToolbarView,
    title: adw::WindowTitle,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    request: gtk::Box,
    composer: gtk::Box,
    text: gtk::TextView,
    /// Shown instead of the composer while recording.
    recording_bar: gtk::Box,
    recording_time: gtk::Label,
    recorder: RefCell<Option<Recorder>>,
    /// The voice message being played, kept across reloads of the list so it plays on.
    playing: RefCell<Option<Playback>>,
    /// Pictures already decrypted for this chat, so reloading the list doesn't decrypt again.
    pictures: RefCell<HashMap<Id, gdk::Texture>>,
    /// Pictures shown unblurred since the chat was opened.
    revealed: RefCell<HashSet<Id>>,
    /// The message being answered, if any.
    reply_to: Cell<Option<Id>>,
    reply_bar: gtk::Box,
    reply_label: gtk::Label,
    search_bar: gtk::SearchBar,
    /// While searching, the messages that match; `None` shows them all.
    found: RefCell<Option<Vec<Id>>>,
    actions: gio::SimpleActionGroup,
}

/// A voice message being played, and the widgets that show it.
struct Playback {
    message: Id,
    duration_ms: u32,
    player: Player,
    view: VoiceView,
}

/// What shows one voice message: a play button, how far it has played, and the time.
#[derive(Clone)]
struct VoiceView {
    button: gtk::Button,
    bar: gtk::ProgressBar,
    time: gtk::Label,
}

impl VoiceView {
    fn show(&self, playing: bool, position_ms: u64, duration_ms: u32) {
        self.button.set_icon_name(if playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        });
        self.button.set_tooltip_text(Some(&if playing { tr("Pause") } else { tr("Play") }));
        let duration = u64::from(duration_ms.max(1));
        // Precision doesn't matter for a progress bar; both are at most fifteen minutes.
        #[allow(clippy::cast_precision_loss)]
        let fraction = position_ms.min(duration) as f64 / duration as f64;
        self.bar.set_fraction(fraction);
        let shown = if playing || position_ms > 0 { position_ms } else { u64::from(duration_ms) };
        self.time.set_label(&voice::clock(shown));
    }
}

/// The chat's menu: in its header, and on its row in the chat list. Each entry is the action
/// `<group>.<name>`, named as in [`CHAT_ACTIONS`]. With `exact`, Block reads as Block or Unblock
/// as it stands now; a menu kept while that changes says "Block or unblock".
pub fn chat_menu(chat: &Chat, group: &str, exact: bool) -> gio::Menu {
    let menu = gio::Menu::new();
    let add = |label: String, action: &str| menu.append(Some(&label), Some(&format!("{group}.{action}")));
    add(
        match (exact, chat.muted) {
            (false, _) => tr("Mute or unmute"),
            (true, false) => tr("Mute"),
            (true, true) => tr("Unmute"),
        },
        "mute",
    );
    if chat.is_group() {
        add(tr("Group info"), "group");
        add(tr("Disappearing messages"), "timer");
        add(tr("Clear messages"), "clear");
        if !chat.left {
            add(tr("Leave group"), "leave");
        }
        add(tr("Delete group"), "delete-group");
    } else {
        let blocked = chat.contact.as_ref().is_some_and(|c| c.blocked);
        let calls = chat.contact.as_ref().is_some_and(|c| c.calls);
        add(tr("Contact info"), "info");
        add(tr("Safety number"), "verify");
        add(
            match (exact, calls) {
                (false, _) => tr("Turn calls on or off"),
                (true, false) => tr("Turn calls on"),
                (true, true) => tr("Turn calls off"),
            },
            "calls",
        );
        let may_wipe = chat.contact.as_ref().is_some_and(|c| c.may_wipe);
        add(
            match (exact, may_wipe) {
                (false, _) => tr("Remote wipe by them"),
                (true, false) => tr("Let them erase this device"),
                (true, true) => tr("Stop them erasing this device"),
            },
            "may-wipe",
        );
        if chat.contact.as_ref().is_some_and(|c| c.can_wipe) {
            add(tr("Erase their device"), "wipe-them");
        }
        add(tr("Rename"), "rename");
        add(tr("Disappearing messages"), "timer");
        add(
            match (exact, blocked) {
                (false, _) => tr("Block or unblock"),
                (true, false) => tr("Block"),
                (true, true) => tr("Unblock"),
            },
            "block",
        );
        add(tr("Clear messages"), "clear");
        add(tr("Delete contact"), "delete");
    }
    menu
}

/// The names of the chat's actions, as [`chat_menu`] uses them.
pub const CHAT_ACTIONS: [&str; 14] = [
    "info",
    "mute",
    "verify",
    "calls",
    "may-wipe",
    "wipe-them",
    "rename",
    "timer",
    "block",
    "clear",
    "delete",
    "group",
    "leave",
    "delete-group",
];

impl ChatPane {
    /// Builds the pane for `chat`.
    pub fn new(main: &Rc<MainView>, chat: &Chat) -> Rc<Self> {
        let title = adw::WindowTitle::new(&chat.title, "");
        let menu = chat_menu(chat, "chat", false);
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .tooltip_text(tr("Chat menu"))
                .menu_model(&menu)
                .build(),
        );
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(tr("Search in this chat"))
            .build();
        header.pack_end(&search_button);
        let search_entry = gtk::SearchEntry::builder().hexpand(true).build();
        let search_bar = gtk::SearchBar::builder().child(&search_entry).show_close_button(true).build();
        search_bar.connect_entry(&search_entry);
        search_button.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().build();
        let call_button = (!chat.is_group()).then(|| {
            let button = gtk::Button::builder().icon_name("call-start-symbolic").tooltip_text(tr("Voice call")).build();
            header.pack_end(&button);
            button
        });

        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("background");
        let scroller =
            gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&list).build();

        let request = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        let accept = gtk::Button::with_label(&tr("Accept"));
        accept.add_css_class("suggested-action");
        let block = gtk::Button::with_label(&if chat.is_group() { tr("Delete") } else { tr("Block") });
        block.add_css_class("destructive-action");
        let request_text = gtk::Label::new(Some(&if chat.is_group() {
            tr("Someone new added you to this group.")
        } else {
            tr("Someone new wants to talk to you.")
        }));
        request.append(&request_text);
        request.append(&accept);
        request.append(&block);

        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .top_margin(6)
            .bottom_margin(6)
            .build();
        let entry = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(140)
            .hexpand(true)
            .child(&text)
            .build();
        let send =
            gtk::Button::builder().icon_name("go-up-symbolic").tooltip_text(tr("Send")).valign(gtk::Align::End).build();
        send.add_css_class("suggested-action");
        send.add_css_class("circular");
        let composer = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(8)
            .margin_start(10)
            .margin_end(10)
            .build();
        composer.add_css_class("composer");
        let attach = gtk::Button::builder()
            .icon_name("mail-attachment-symbolic")
            .tooltip_text(tr("Send a file"))
            .valign(gtk::Align::End)
            .build();
        attach.add_css_class("flat");
        attach.add_css_class("circular");
        let record = gtk::Button::builder()
            .icon_name("audio-input-microphone-symbolic")
            .tooltip_text(tr("Record a voice message"))
            .valign(gtk::Align::End)
            .build();
        record.add_css_class("flat");
        record.add_css_class("circular");
        let camera = gtk::Button::builder()
            .icon_name("camera-photo-symbolic")
            .tooltip_text(tr("Take a photo or video"))
            .valign(gtk::Align::End)
            .build();
        camera.add_css_class("flat");
        camera.add_css_class("circular");
        composer.append(&attach);
        composer.append(&camera);
        composer.append(&entry);
        composer.append(&record);
        composer.append(&send);

        let recording_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_top(6)
            .margin_bottom(8)
            .margin_start(10)
            .margin_end(10)
            .visible(false)
            .build();
        recording_bar.add_css_class("composer");
        let dot = gtk::Label::new(Some("●"));
        dot.add_css_class("recording");
        let recording_time = gtk::Label::builder().label("0:00").xalign(0.0).hexpand(true).build();
        recording_time.add_css_class("numeric");
        let discard = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text(tr("Discard")).build();
        discard.add_css_class("flat");
        discard.add_css_class("circular");
        let send_voice =
            gtk::Button::builder().icon_name("go-up-symbolic").tooltip_text(tr("Send voice message")).build();
        send_voice.add_css_class("suggested-action");
        send_voice.add_css_class("circular");
        recording_bar.append(&dot);
        recording_bar.append(&recording_time);
        recording_bar.append(&discard);
        recording_bar.append(&send_voice);

        let reply_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_top(6)
            .margin_start(14)
            .margin_end(14)
            .visible(false)
            .build();
        reply_bar.add_css_class("reply-bar");
        let reply_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        let cancel_reply =
            gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(tr("Cancel reply")).build();
        cancel_reply.add_css_class("flat");
        cancel_reply.add_css_class("circular");
        reply_bar.append(&reply_label);
        reply_bar.append(&cancel_reply);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&search_bar);
        body.append(&scroller);
        body.append(&request);
        body.append(&reply_bar);
        body.append(&composer);
        body.append(&recording_bar);
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(&body));

        let pane = Rc::new(Self {
            main: Rc::downgrade(main),
            engine: main.engine.clone(),
            conversation: chat.conversation,
            contact: RefCell::new(chat.contact.clone()),
            is_group: chat.is_group(),
            root,
            title,
            list,
            scroller,
            request,
            composer,
            text,
            recording_bar,
            recording_time,
            recorder: RefCell::new(None),
            playing: RefCell::new(None),
            pictures: RefCell::new(HashMap::new()),
            revealed: RefCell::new(HashSet::new()),
            reply_to: Cell::new(None),
            reply_bar,
            reply_label,
            search_bar,
            found: RefCell::new(None),
            actions: gio::SimpleActionGroup::new(),
        });
        cancel_reply.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.answer(None)
        ));
        search_entry.connect_search_changed(glib::clone!(
            #[weak]
            pane,
            move |entry| {
                let query = entry.text();
                let found = if query.trim().is_empty() {
                    None
                } else {
                    Some(pane.engine.search(pane.conversation, &query).unwrap_or_default())
                };
                *pane.found.borrow_mut() = found;
                pane.reload();
            }
        ));
        pane.search_bar.connect_search_mode_enabled_notify(glib::clone!(
            #[weak]
            pane,
            move |bar| {
                if !bar.is_search_mode() && pane.found.replace(None).is_some() {
                    pane.reload();
                }
            }
        ));

        send.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.send()
        ));
        attach.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.choose_file()
        ));
        camera.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| crate::camera::open(&pane)
        ));
        if let Some(button) = &call_button {
            button.connect_clicked(glib::clone!(
                #[weak]
                pane,
                move |_| {
                    if let Err(problem) = pane.engine.start_call(pane.conversation) {
                        pane.toast(&trf("Can't call: {problem}", &[("problem", &problem.describe())]));
                    }
                }
            ));
        }
        record.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.start_recording()
        ));
        discard.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.stop_recording(false)
        ));
        send_voice.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| pane.stop_recording(true)
        ));
        // Enter sends; Shift+Enter makes a new line.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            pane,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, modifiers| {
                let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
                if enter && !modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    pane.send();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        pane.text.add_controller(keys);
        accept.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| {
                match pane.contact() {
                    Some(contact) => {
                        let _ = pane.engine.accept_contact(contact.id);
                    }
                    None => {
                        let _ = pane.engine.accept_group(pane.conversation);
                    }
                }
                pane.changed();
            }
        ));
        block.connect_clicked(glib::clone!(
            #[weak]
            pane,
            move |_| match pane.contact() {
                Some(contact) => {
                    let _ = pane.engine.set_blocked(contact.id, true);
                    pane.changed();
                }
                None => dialogs::delete_group(&pane),
            }
        ));
        pane.add_actions();
        pane.refresh_contact();
        pane.reload();
        let focus = pane.text.clone();
        glib::idle_add_local_once(move || {
            focus.grab_focus();
        });
        pane
    }

    /// The widget to show.
    pub fn widget(&self) -> &adw::ToolbarView {
        &self.root
    }

    /// The chat menu's actions.
    pub fn actions(&self) -> &gio::SimpleActionGroup {
        &self.actions
    }

    /// The window, for dialogs to sit over.
    pub fn parent(&self) -> Option<adw::ApplicationWindow> {
        self.main.upgrade().and_then(|m| m.shell.upgrade()).map(|s| s.window.clone())
    }

    /// Who the chat is with, as last read; `None` for a group.
    pub fn contact(&self) -> Option<Contact> {
        self.contact.borrow().clone()
    }

    /// Reads the contact or group again and shows what depends on it.
    pub fn refresh_contact(&self) {
        let timer = self.engine.timer(self.conversation).unwrap_or(0);
        if self.is_group {
            let Ok(group) = self.engine.group(self.conversation) else { return };
            let mut notes = Vec::new();
            if group.group.left {
                notes.push(tr("You are not in this group"));
            } else {
                notes.push(trn(
                    "{count} member",
                    "{count} members",
                    u64::try_from(group.members.len().saturating_add(1)).unwrap_or(u64::MAX),
                    &[],
                ));
            }
            if timer > 0 {
                notes.push(util::disappear_note(timer));
            }
            self.title.set_title(&group.group.title);
            self.title.set_subtitle(&notes.join(" · "));
            self.request.set_visible(!group.group.accepted && !group.group.left);
            self.composer.set_visible(!group.group.left);
            if let Some(main) = self.main.upgrade() {
                main.set_title(&group.group.title);
            }
            return;
        }
        let Some(id) = self.contact.borrow().as_ref().map(|c| c.id) else { return };
        let Ok(contact) = self.engine.contact(id) else { return };
        let mut notes = Vec::new();
        if contact.blocked {
            notes.push(tr("Blocked"));
        }
        if contact.verified {
            notes.push(tr("Verified"));
        } else {
            notes.push(tr("Not verified"));
        }
        if timer > 0 {
            notes.push(util::disappear_note(timer));
        }
        self.title.set_title(&contact.name);
        self.title.set_subtitle(&notes.join(" · "));
        self.request.set_visible(!contact.accepted && !contact.blocked);
        self.composer.set_visible(!contact.blocked);
        if let Some(main) = self.main.upgrade() {
            main.set_title(&contact.name);
        }
        *self.contact.borrow_mut() = Some(contact);
    }

    /// Reads the messages again.
    pub fn reload(self: &Rc<Self>) {
        let Ok(messages) = self.engine.messages(self.conversation) else { return };
        self.list.remove_all();
        let found = self.found.borrow().clone();
        if found.as_ref().is_some_and(Vec::is_empty) {
            let none = gtk::Label::builder().label(tr("No messages match.")).margin_top(24).build();
            none.add_css_class("dim-label");
            self.list.append(&none);
        }
        for message in messages.iter().filter(|m| found.as_ref().is_none_or(|f| f.contains(&m.id))) {
            self.list.append(&self.message_row(message));
        }
        // Pictures of messages that are gone don't stay in memory.
        self.pictures.borrow_mut().retain(|id, _| messages.iter().any(|m| m.id == *id));
        // Once the new rows have a size, show the newest.
        let scroller = self.scroller.clone();
        glib::idle_add_local_once(move || {
            let adjustment = scroller.vadjustment();
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        });
    }

    /// Something about the chat or its contact changed here: show it everywhere.
    pub fn changed(self: &Rc<Self>) {
        self.refresh_contact();
        self.reload();
        if let Some(main) = self.main.upgrade() {
            main.reload();
        }
    }

    fn start_recording(self: &Rc<Self>) {
        if self.recorder.borrow().is_some() {
            return;
        }
        let recorder = match Recorder::start() {
            Ok(recorder) => recorder,
            Err(problem) => {
                self.toast(&problem);
                return;
            }
        };
        *self.recorder.borrow_mut() = Some(recorder);
        self.recording_time.set_label("0:00");
        self.composer.set_visible(false);
        self.recording_bar.set_visible(true);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            let Some(pane) = weak.upgrade() else { return glib::ControlFlow::Break };
            let (elapsed, failed) = match pane.recorder.borrow().as_ref() {
                Some(recorder) => (recorder.elapsed(), recorder.failed()),
                None => return glib::ControlFlow::Break,
            };
            if let Some(problem) = failed {
                pane.toast(&problem);
                pane.stop_recording(false);
                return glib::ControlFlow::Break;
            }
            let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            pane.recording_time.set_label(&voice::clock(millis));
            if millis >= u64::from(MAX_VOICE_MS) {
                // The longest a voice message may be: what there is goes.
                pane.stop_recording(true);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// Ends a recording, sending it if `send`.
    fn stop_recording(self: &Rc<Self>, send: bool) {
        let Some(recorder) = self.recorder.borrow_mut().take() else { return };
        self.recording_bar.set_visible(false);
        self.composer.set_visible(true);
        if !send {
            return;
        }
        let (audio, duration_ms) = match recorder.finish() {
            Ok(done) => done,
            Err(problem) => {
                self.toast(&problem);
                return;
            }
        };
        if duration_ms < 700 {
            self.toast(&tr("Too short to send."));
            return;
        }
        let file = NewFile {
            kind: AttachmentKind::Voice,
            name: "Voice message.ogg",
            mime: "audio/ogg",
            duration_ms: duration_ms.min(MAX_VOICE_MS),
            caption: "",
            reply_to: self.reply_to.get(),
        };
        match self.engine.send_file(self.conversation, &mut audio.as_slice(), file) {
            Ok(_) => {
                self.answer(None);
                self.changed();
            }
            Err(problem) => self.toast(&trf("Not sent: {problem}", &[("problem", &problem.describe())])),
        }
    }

    /// Plays or pauses a voice message. Starting one stops any other.
    fn toggle_voice(self: &Rc<Self>, message: Id, duration_ms: u32, view: &VoiceView) {
        let mut playing = self.playing.borrow_mut();
        if let Some(current) = playing.as_mut().filter(|p| p.message == message) {
            current.view = view.clone();
            if current.player.is_playing() {
                current.player.pause();
                view.show(false, current.player.position_ms(), duration_ms);
                return;
            }
            if current.player.play() {
                view.show(true, current.player.position_ms(), duration_ms);
            }
        } else {
            if let Some(previous) = playing.take() {
                previous.view.show(false, 0, previous.duration_ms);
            }
            let player = match self.engine.attachment_bytes(message, MAX_VOICE_BYTES) {
                Ok(audio) => Player::new(audio).ok().filter(Player::play),
                Err(_) => None,
            };
            let Some(player) = player else {
                drop(playing);
                self.toast(&tr("This voice message can't be played."));
                return;
            };
            view.show(true, 0, duration_ms);
            *playing = Some(Playback { message, duration_ms, player, view: view.clone() });
        }
        drop(playing);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
            let Some(pane) = weak.upgrade() else { return glib::ControlFlow::Break };
            let mut playing = pane.playing.borrow_mut();
            let Some(current) = playing.as_mut().filter(|p| p.message == message) else {
                return glib::ControlFlow::Break;
            };
            if current.player.ended() {
                current.view.show(false, 0, current.duration_ms);
                *playing = None;
                return glib::ControlFlow::Break;
            }
            let on = current.player.is_playing();
            current.view.show(on, current.player.position_ms(), current.duration_ms);
            if on { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }

    fn send(self: &Rc<Self>) {
        let buffer = self.text.buffer();
        let body = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
        if body.trim().is_empty() {
            return;
        }
        let sent = match self.reply_to.get() {
            Some(answered) => self.engine.send_reply(self.conversation, body.trim(), answered),
            None => self.engine.send_text(self.conversation, body.trim()),
        };
        match sent {
            Ok(_) => {
                buffer.set_text("");
                self.answer(None);
                self.changed();
            }
            Err(problem) => {
                if let Some(main) = self.main.upgrade() {
                    main.toast(&trf("Not sent: {problem}", &[("problem", &problem.describe())]));
                }
            }
        }
    }

    fn add_actions(self: &Rc<Self>) {
        let add = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = pane)]
                self,
                move |_, _| run(&pane)
            ));
            self.actions.add_action(&action);
        };
        add("mute", |pane| {
            let muted = pane.engine.is_muted(pane.conversation);
            match pane.engine.set_muted(pane.conversation, !muted) {
                Ok(()) if muted => pane.toast(&tr("Notifications are on for this chat.")),
                Ok(()) => pane.toast(&tr("This chat is muted.")),
                Err(problem) => pane.toast(&problem.describe()),
            }
            pane.changed();
        });
        add("info", crate::people::contact_info);
        add("verify", dialogs::safety_number);
        add("calls", |pane| {
            if let Some(contact) = pane.contact() {
                match pane.engine.set_calls_allowed(contact.id, !contact.calls) {
                    Ok(()) if contact.calls => pane.toast(&tr("Calls are off with this contact.")),
                    Ok(()) => pane.toast(&tr("Calls are on. They can call you once they turn calls on too.")),
                    Err(problem) => pane.toast(&problem.describe()),
                }
                pane.changed();
            }
        });
        add("may-wipe", |pane| {
            if let Some(contact) = pane.contact() {
                match pane.engine.set_may_wipe(contact.id, !contact.may_wipe) {
                    Ok(()) if contact.may_wipe => pane.toast(&tr("They can no longer erase this device.")),
                    Ok(()) => pane.toast(&tr("They can now erase this device from theirs, if it is ever taken.")),
                    Err(problem) => pane.toast(&problem.describe()),
                }
                pane.changed();
            }
        });
        add("wipe-them", dialogs::wipe_contact);
        add("rename", dialogs::rename);
        add("timer", dialogs::timer);
        add("block", |pane| {
            if let Some(contact) = pane.contact() {
                let _ = pane.engine.set_blocked(contact.id, !contact.blocked);
                pane.changed();
            }
        });
        add("clear", dialogs::clear_chat);
        add("delete", dialogs::delete_contact);
        add("group", dialogs::group_info);
        add("leave", dialogs::leave_group);
        add("delete-group", dialogs::delete_group);
    }
}

/// Where a file to send comes from.
pub enum Outgoing {
    /// A file the user chose. It is left as it is.
    Path(PathBuf),
    /// A recording made for sending. It is deleted once sent, or once sending fails.
    Captured(PathBuf),
    /// Bytes already in memory, such as a photo just taken.
    Bytes(Vec<u8>),
}

/// A message's text for quoting: its text, or its file's name.
fn quote_text(message: &Message) -> String {
    if message.body.is_empty() {
        message.attachment.as_ref().map(|a| a.name.clone()).unwrap_or_default()
    } else {
        message.body.clone()
    }
}

/// The largest picture shown in the chat itself. Bigger ones are offered as files.
const MAX_PICTURE_BYTES: u64 = 25 * 1024 * 1024;
/// The longest side of a picture in the chat, in pixels.
const PICTURE_SIDE: i32 = 280;
/// The most a voice message is decrypted into memory for playing.
const MAX_VOICE_BYTES: u64 = 16 * 1024 * 1024;

impl ChatPane {
    /// Lets the user pick a file to send.
    fn choose_file(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title(tr("Send a file")).modal(true).build();
        let weak = Rc::downgrade(self);
        dialog.open(self.parent().as_ref(), gio::Cancellable::NONE, move |chosen| {
            let (Some(pane), Some(path)) = (weak.upgrade(), chosen.ok().and_then(|file| file.path())) else {
                return;
            };
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (content_type, _) = gio::content_type_guess(Some(name.as_str()), None::<&[u8]>);
            let mime = gio::content_type_get_mime_type(&content_type).map(|m| m.to_string()).unwrap_or_default();
            pane.send_file(Outgoing::Path(path), name, mime);
        });
    }

    /// Encrypts and queues a file, off the UI thread. Whatever is in the box goes as its caption.
    pub fn send_file(self: &Rc<Self>, source: Outgoing, name: String, mime: String) {
        // Vector pictures are sent as files: showing one means running a renderer over a
        // stranger's input.
        let picture = mime.starts_with("image/") && mime != "image/svg+xml";
        let buffer = self.text.buffer();
        let caption = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).trim().to_owned();
        buffer.set_text("");
        let reply_to = self.reply_to.get();
        self.answer(None);
        let (engine, conversation) = (self.engine.clone(), self.conversation);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || {
                let mut reader: Box<dyn std::io::Read> = match &source {
                    Outgoing::Path(path) | Outgoing::Captured(path) => {
                        Box::new(std::fs::File::open(path).map_err(|e| e.to_string())?)
                    }
                    Outgoing::Bytes(bytes) => Box::new(std::io::Cursor::new(bytes.as_slice())),
                };
                let file = NewFile {
                    kind: if picture { AttachmentKind::Image } else { AttachmentKind::File },
                    name: &name,
                    mime: &mime,
                    duration_ms: 0,
                    caption: &caption,
                    reply_to,
                };
                let sent = engine.send_file(conversation, &mut reader, file).map_err(|e| match e {
                    EngineError::TooLarge => e.describe(),
                    other => trf("Not sent: {problem}", &[("problem", &other.describe())]),
                });
                drop(reader);
                // A capture was only ever meant to be sent: its plain copy goes either way.
                if let Outgoing::Captured(path) = &source {
                    let _ = std::fs::remove_file(path);
                }
                sent
            })
            .await;
            let Some(pane) = weak.upgrade() else { return };
            match outcome {
                Ok(Ok(_)) => pane.changed(),
                Ok(Err(problem)) => pane.toast(&problem),
                Err(_) => pane.toast(&tr("The file could not be sent.")),
            }
        });
    }

    /// Lets the user pick where to save a message's file, and decrypts it there.
    fn save_file(self: &Rc<Self>, message: Id, name: &str) {
        let warning = adw::AlertDialog::new(
            Some(&tr("Save file")),
            Some(&trf(
                "{name} will be decrypted and saved where you choose.\n\nOnce saved it is an ordinary file: other apps can read it, it is not covered by the duress wipe, and it stays on the device if NiiX is removed.",
                &[("name", name)],
            )),
        );
        warning.add_response("cancel", &tr("Cancel"));
        warning.add_response("save", &tr("Save"));
        warning.set_close_response("cancel");
        warning.set_default_response(Some("save"));
        warning.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        let name = name.to_owned();
        warning.connect_response(Some("save"), move |_, _| {
            if let Some(pane) = weak.upgrade() {
                pane.choose_where_to_save(message, &name);
            }
        });
        warning.present(self.parent().as_ref());
    }

    fn choose_where_to_save(self: &Rc<Self>, message: Id, name: &str) {
        let dialog = gtk::FileDialog::builder().title(tr("Save file")).initial_name(name).modal(true).build();
        let weak = Rc::downgrade(self);
        dialog.save(self.parent().as_ref(), gio::Cancellable::NONE, move |chosen| {
            let (Some(pane), Some(path)) = (weak.upgrade(), chosen.ok().and_then(|file| file.path())) else {
                return;
            };
            let engine = pane.engine.clone();
            let weak = Rc::downgrade(&pane);
            glib::spawn_future_local(async move {
                let saved = gio::spawn_blocking(move || {
                    let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
                    engine.save_attachment(message, &mut out).map_err(|e| {
                        // Nothing half-written is left where the user asked for a file.
                        let _ = std::fs::remove_file(&path);
                        e.to_string()
                    })
                })
                .await;
                if let Some(pane) = weak.upgrade() {
                    pane.toast(&match saved {
                        Ok(Ok(_)) => tr("Saved."),
                        _ => tr("The file could not be saved."),
                    });
                }
            });
        });
    }

    /// A short message at the bottom of the window.
    pub fn toast(&self, text: &str) {
        if let Some(main) = self.main.upgrade() {
            main.toast(text);
        }
    }

    /// True if pictures are blurred until clicked.
    fn blur_previews(&self) -> bool {
        self.main.upgrade().and_then(|m| m.shell.upgrade()).is_none_or(|s| s.app.prefs().blur_previews)
    }

    /// Starts answering a message, or stops (`None`).
    fn answer(&self, message: Option<&Message>) {
        self.reply_to.set(message.map(|m| m.id));
        self.reply_bar.set_visible(message.is_some());
        if let Some(message) = message {
            let who = if message.outgoing { tr("You") } else { message.sender_name.clone().unwrap_or_default() };
            self.reply_label
                .set_label(&trf("Answering {name}: {text}", &[("name", &who), ("text", &quote_text(message))]));
            self.text.grab_focus();
        }
    }

    /// What a message can be done with, from its menu.
    fn message_menu(self: &Rc<Self>, message: &Message, anchor: &gtk::Widget, x: f64, y: f64) {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&column).has_arrow(false).build();
        popover.set_parent(anchor);
        // The cast cannot truncate in practice: the point is inside the widget.
        #[allow(clippy::cast_possible_truncation)]
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        let item = |label: String, run: Box<dyn Fn()>| {
            let button = gtk::Button::builder().label(label).build();
            button.add_css_class("flat");
            if let Some(child) = button.child().and_downcast::<gtk::Label>() {
                child.set_xalign(0.0);
            }
            let popover = popover.clone();
            button.connect_clicked(move |_| {
                popover.popdown();
                run();
            });
            column.append(&button);
        };
        let failed = message.outgoing && message.state == MessageState::Failed && message.attachment.is_none();
        let me = Rc::downgrade(self);
        let id = message.id;
        if failed {
            let me = me.clone();
            item(
                tr("Send again"),
                Box::new(move || {
                    if let Some(pane) = me.upgrade() {
                        if let Err(problem) = pane.engine.send_again(id) {
                            pane.toast(&problem.describe());
                        }
                        pane.changed();
                    }
                }),
            );
        }
        if !self.composer.is_visible() {
            // Nothing can be written here: no answering.
        } else {
            let (me, shown) = (me.clone(), message.clone());
            item(
                tr("Reply"),
                Box::new(move || {
                    if let Some(pane) = me.upgrade() {
                        pane.answer(Some(&shown));
                    }
                }),
            );
        }
        if !message.body.is_empty() {
            let body = message.body.clone();
            let anchor = anchor.clone();
            item(tr("Copy"), Box::new(move || anchor.clipboard().set_text(&body)));
        }
        {
            let me = me.clone();
            item(
                tr("Delete for me"),
                Box::new(move || {
                    if let Some(pane) = me.upgrade() {
                        if let Err(problem) = pane.engine.delete_message(id) {
                            pane.toast(&problem.describe());
                        }
                        pane.changed();
                    }
                }),
            );
        }
        if message.outgoing {
            item(
                tr("Delete for everyone"),
                Box::new(move || {
                    if let Some(pane) = me.upgrade() {
                        if let Err(problem) = pane.engine.delete_for_everyone(id) {
                            pane.toast(&problem.describe());
                        }
                        pane.changed();
                    }
                }),
            );
        }
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    }

    /// Shows a picture as big as the screen allows, until closed.
    fn view_picture(&self, texture: &gdk::Texture) {
        let picture = gtk::Picture::for_paintable(texture);
        picture.set_content_fit(gtk::ContentFit::Contain);
        let header = adw::HeaderBar::new();
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(&picture));
        let window = adw::Window::builder()
            .content(&root)
            .default_width(texture.width().clamp(320, 1600))
            .default_height(texture.height().clamp(240, 1000))
            .modal(true)
            .build();
        window.set_transient_for(self.parent().as_ref());
        let keys = gtk::EventControllerKey::new();
        let closing = window.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                closing.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);
        window.present();
    }

    /// The picture a message carries, decrypted once and kept while the chat is open.
    fn picture(&self, message: Id, file: &Attachment) -> Option<gdk::Texture> {
        if let Some(known) = self.pictures.borrow().get(&message) {
            return Some(known.clone());
        }
        if file.kind != AttachmentKind::Image || file.state != AttachmentState::Here {
            return None;
        }
        let bytes = self.engine.attachment_bytes(message, MAX_PICTURE_BYTES).ok()?;
        let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()?;
        self.pictures.borrow_mut().insert(message, texture.clone());
        Some(texture)
    }

    /// What shows a message's file: the picture itself, or its name and size, and a way to save it.
    fn voice_widget(self: &Rc<Self>, message: &Message, file: &Attachment) -> gtk::Box {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
        column.set_size_request(240, -1);
        let length = voice::clock(u64::from(file.duration_ms));
        match file.state {
            AttachmentState::Here => {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let view = VoiceView {
                    button: gtk::Button::builder().valign(gtk::Align::Center).build(),
                    bar: gtk::ProgressBar::builder().hexpand(true).valign(gtk::Align::Center).build(),
                    time: gtk::Label::builder().width_chars(5).xalign(1.0).build(),
                };
                view.button.add_css_class("circular");
                view.time.add_css_class("numeric");
                line.append(&view.button);
                line.append(&view.bar);
                line.append(&view.time);
                column.append(&line);
                // A list reload while it plays: this row takes over showing it.
                match self.playing.borrow_mut().as_mut().filter(|p| p.message == message.id) {
                    Some(current) => {
                        current.view = view.clone();
                        view.show(current.player.is_playing(), current.player.position_ms(), file.duration_ms);
                    }
                    None => view.show(false, 0, file.duration_ms),
                }
                let (id, duration_ms) = (message.id, file.duration_ms);
                let shown = view.clone();
                view.button.connect_clicked(glib::clone!(
                    #[weak(rename_to = pane)]
                    self,
                    move |_| pane.toggle_voice(id, duration_ms, &shown)
                ));
            }
            AttachmentState::Transferring => {
                let label = gtk::Label::builder()
                    .label(trf("Voice message · {length} · on its way", &[("length", &length)]))
                    .xalign(0.0)
                    .build();
                label.add_css_class("meta");
                column.append(&label);
            }
            AttachmentState::Unavailable => {
                let label = gtk::Label::builder()
                    .label(tr("Voice message not received. Ask them to send it again."))
                    .xalign(0.0)
                    .build();
                label.add_css_class("meta");
                column.append(&label);
            }
        }
        column
    }

    fn attachment_widget(self: &Rc<Self>, message: &Message, file: &Attachment) -> gtk::Box {
        if file.kind == AttachmentKind::Voice {
            return self.voice_widget(message, file);
        }
        let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
        if let Some(texture) = self.picture(message.id, file) {
            let longest = texture.width().max(texture.height()).max(1);
            let scale = f64::from(PICTURE_SIDE.min(longest)) / f64::from(longest);
            // The casts cannot truncate: both results are at most PICTURE_SIDE.
            #[allow(clippy::cast_possible_truncation)]
            let (width, height) = (
                (f64::from(texture.width()) * scale).round() as i32,
                (f64::from(texture.height()) * scale).round() as i32,
            );
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_content_fit(gtk::ContentFit::Contain);
            picture.set_can_shrink(true);
            picture.set_size_request(width.max(1), height.max(1));
            picture.set_halign(gtk::Align::Start);
            picture.set_cursor_from_name(Some("pointer"));
            let hidden = self.blur_previews() && !self.revealed.borrow().contains(&message.id);
            let frame = gtk::Overlay::builder().child(&picture).halign(gtk::Align::Start).build();
            frame.set_overflow(gtk::Overflow::Hidden);
            let hint = gtk::Label::builder()
                .label(tr("Click to show"))
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .visible(hidden)
                .can_target(false)
                .build();
            hint.add_css_class("blur-hint");
            frame.add_overlay(&hint);
            if hidden {
                picture.add_css_class("blurred");
            }
            // A click shows a blurred picture; on a shown one, opens it big.
            let click = gtk::GestureClick::new();
            let id = message.id;
            click.connect_released(glib::clone!(
                #[weak(rename_to = pane)]
                self,
                #[weak]
                picture,
                #[weak]
                hint,
                move |_, _, _, _| {
                    if picture.has_css_class("blurred") {
                        picture.remove_css_class("blurred");
                        hint.set_visible(false);
                        pane.revealed.borrow_mut().insert(id);
                    } else if let Some(texture) = pane.pictures.borrow().get(&id).cloned() {
                        pane.view_picture(&texture);
                    }
                }
            ));
            picture.add_controller(click);
            column.append(&frame);
        } else {
            let name = gtk::Label::builder()
                .label(&file.name)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .max_width_chars(36)
                .build();
            name.add_css_class("heading");
            column.append(&name);
        }
        let status = match file.state {
            AttachmentState::Here => util::human_size(file.size),
            AttachmentState::Transferring => trf("{size} · on its way", &[("size", &util::human_size(file.size))]),
            AttachmentState::Unavailable => tr("Not received. Ask them to send it again."),
        };
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let status = gtk::Label::builder().label(&status).xalign(0.0).hexpand(true).build();
        status.add_css_class("meta");
        line.append(&status);
        if file.state == AttachmentState::Here && crate::media::playable(&file.mime) {
            let play =
                gtk::Button::builder().icon_name("media-playback-start-symbolic").tooltip_text(tr("Play")).build();
            play.add_css_class("flat");
            let (id, name) = (message.id, file.name.clone());
            play.connect_clicked(glib::clone!(
                #[weak(rename_to = pane)]
                self,
                move |_| crate::media::play(&pane, id, &name)
            ));
            line.append(&play);
        }
        if file.state == AttachmentState::Here {
            let save = gtk::Button::with_label(&tr("Save…"));
            save.add_css_class("flat");
            let (id, name) = (message.id, file.name.clone());
            save.connect_clicked(glib::clone!(
                #[weak(rename_to = pane)]
                self,
                move |_| pane.save_file(id, &name)
            ));
            line.append(&save);
        }
        column.append(&line);
        column
    }

    fn message_row(self: &Rc<Self>, message: &Message) -> gtk::ListBoxRow {
        if let Some(notice) = &message.notice {
            let line = gtk::Label::builder()
                .label(util::notice_text(notice, if message.outgoing { None } else { message.sender_name.as_deref() }))
                .wrap(true)
                .justify(gtk::Justification::Center)
                .halign(gtk::Align::Center)
                .build();
            line.add_css_class("notice");
            return gtk::ListBoxRow::builder()
                .child(&line)
                .activatable(false)
                .selectable(false)
                .margin_top(6)
                .margin_bottom(6)
                .build();
        }
        let state = match (message.outgoing, message.state) {
            (true, MessageState::Queued) => Some(tr("waiting")),
            (true, MessageState::Sent) => Some(tr("sent")),
            (true, MessageState::Read) => Some(tr("read")),
            (true, MessageState::Failed) => Some(tr("not delivered")),
            (true, MessageState::Relayed) => Some(tr("sent via relay")),
            _ => None,
        };
        let time = util::friendly_time(message.sent_at);
        let meta = gtk::Label::builder()
            .label(state.map_or_else(|| time.clone(), |state| format!("{time} · {state}")))
            .xalign(1.0)
            .build();
        meta.add_css_class("meta");
        let bubble = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .halign(if message.outgoing { gtk::Align::End } else { gtk::Align::Start })
            .build();
        bubble.add_css_class("bubble");
        bubble.add_css_class(if message.outgoing { "outgoing" } else { "incoming" });
        if self.is_group
            && !message.outgoing
            && let Some(sender) = &message.sender_name
        {
            let name =
                gtk::Label::builder().label(sender).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
            name.add_css_class("sender");
            bubble.append(&name);
        }
        if let Some(quoted) = &message.reply {
            let who = match (&quoted.sender_name, quoted.id) {
                (_, None) => String::new(),
                (None, Some(_)) => tr("You"),
                (Some(name), Some(_)) => name.clone(),
            };
            let shown =
                if quoted.id.is_none() { tr("A message that isn't here any more") } else { quoted.body.clone() };
            let quote = gtk::Box::new(gtk::Orientation::Vertical, 0);
            quote.add_css_class("quote");
            if !who.is_empty() {
                let name = gtk::Label::builder().label(&who).xalign(0.0).build();
                name.add_css_class("sender");
                quote.append(&name);
            }
            let text = gtk::Label::builder()
                .label(&shown)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .lines(2)
                .wrap(true)
                .max_width_chars(50)
                .build();
            quote.append(&text);
            bubble.append(&quote);
        }
        if let Some(file) = &message.attachment {
            bubble.append(&self.attachment_widget(message, file));
        }
        if !message.body.is_empty() {
            let text = gtk::Label::builder()
                .label(&message.body)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .xalign(0.0)
                .selectable(true)
                .max_width_chars(60)
                .build();
            bubble.append(&text);
        }
        bubble.append(&meta);
        // Right click, or a long press, opens the message's menu.
        let menu = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let shown = message.clone();
        menu.connect_pressed(glib::clone!(
            #[weak(rename_to = pane)]
            self,
            #[weak]
            bubble,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                pane.message_menu(&shown, bubble.upcast_ref(), x, y);
            }
        ));
        bubble.add_controller(menu);
        let press = gtk::GestureLongPress::new();
        let shown = message.clone();
        press.connect_pressed(glib::clone!(
            #[weak(rename_to = pane)]
            self,
            #[weak]
            bubble,
            move |_, x, y| pane.message_menu(&shown, bubble.upcast_ref(), x, y)
        ));
        bubble.add_controller(press);
        gtk::ListBoxRow::builder()
            .child(&bubble)
            .activatable(false)
            .selectable(false)
            .margin_top(3)
            .margin_bottom(3)
            .margin_start(12)
            .margin_end(12)
            .build()
    }
}
