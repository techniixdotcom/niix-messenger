//! One conversation: its messages, and the composer for text, files and voice messages. Incoming
//! messages stay hidden until clicked while "Hide messages until tapped" is on (the default), as
//! on the phone, and a message's actions are on right-click or a long press.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use niix_app::NiixEngine;
use niix_app::core::engine::{MAX_ATTACHMENT_BYTES, MAX_VOICE_MS, NewFile};
use niix_app::core::store::{Attachment, AttachmentKind, AttachmentState, Chat, Id, Message, MessageState};
use niix_app::i18n::tr;
use niix_app::messages::Describe;

use crate::conversation_actions::{ConversationActions, State};
use crate::res::{plural, s, sf};
use crate::shell::Shell;
use crate::ui::{MenuItem, hbox, margins, popover_menu, toast, vbox, wrapping_label};
use crate::voice::{Player, Recorder};

/// A recording stops and is sent at this length.
const MAX_RECORDING: Duration = Duration::from_millis(MAX_VOICE_MS as u64);
/// Pictures shown in the chat are read into memory up to this size.
const MAX_INLINE_IMAGE: u64 = 20 * 1024 * 1024;
/// Voice messages are read into memory up to this size: fifteen minutes of Opus is far less.
const MAX_VOICE_BYTES: u64 = 16 * 1024 * 1024;

/// A file on its way out.
pub enum Outgoing {
    /// A file the user chose. It is left as it is.
    Path(PathBuf),
    /// A recording made for sending. It is deleted once sent, or once sending fails.
    Captured(PathBuf),
    /// Bytes already in memory, such as a photo just taken.
    Bytes(Vec<u8>),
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
        self.time.set_label(&crate::voice::clock(shown));
    }
}

thread_local! {
    /// Incoming messages clicked to reveal while hiding is on. Forgotten when NiiX locks.
    static REVEALED: RefCell<std::collections::HashSet<Id>> = RefCell::new(std::collections::HashSet::new());
}

/// Forgets which messages were revealed: hidden again next time.
pub fn forget_revealed() {
    REVEALED.with(|r| r.borrow_mut().clear());
}

fn is_revealed(message: Id) -> bool {
    REVEALED.with(|r| r.borrow().contains(&message))
}

type TitleListener = Box<dyn Fn(&str)>;
type PageAction = Box<dyn Fn(&Rc<ChatPage>)>;

/// One chat on screen.
pub struct ChatPage {
    /// The chat shown.
    pub conversation: Id,
    engine: NiixEngine,
    app: std::sync::Arc<niix_app::App>,
    window: gtk::Window,
    view: adw::ToolbarView,
    window_title: adw::WindowTitle,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    request_bar: gtk::Box,
    reply_bar: gtk::Box,
    reply_label: gtk::Label,
    input: gtk::TextView,
    send_button: gtk::Button,
    voice_button: gtk::Button,
    recording_label: gtk::Label,
    menu: gio::Menu,
    actions: gio::SimpleActionGroup,
    ops: RefCell<Option<Rc<ConversationActions>>>,
    on_gone: Rc<dyn Fn()>,
    on_title: RefCell<Option<TitleListener>>,
    reply_to: RefCell<Option<Message>>,
    recorder: RefCell<Option<Recorder>>,
    composer: RefCell<Option<gtk::Box>>,
    call_button: gtk::Button,
    search_bar: gtk::SearchBar,
    /// While searching, the messages that match; `None` shows them all.
    found: RefCell<Option<Vec<Id>>>,
    /// The voice message being played, kept across reloads of the list so it plays on.
    playing: RefCell<Option<Playback>>,
    /// Pictures already decrypted for this chat, so reloading the list doesn't decrypt again.
    pictures: RefCell<HashMap<Id, gdk::Texture>>,
    temp_files: RefCell<Vec<PathBuf>>,
    rendered: RefCell<Option<String>>,
    first_load: Cell<bool>,
    blur: Cell<bool>,
    disposed: Cell<bool>,
}

impl ChatPage {
    pub fn new(shell: &Rc<Shell>, engine: NiixEngine, conversation: Id, on_gone: impl Fn() + 'static) -> Rc<Self> {
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let window_title = adw::WindowTitle::new("", "");
        header.set_title_widget(Some(&window_title));
        let menu = gio::Menu::new();
        let menu_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .tooltip_text(s("menu_more"))
            .build();
        header.pack_end(&menu_button);
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(tr("Search in this chat"))
            .build();
        header.pack_end(&search_button);
        let call_button = gtk::Button::builder()
            .icon_name("call-start-symbolic")
            .tooltip_text(s("menu_voice_call"))
            .visible(false)
            .build();
        header.pack_end(&call_button);
        view.add_top_bar(&header);
        let search_entry = gtk::SearchEntry::builder().hexpand(true).build();
        let search_bar = gtk::SearchBar::builder().child(&search_entry).show_close_button(true).build();
        search_bar.connect_entry(&search_entry);
        search_button.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().build();
        view.add_top_bar(&search_bar);
        let request_bar = hbox(8);
        request_bar.set_visible(false);
        margins(&request_bar, 6, 12);
        view.add_top_bar(&request_bar);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("background");
        margins(&list, 8, 12);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&list)
            .vexpand(true)
            .build();
        view.set_content(Some(&scroller));

        let page = Rc::new(Self {
            conversation,
            engine,
            app: std::sync::Arc::clone(&shell.app),
            window: shell.window.clone().upcast(),
            view,
            window_title,
            list,
            scroller,
            request_bar,
            reply_bar: hbox(8),
            reply_label: gtk::Label::new(None),
            input: gtk::TextView::new(),
            send_button: gtk::Button::from_icon_name("go-up-symbolic"),
            voice_button: gtk::Button::from_icon_name("audio-input-microphone-symbolic"),
            recording_label: gtk::Label::new(None),
            menu,
            actions: gio::SimpleActionGroup::new(),
            ops: RefCell::new(None),
            on_gone: Rc::new(on_gone),
            on_title: RefCell::new(None),
            reply_to: RefCell::new(None),
            recorder: RefCell::new(None),
            composer: RefCell::new(None),
            call_button,
            search_bar,
            found: RefCell::new(None),
            playing: RefCell::new(None),
            pictures: RefCell::new(HashMap::new()),
            temp_files: RefCell::new(Vec::new()),
            rendered: RefCell::new(None),
            first_load: Cell::new(true),
            blur: Cell::new(true),
            disposed: Cell::new(false),
        });
        let composer = page.composer();
        page.view.add_bottom_bar(&composer);
        *page.composer.borrow_mut() = Some(composer);
        let weak = Rc::downgrade(&page);
        search_entry.connect_search_changed(move |entry| {
            let Some(page) = weak.upgrade() else { return };
            let query = entry.text();
            let found = if query.trim().is_empty() {
                None
            } else {
                Some(page.engine.search(page.conversation, &query).unwrap_or_default())
            };
            *page.found.borrow_mut() = found;
            page.rendered.borrow_mut().take();
            page.reload();
        });
        let weak = Rc::downgrade(&page);
        page.search_bar.connect_search_mode_enabled_notify(move |bar| {
            let Some(page) = weak.upgrade() else { return };
            if !bar.is_search_mode() && page.found.replace(None).is_some() {
                page.rendered.borrow_mut().take();
                page.reload();
            }
        });
        let weak = Rc::downgrade(&page);
        page.call_button.connect_clicked(move |_| {
            let Some(page) = weak.upgrade() else { return };
            let ops = page.ops.borrow().clone();
            if let Some(ops) = ops
                && let Some(state) = ops.load()
            {
                ops.place_call(&state);
            }
        });
        page.view.insert_action_group("chat", Some(&page.actions));
        page.make_ops();
        page.build_actions();
        page.reload();
        let _ = page.engine.mark_read(conversation);
        page
    }

    pub fn widget(&self) -> gtk::Widget {
        self.view.clone().upcast()
    }

    /// Told the chat's title whenever it changes.
    pub fn set_on_title(&self, on_title: impl Fn(&str) + 'static) {
        *self.on_title.borrow_mut() = Some(Box::new(on_title));
    }

    fn make_ops(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let on_changed: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(page) = weak.upgrade() {
                page.reload();
            }
        });
        let gone = Rc::clone(&self.on_gone);
        let on_gone: Rc<dyn Fn()> = Rc::new(move || gone());
        *self.ops.borrow_mut() =
            Some(ConversationActions::new(self.engine.clone(), self.conversation, &self.view, on_changed, on_gone));
    }

    /// Stops what this page has going, before another replaces it.
    pub fn dispose(&self) {
        if self.disposed.replace(true) {
            return;
        }
        self.recorder.borrow_mut().take();
        self.playing.borrow_mut().take();
        self.pictures.borrow_mut().clear();
        for path in self.temp_files.borrow_mut().drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn composer(self: &Rc<Self>) -> gtk::Box {
        let column = vbox(4);
        column.add_css_class("composer");
        self.reply_bar.set_visible(false);
        self.reply_label.add_css_class("bubble-quote");
        self.reply_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        self.reply_label.set_hexpand(true);
        self.reply_label.set_xalign(0.0);
        let cancel_reply = gtk::Button::from_icon_name("window-close-symbolic");
        cancel_reply.add_css_class("flat");
        let weak = Rc::downgrade(self);
        cancel_reply.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.set_reply(None);
            }
        });
        self.reply_bar.append(&self.reply_label);
        self.reply_bar.append(&cancel_reply);
        column.append(&self.reply_bar);

        let row = hbox(6);
        let attach = gtk::Button::from_icon_name("mail-attachment-symbolic");
        attach.add_css_class("flat");
        attach.set_tooltip_text(Some(&s("attach")));
        attach.set_valign(gtk::Align::End);
        let weak = Rc::downgrade(self);
        attach.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.choose_file();
            }
        });
        let camera = gtk::Button::from_icon_name("camera-photo-symbolic");
        camera.add_css_class("flat");
        camera.set_tooltip_text(Some(&tr("Take a photo or video")));
        camera.set_valign(gtk::Align::End);
        let weak = Rc::downgrade(self);
        camera.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.open_camera();
            }
        });
        self.voice_button.add_css_class("flat");
        self.voice_button.set_tooltip_text(Some(&s("attach_audio")));
        self.voice_button.set_valign(gtk::Align::End);
        let weak = Rc::downgrade(self);
        self.voice_button.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.toggle_recording();
            }
        });

        self.input.set_wrap_mode(gtk::WrapMode::WordChar);
        self.input.set_accepts_tab(false);
        self.input.set_top_margin(6);
        self.input.set_bottom_margin(6);
        self.input.set_left_margin(4);
        self.input.set_right_margin(4);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(page) = weak.upgrade() else { return glib::Propagation::Proceed };
            let enter = key == gdk::Key::Return || key == gdk::Key::KP_Enter;
            if enter && !state.contains(gdk::ModifierType::SHIFT_MASK) {
                page.send();
                glib::Propagation::Stop
            } else if key == gdk::Key::Escape && page.reply_to.borrow().is_some() {
                page.set_reply(None);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.input.add_controller(keys);
        let input_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&self.input)
            .propagate_natural_height(true)
            .max_content_height(160)
            .hexpand(true)
            .build();
        let frame = hbox(0);
        frame.add_css_class("composer-frame");
        frame.set_hexpand(true);
        frame.append(&input_scroll);
        self.recording_label.set_visible(false);
        self.recording_label.set_hexpand(true);
        self.recording_label.set_xalign(0.0);
        self.recording_label.add_css_class("danger");
        frame.append(&self.recording_label);

        self.send_button.add_css_class("suggested-action");
        self.send_button.add_css_class("circular");
        self.send_button.set_tooltip_text(Some(&s("chat_send")));
        self.send_button.set_valign(gtk::Align::End);
        let weak = Rc::downgrade(self);
        self.send_button.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.send();
            }
        });
        row.append(&attach);
        row.append(&camera);
        row.append(&frame);
        row.append(&self.voice_button);
        row.append(&self.send_button);
        column.append(&row);
        column
    }

    fn build_actions(self: &Rc<Self>) {
        let action = |name: &str, run: fn(&Rc<ConversationActions>, &State)| {
            let a = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            // Each acts on the chat as it is when chosen, not as it was when the menu was built.
            a.connect_activate(move |_, _| {
                let Some(page) = weak.upgrade() else { return };
                if page.disposed.get() {
                    return;
                }
                let ops = page.ops.borrow().clone();
                if let Some(ops) = ops
                    && let Some(state) = ops.load()
                {
                    run(&ops, &state);
                }
            });
            self.actions.add_action(&a);
        };
        action("info", ConversationActions::open_info);
        action("rename", ConversationActions::rename);
        action("safety", |ops, _| ops.safety_number());
        action("timer", |ops, _| ops.choose_timer());
        action("mute", ConversationActions::toggle_mute);
        action("call", ConversationActions::place_call);
        action("calls-allowed", ConversationActions::toggle_calls_allowed);
        action("block", ConversationActions::toggle_block);
        action("delete", ConversationActions::delete);
        action("clear", ConversationActions::clear_messages);
        action("leave", ConversationActions::leave_group);
        action("delete-contact", ConversationActions::delete_contact);
    }

    fn rebuild_menu(&self, state: &State) {
        self.menu.remove_all();
        let group = state.group();
        if !group && !state.blocked() {
            self.menu.append(Some(&s("menu_voice_call")), Some("chat.call"));
            self.menu.append(
                Some(&s(if state.calls_allowed_by_me() { "menu_calls_stop" } else { "menu_calls_allow" })),
                Some("chat.calls-allowed"),
            );
        }
        self.menu.append(Some(&s(if group { "menu_group_info" } else { "contact_profile_title" })), Some("chat.info"));
        self.menu.append(Some(&s("menu_rename")), Some("chat.rename"));
        if !group {
            self.menu.append(Some(&s("action_safety_number")), Some("chat.safety"));
        }
        self.menu.append(Some(&s("menu_disappearing")), Some("chat.timer"));
        self.menu.append(
            Some(&s(if state.muted() { "conversation_unmute" } else { "conversation_mute" })),
            Some("chat.mute"),
        );
        if !group {
            self.menu.append(Some(&s(if state.blocked() { "menu_unblock" } else { "menu_block" })), Some("chat.block"));
        }
        if group {
            self.menu.append(Some(&tr("Clear messages")), Some("chat.clear"));
            if !state.chat.left {
                self.menu.append(Some(&tr("Leave group")), Some("chat.leave"));
            }
        } else {
            self.menu.append(Some(&tr("Delete contact")), Some("chat.delete-contact"));
        }
        self.menu.append(Some(&s("action_delete")), Some("chat.delete"));
    }

    /// Reads the chat again and shows it, if anything on screen changed.
    pub fn reload(self: &Rc<Self>) {
        if self.disposed.get() {
            return;
        }
        let ops = self.ops.borrow().clone();
        let Some(state) = ops.and_then(|ops| ops.load()) else {
            (self.on_gone)();
            return;
        };
        let Ok(messages) = self.engine.messages(self.conversation) else {
            (self.on_gone)();
            return;
        };
        self.blur.set(self.app.prefs().blur_previews);
        // What arrives while the chat is open in front of the user has been seen.
        if state.chat.unread > 0 && self.window.is_active() && self.view.is_mapped() {
            let _ = self.engine.mark_read(self.conversation);
        }
        self.render(&state, &messages);
    }

    /// Everything a row shows, so a change that alters nothing on screen doesn't rebuild the list.
    fn signature(&self, state: &State, messages: &[Message]) -> String {
        let contact = state.chat.contact.as_ref();
        let mut out = format!(
            "{}|{}|{}|{}|{}|{}|{:?}|{:?}|{}|{}|{:?}",
            state.chat.title,
            state.chat.disappear_secs,
            state.chat.accepted,
            self.blur.get(),
            state.blocked(),
            state.muted(),
            state.calls,
            contact.map(|c| (c.verified, c.accepted)),
            state.chat.left,
            state.chat.members,
            self.found.borrow()
        );
        for m in messages {
            out.push_str(&format!(
                "\n{}{:?}{:?}{}{}{:?}",
                m.id,
                m.state,
                m.expires_at,
                is_revealed(m.id),
                m.body.len(),
                m.attachment.as_ref().map(|a| a.state)
            ));
        }
        out
    }

    fn render(self: &Rc<Self>, state: &State, messages: &[Message]) {
        let signature = self.signature(state, messages);
        if self.rendered.borrow().as_deref() == Some(signature.as_str()) {
            return;
        }
        *self.rendered.borrow_mut() = Some(signature);
        let group = state.group();
        self.window_title.set_title(&state.chat.title);
        self.window_title.set_subtitle(&status_line(state));
        // Nothing can be written to someone blocked, or to a group this device has left.
        if let Some(composer) = self.composer.borrow().as_ref() {
            composer.set_visible(!state.blocked() && !state.chat.left);
        }
        self.call_button.set_visible(!group && !state.blocked());
        if let Some(on_title) = self.on_title.borrow().as_ref() {
            on_title(&state.chat.title);
        }
        self.rebuild_menu(state);
        self.render_request_bar(&state.chat);

        let adjustment = self.scroller.vadjustment();
        let at_bottom =
            self.first_load.get() || adjustment.value() + adjustment.page_size() >= adjustment.upper() - 48.0;
        let by_id: HashMap<Id, &Message> = messages.iter().map(|m| (m.id, m)).collect();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let found = self.found.borrow().clone();
        if found.as_ref().is_some_and(Vec::is_empty) {
            let none = wrapping_label(&tr("No messages match."), &["dim-label"]);
            none.set_halign(gtk::Align::Center);
            margins(&none, 24, 24);
            self.list.append(&none);
        }
        // Pictures of messages that are gone don't stay in memory.
        self.pictures.borrow_mut().retain(|id, _| by_id.contains_key(id));
        if messages.is_empty() {
            let empty = wrapping_label(&s("no_messages"), &["dim-label"]);
            empty.set_halign(gtk::Align::Center);
            empty.set_justify(gtk::Justification::Center);
            margins(&empty, 24, 24);
            self.list.append(&empty);
        }
        let mut last_day: Option<(i32, i32)> = None;
        for m in messages.iter().filter(|m| found.as_ref().is_none_or(|f| f.contains(&m.id))) {
            let Ok(when) = glib::DateTime::from_unix_local(m.sent_at.div_euclid(1000)) else { continue };
            let day = (when.year(), when.day_of_year());
            if last_day != Some(day) {
                last_day = Some(day);
                self.list.append(&day_divider(&when));
            }
            self.list.append(&self.message_row(m, &by_id, group));
        }
        if at_bottom {
            self.scroll_to_bottom();
        }
        self.first_load.set(false);
    }

    fn render_request_bar(self: &Rc<Self>, chat: &Chat) {
        crate::ui::clear(&self.request_bar);
        let pending = !chat.accepted && !chat.left && !chat.contact.as_ref().is_some_and(|c| c.blocked);
        self.request_bar.set_visible(pending);
        if !pending {
            return;
        }
        if chat.is_group() {
            self.render_group_invite();
            return;
        }
        let Some(contact) = chat.contact.as_ref().map(|c| c.id) else { return };
        let text = wrapping_label(&s("desktop_request_banner"), &[]);
        text.set_hexpand(true);
        let accept = gtk::Button::with_label(&s("request_accept"));
        accept.add_css_class("suggested-action");
        accept.set_valign(gtk::Align::Center);
        let block = gtk::Button::with_label(&s("request_block"));
        block.add_css_class("destructive-action");
        block.set_valign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        accept.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                let _ = page.engine.accept_contact(contact);
                page.reload();
            }
        });
        let weak = Rc::downgrade(self);
        block.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                let _ = page.engine.set_blocked(contact, true);
                (page.on_gone)();
            }
        });
        self.request_bar.append(&text);
        self.request_bar.append(&accept);
        self.request_bar.append(&block);
    }

    /// A group someone new added this device to: join it, or leave and delete it.
    fn render_group_invite(self: &Rc<Self>) {
        let text = wrapping_label(&tr("Someone new added you to this group."), &[]);
        text.set_hexpand(true);
        let accept = gtk::Button::with_label(&s("request_accept"));
        accept.add_css_class("suggested-action");
        accept.set_valign(gtk::Align::Center);
        let delete = gtk::Button::with_label(&s("action_delete"));
        delete.add_css_class("destructive-action");
        delete.set_valign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        accept.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                if let Err(problem) = page.engine.accept_group(page.conversation) {
                    toast(&problem.describe());
                }
                page.reload();
            }
        });
        let weak = Rc::downgrade(self);
        delete.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                if let Err(problem) = page.engine.delete_group(page.conversation) {
                    toast(&problem.describe());
                }
                (page.on_gone)();
            }
        });
        self.request_bar.append(&text);
        self.request_bar.append(&accept);
        self.request_bar.append(&delete);
    }

    fn scroll_to_bottom(&self) {
        let adjustment = self.scroller.vadjustment();
        let again = adjustment.clone();
        glib::idle_add_local_once(move || adjustment.set_value(adjustment.upper() - adjustment.page_size()));
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            again.set_value(again.upper() - again.page_size());
        });
    }

    fn is_hidden(&self, m: &Message) -> bool {
        self.blur.get() && !m.outgoing && m.notice.is_none() && !is_revealed(m.id)
    }

    fn message_row(self: &Rc<Self>, m: &Message, by_id: &HashMap<Id, &Message>, group: bool) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_activatable(false);
        if let Some(notice) = &m.notice {
            let by = if m.outgoing { None } else { m.sender_name.as_deref() };
            let label = wrapping_label(&crate::util::notice_text(notice, by), &["dim-label", "caption"]);
            label.set_halign(gtk::Align::Center);
            label.set_justify(gtk::Justification::Center);
            margins(&label, 4, 24);
            row.set_child(Some(&label));
            return row;
        }
        let outgoing = m.outgoing;
        let bubble = vbox(4);
        bubble.add_css_class("bubble");
        bubble.add_css_class(if outgoing { "outgoing" } else { "incoming" });
        bubble.set_halign(if outgoing { gtk::Align::End } else { gtk::Align::Start });
        bubble.set_margin_start(if outgoing { 64 } else { 0 });
        bubble.set_margin_end(if outgoing { 0 } else { 64 });
        bubble.set_margin_top(3);
        bubble.set_margin_bottom(3);
        if group && !outgoing {
            let sender = gtk::Label::new(Some(m.sender_name.as_deref().unwrap_or_default()));
            sender.add_css_class("bubble-sender");
            sender.set_xalign(0.0);
            bubble.append(&sender);
        }
        if let Some(quoted) = &m.reply {
            let original = quoted.id.and_then(|id| by_id.get(&id).copied());
            let text = match (quoted.id, original) {
                (None, _) => s("reply_original_unavailable"),
                (Some(_), Some(original)) if self.is_hidden(original) => s("message_tap_to_reveal"),
                (Some(_), Some(original)) if original.attachment.is_some() && original.body.is_empty() => {
                    s("attachment_label")
                }
                _ if quoted.body.is_empty() => s("attachment_label"),
                _ => quoted.body.clone(),
            };
            let quote = wrapping_label(&text, &["bubble-quote"]);
            quote.set_lines(3);
            quote.set_ellipsize(gtk::pango::EllipsizeMode::End);
            bubble.append(&quote);
        }
        let hidden = self.is_hidden(m);
        if hidden {
            let reveal = gtk::Button::with_label(&s("message_tap_to_reveal"));
            reveal.add_css_class("flat");
            let (weak, id) = (Rc::downgrade(self), m.id);
            reveal.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.reveal(id);
                }
            });
            bubble.append(&reveal);
        } else if let Some(attachment) = &m.attachment {
            bubble.append(&self.attachment_widget(m, attachment));
            if !m.body.is_empty() {
                let caption = wrapping_label(&m.body, &[]);
                caption.set_selectable(true);
                caption.set_can_focus(false);
                bubble.append(&caption);
            }
        } else {
            let body = wrapping_label(&m.body, &[]);
            body.set_selectable(true);
            body.set_can_focus(false);
            bubble.append(&body);
        }
        let meta = gtk::Label::new(Some(&meta_text(m)));
        meta.add_css_class("bubble-meta");
        meta.set_xalign(if outgoing { 1.0 } else { 0.0 });
        bubble.append(&meta);

        let press = gtk::GestureClick::new();
        press.set_button(3);
        let (weak, message) = (Rc::downgrade(self), m.clone());
        press.connect_pressed(glib::clone!(
            #[weak]
            bubble,
            move |_, _, x, y| {
                if let Some(page) = weak.upgrade() {
                    page.show_actions(&message, &bubble, x, y, hidden);
                }
            }
        ));
        bubble.add_controller(press);
        // Touchscreens only: with a mouse, right-click opens the actions.
        let long_press = gtk::GestureLongPress::new();
        long_press.set_touch_only(true);
        let (weak, message) = (Rc::downgrade(self), m.clone());
        long_press.connect_pressed(glib::clone!(
            #[weak]
            bubble,
            move |_, x, y| {
                if let Some(page) = weak.upgrade() {
                    page.show_actions(&message, &bubble, x, y, hidden);
                }
            }
        ));
        bubble.add_controller(long_press);
        row.set_child(Some(&bubble));
        row
    }

    fn reveal(self: &Rc<Self>, message: Id) {
        REVEALED.with(|r| r.borrow_mut().insert(message));
        let _ = self.engine.mark_read(self.conversation);
        self.reload();
    }

    fn attachment_widget(self: &Rc<Self>, m: &Message, file: &Attachment) -> gtk::Widget {
        if file.kind == AttachmentKind::Voice {
            return self.voice_widget(m, file).upcast();
        }
        if file.state == AttachmentState::Unavailable {
            return wrapping_label(&format!("🚫 {}", s("attachment_unavailable")), &["dim-label"]).upcast();
        }
        let column = vbox(4);
        if let Some(texture) = self.picture(m.id, file) {
            column.append(&self.picture_widget(m.id, &texture));
        } else {
            let name = gtk::Label::builder()
                .label(if file.name.is_empty() { s("attachment_label") } else { file.name.clone() })
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .max_width_chars(36)
                .build();
            name.add_css_class("heading");
            column.append(&name);
        }
        let status = match file.state {
            AttachmentState::Here => crate::util::human_size(file.size),
            AttachmentState::Transferring => {
                niix_app::i18n::trf("{size} · on its way", &[("size", &crate::util::human_size(file.size))])
            }
            AttachmentState::Unavailable => String::new(),
        };
        let line = hbox(8);
        let status = gtk::Label::builder().label(&status).xalign(0.0).hexpand(true).build();
        status.add_css_class("bubble-meta");
        line.append(&status);
        if file.state == AttachmentState::Here && !crate::media::viewable(&file.mime) {
            let open = if crate::media::playable(&file.mime) {
                gtk::Button::builder().icon_name("media-playback-start-symbolic").tooltip_text(tr("Play")).build()
            } else {
                gtk::Button::with_label(&s("desktop_open"))
            };
            open.add_css_class("flat");
            let (weak, id, mime, name) = (Rc::downgrade(self), m.id, file.mime.clone(), file.name.clone());
            open.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.open_attachment(id, &mime, &name);
                }
            });
            line.append(&open);
        }
        column.append(&line);
        column.upcast()
    }

    /// The picture a message carries, decrypted once and kept while the chat is open.
    fn picture(&self, message: Id, file: &Attachment) -> Option<gdk::Texture> {
        if let Some(known) = self.pictures.borrow().get(&message) {
            return Some(known.clone());
        }
        if file.state != AttachmentState::Here || !crate::media::viewable(&file.mime) {
            return None;
        }
        let bytes = self.engine.attachment_bytes(message, MAX_INLINE_IMAGE).ok()?;
        let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()?;
        self.pictures.borrow_mut().insert(message, texture.clone());
        Some(texture)
    }

    fn picture_widget(self: &Rc<Self>, message: Id, texture: &gdk::Texture) -> gtk::Widget {
        let picture = gtk::Picture::for_paintable(texture);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_alternative_text(Some(&s("attachment_label")));
        picture.set_cursor_from_name(Some("pointer"));
        let (width, height) = (f64::from(texture.width()), f64::from(texture.height()));
        let scale = 1.0_f64.min(320.0 / width.max(1.0)).min(320.0 / height.max(1.0));
        // The casts can't truncate: both results are at most 320.
        #[allow(clippy::cast_possible_truncation)]
        picture.set_size_request(((width * scale) as i32).max(48), ((height * scale) as i32).max(48));
        let click = gtk::GestureClick::new();
        click.set_button(1);
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, _, _, _| {
            let Some(page) = weak.upgrade() else { return };
            let texture = page.pictures.borrow().get(&message).cloned();
            if let Some(texture) = texture {
                crate::media::view_picture(Some(&page.window), &texture);
            }
        });
        picture.add_controller(click);
        picture.upcast()
    }

    /// A voice message: a play button, how far it has played, and its length. It is played from
    /// memory.
    fn voice_widget(self: &Rc<Self>, m: &Message, file: &Attachment) -> gtk::Box {
        let column = vbox(2);
        column.set_size_request(240, -1);
        let length = crate::voice::clock(u64::from(file.duration_ms));
        match file.state {
            AttachmentState::Here => {
                let line = hbox(10);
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
                // A list rebuilt while it plays: this row takes over showing it.
                match self.playing.borrow_mut().as_mut().filter(|p| p.message == m.id) {
                    Some(current) => {
                        current.view = view.clone();
                        view.show(current.player.is_playing(), current.player.position_ms(), file.duration_ms);
                    }
                    None => view.show(false, 0, file.duration_ms),
                }
                let (weak, id, duration_ms, shown) = (Rc::downgrade(self), m.id, file.duration_ms, view.clone());
                view.button.connect_clicked(move |_| {
                    if let Some(page) = weak.upgrade() {
                        page.toggle_voice(id, duration_ms, &shown);
                    }
                });
            }
            AttachmentState::Transferring => {
                let label = wrapping_label(
                    &niix_app::i18n::trf("Voice message · {length} · on its way", &[("length", &length)]),
                    &["bubble-meta"],
                );
                column.append(&label);
            }
            AttachmentState::Unavailable => {
                column.append(&wrapping_label(
                    &tr("Voice message not received. Ask them to send it again."),
                    &["bubble-meta"],
                ));
            }
        }
        column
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
                toast(&tr("This voice message can't be played."));
                return;
            };
            view.show(true, 0, duration_ms);
            *playing = Some(Playback { message, duration_ms, player, view: view.clone() });
        }
        drop(playing);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(200), move || {
            let Some(page) = weak.upgrade() else { return glib::ControlFlow::Break };
            let mut playing = page.playing.borrow_mut();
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

    /// A decrypted copy in NiiX's private cache, deleted when this chat closes and when NiiX
    /// starts or quits.
    fn decrypt_to_temp(&self, message: Id, mime: &str) -> Option<PathBuf> {
        let path = crate::util::temp_file("open_", extension_for(mime))?;
        let saved = std::fs::File::create(&path)
            .map_err(|e| e.to_string())
            .and_then(|mut file| self.engine.save_attachment(message, &mut file).map_err(|e| e.describe()));
        if saved.is_err() {
            let _ = std::fs::remove_file(&path);
            toast(&s("attachment_download_failed"));
            return None;
        }
        self.temp_files.borrow_mut().push(path.clone());
        Some(path)
    }

    /// Pictures, videos and audio are shown inside NiiX, from memory; anything else is opened
    /// in the app the desktop chooses, from a private copy deleted when the chat closes.
    fn open_attachment(&self, message: Id, mime: &str, name: &str) {
        if crate::media::viewable(mime) {
            let known = self.pictures.borrow().get(&message).cloned();
            let texture = known.or_else(|| {
                let bytes = self.engine.attachment_bytes(message, MAX_INLINE_IMAGE).ok()?;
                gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
            });
            match texture {
                Some(texture) => crate::media::view_picture(Some(&self.window), &texture),
                None => toast(&s("attachment_download_failed")),
            }
            return;
        }
        if crate::media::playable(mime) {
            crate::media::play(&self.view, &self.engine, message, name);
            return;
        }
        let Some(path) = self.decrypt_to_temp(message, mime) else { return };
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        launcher.launch(Some(&self.window), gio::Cancellable::NONE, |result| {
            if result.is_err() {
                toast(&s("desktop_open_failed"));
            }
        });
    }

    fn save_attachment(self: &Rc<Self>, message: Id, mime: &str) {
        let weak = Rc::downgrade(self);
        let mime = mime.to_owned();
        let name = format!("niix-{message}.{}", extension_for(&mime));
        glib::spawn_future_local(async move {
            let Some(page) = weak.upgrade() else { return };
            if !crate::ui::confirm(
                &page.view,
                &s("attachment_save_title"),
                &sf("attachment_save_warning", &[&name]),
                &s("attachment_save_confirm"),
                false,
            )
            .await
            {
                return;
            }
            let dialog =
                gtk::FileDialog::builder().title(s("attachment_save_title")).initial_name(name.as_str()).build();
            let Ok(target) = dialog.save_future(Some(&page.window)).await else { return };
            let Some(path) = target.path() else { return };
            let saved = std::fs::File::create(&path)
                .map_err(|e| e.to_string())
                .and_then(|mut file| page.engine.save_attachment(message, &mut file).map_err(|e| e.describe()));
            if saved.is_ok() {
                let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                toast(&sf("attachment_saved", &[&shown]));
            } else {
                // Half a file is no use to anyone.
                let _ = std::fs::remove_file(&path);
                toast(&s("attachment_save_failed"));
            }
        });
    }

    fn show_actions(self: &Rc<Self>, m: &Message, anchor: &gtk::Box, x: f64, y: f64, hidden: bool) {
        // A row rebuilt since the press is no longer in the window, and a popover needs one.
        if self.disposed.get() || anchor.root().is_none() || !anchor.is_mapped() {
            return;
        }
        let mut items: Vec<MenuItem> = Vec::new();
        let weak = Rc::downgrade(self);
        let with_page = move |run: PageAction| -> Box<dyn Fn()> {
            let weak = weak.clone();
            Box::new(move || {
                if let Some(page) = weak.upgrade() {
                    run(&page);
                }
            })
        };
        if !hidden {
            let message = m.clone();
            items.push((s("action_reply"), false, with_page(Box::new(move |p| p.set_reply(Some(message.clone()))))));
            if m.attachment.is_none() {
                let body = m.body.clone();
                items.push((
                    s("action_copy"),
                    false,
                    with_page(Box::new(move |p| {
                        p.view.clipboard().set_text(&body);
                        toast(&s("message_copied"));
                    })),
                ));
            }
            if let Some(attachment) = m.attachment.as_ref().filter(|a| a.state == AttachmentState::Here) {
                let (id, mime, name) = (m.id, attachment.mime.clone(), attachment.name.clone());
                let open_mime = mime.clone();
                items.push((
                    s("desktop_open"),
                    false,
                    with_page(Box::new(move |p| p.open_attachment(id, &open_mime, &name))),
                ));
                items.push((s("desktop_save"), false, with_page(Box::new(move |p| p.save_attachment(id, &mime)))));
            }
        }
        if hidden {
            let id = m.id;
            items.push((s("message_tap_to_reveal"), false, with_page(Box::new(move |p| p.reveal(id)))));
        }
        if m.outgoing && m.state == MessageState::Failed {
            let id = m.id;
            items.push((
                s("action_send_again"),
                false,
                with_page(Box::new(move |p| {
                    if let Err(problem) = p.engine.send_again(id) {
                        toast(&problem.describe());
                    }
                    p.reload();
                })),
            ));
        }
        let id = m.id;
        items.push((s("delete_for_me"), true, with_page(Box::new(move |p| p.delete(id, false)))));
        if m.outgoing {
            items.push((s("delete_for_everyone"), true, with_page(Box::new(move |p| p.delete(id, true)))));
        }
        popover_menu(anchor, x, y, items);
    }

    fn delete(self: &Rc<Self>, message: Id, everyone: bool) {
        let done =
            if everyone { self.engine.delete_for_everyone(message) } else { self.engine.delete_message(message) };
        match done {
            Ok(()) => toast(&s("toast_deleted")),
            Err(problem) => toast(&problem.describe()),
        }
        self.reload();
    }

    fn set_reply(&self, m: Option<Message>) {
        self.reply_bar.set_visible(m.is_some());
        if let Some(m) = &m {
            let shown = if m.attachment.is_some() && m.body.is_empty() {
                s("attachment_label")
            } else {
                m.body.replace('\n', " ")
            };
            self.reply_label.set_label(&sf("reply_banner", &[&shown]));
            self.input.grab_focus();
        }
        *self.reply_to.borrow_mut() = m;
    }

    fn current_text(&self) -> String {
        let buffer = self.input.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
    }

    fn send(self: &Rc<Self>) {
        if self.recorder.borrow().is_some() {
            self.stop_recording(true);
            return;
        }
        let text = self.current_text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply = self.reply_to.borrow().as_ref().map(|m| m.id);
        self.input.buffer().set_text("");
        self.set_reply(None);
        let sent = match reply {
            Some(to) => self.engine.send_reply(self.conversation, &text, to),
            None => self.engine.send_text(self.conversation, &text),
        };
        if let Err(problem) = sent {
            toast(&sf("toast_failed", &[&problem.describe()]));
        }
        self.first_load.set(true);
        self.reload();
    }

    fn choose_file(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(page) = weak.upgrade() else { return };
            let dialog = gtk::FileDialog::builder().title(s("attach_choose")).build();
            let Ok(file) = dialog.open_future(Some(&page.window)).await else { return };
            let Some(path) = file.path() else { return };
            let Ok(meta) = std::fs::metadata(&path) else { return };
            if !meta.is_file() || meta.len() == 0 {
                return;
            }
            if meta.len() > MAX_ATTACHMENT_BYTES {
                toast(&s("desktop_file_too_large"));
                return;
            }
            let mime = mime_type_of(&path);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            page.send_file(Outgoing::Path(path), name, mime);
        });
    }

    /// Takes a photo or records a video with the camera, and sends it.
    fn open_camera(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let send: crate::camera::Send = Rc::new(move |source, name, mime| {
            if let Some(page) = weak.upgrade() {
                page.send_file(source, name, mime);
            }
        });
        crate::camera::open(&self.view, send);
    }

    /// Encrypts and queues a file, off the UI thread. Whatever is in the box goes as its caption.
    pub fn send_file(self: &Rc<Self>, source: Outgoing, name: String, mime: String) {
        // Vector pictures are sent as files: showing one means running a renderer over a
        // stranger's input.
        let picture = crate::media::viewable(&mime);
        let caption = self.current_text().trim().to_owned();
        self.input.buffer().set_text("");
        let reply_to = self.reply_to.borrow().as_ref().map(|m| m.id);
        self.set_reply(None);
        let (engine, conversation) = (self.engine.clone(), self.conversation);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || {
                let mut source = source;
                let opened: Result<Box<dyn std::io::Read>, String> = match &mut source {
                    Outgoing::Path(path) | Outgoing::Captured(path) => std::fs::File::open(&*path)
                        .map(|f| Box::new(f) as Box<dyn std::io::Read>)
                        .map_err(|e| e.to_string()),
                    Outgoing::Bytes(bytes) => Ok(Box::new(std::io::Cursor::new(std::mem::take(bytes)))),
                };
                let sent = opened.and_then(|mut reader| {
                    let file = NewFile {
                        kind: if picture { AttachmentKind::Image } else { AttachmentKind::File },
                        name: &name,
                        mime: &mime,
                        duration_ms: 0,
                        caption: &caption,
                        reply_to,
                    };
                    engine.send_file(conversation, &mut reader, file).map(|_| ()).map_err(|e| e.describe())
                });
                // A capture was only ever meant to be sent: its plain copy goes either way.
                if let Outgoing::Captured(path) = &source {
                    let _ = std::fs::remove_file(path);
                }
                sent
            })
            .await;
            let Some(page) = weak.upgrade() else { return };
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(problem)) => toast(&sf("toast_failed", &[&problem])),
                Err(_) => toast(&sf("toast_failed", &[&""])),
            }
            page.first_load.set(true);
            page.reload();
        });
    }

    fn toggle_recording(self: &Rc<Self>) {
        if self.recorder.borrow().is_some() {
            self.stop_recording(false);
            return;
        }
        let Ok(recorder) = Recorder::start() else {
            toast(&s("desktop_recording_failed"));
            return;
        };
        *self.recorder.borrow_mut() = Some(recorder);
        self.voice_button.set_icon_name("edit-delete-symbolic");
        self.voice_button.set_tooltip_text(Some(&s("audio_cancel")));
        self.send_button.set_tooltip_text(Some(&s("audio_stop_send")));
        self.input.set_visible(false);
        self.recording_label.set_visible(true);
        let weak = Rc::downgrade(self);
        let show = move |page: &Rc<Self>| {
            let seconds = page.recorder.borrow().as_ref().map_or(0, |r| r.elapsed().as_secs());
            page.recording_label.set_label(&format!(
                "● {}  {}:{:02}",
                s("audio_recording"),
                seconds / 60,
                seconds % 60
            ));
            seconds
        };
        show(self);
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(page) = weak.upgrade() else { return glib::ControlFlow::Break };
            if page.recorder.borrow().is_none() {
                return glib::ControlFlow::Break;
            }
            let failed = page.recorder.borrow().as_ref().and_then(Recorder::failed).is_some();
            if failed {
                page.stop_recording(false);
                toast(&s("desktop_recording_failed"));
                return glib::ControlFlow::Break;
            }
            if show(&page) >= MAX_RECORDING.as_secs() {
                page.stop_recording(true);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn stop_recording(self: &Rc<Self>, send: bool) {
        self.voice_button.set_icon_name("audio-input-microphone-symbolic");
        self.voice_button.set_tooltip_text(Some(&s("attach_audio")));
        self.send_button.set_tooltip_text(Some(&s("chat_send")));
        self.input.set_visible(true);
        self.recording_label.set_visible(false);
        let Some(recorder) = self.recorder.borrow_mut().take() else { return };
        if !send {
            return;
        }
        let (audio, duration_ms) = match recorder.finish() {
            Ok(done) => done,
            Err(_) => {
                toast(&s("desktop_recording_failed"));
                return;
            }
        };
        let reply_to = self.reply_to.borrow().as_ref().map(|m| m.id);
        let file = NewFile {
            kind: AttachmentKind::Voice,
            name: "voice.ogg",
            mime: "audio/ogg",
            duration_ms: duration_ms.max(1),
            caption: "",
            reply_to,
        };
        match self.engine.send_file(self.conversation, &mut audio.as_slice(), file) {
            Ok(_) => self.set_reply(None),
            Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
        }
        self.first_load.set(true);
        self.reload();
    }
}

fn timer_subtitle(seconds: u32) -> String {
    let seconds = u64::from(seconds);
    match seconds {
        0 => String::new(),
        _ if seconds.is_multiple_of(86_400) => format!("⏱ {}", plural("duration_days", seconds / 86_400, &[])),
        _ if seconds.is_multiple_of(3_600) => format!("⏱ {}", plural("duration_hours", seconds / 3_600, &[])),
        _ => format!("⏱ {}", plural("duration_minutes", (seconds / 60).max(1), &[])),
    }
}

/// Under the chat's name: blocked, verified or not, how many are in a group, and the timer.
fn status_line(state: &State) -> String {
    let mut notes = Vec::new();
    if state.group() {
        if state.chat.left {
            notes.push(tr("You are not in this group"));
        } else {
            notes.push(niix_app::i18n::trn(
                "{count} member",
                "{count} members",
                u64::from(state.chat.members.saturating_add(1)),
                &[],
            ));
        }
    } else if let Some(contact) = &state.chat.contact {
        if contact.blocked {
            notes.push(tr("Blocked"));
        }
        notes.push(tr(if contact.verified { "Verified" } else { "Not verified" }));
    }
    let timer = timer_subtitle(state.chat.disappear_secs);
    if !timer.is_empty() {
        notes.push(timer);
    }
    notes.join(" · ")
}

fn day_divider(day: &glib::DateTime) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    let text = day.format("%e %b %Y").map(|t| t.trim().to_owned()).unwrap_or_default();
    let label = gtk::Label::new(Some(&text));
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    margins(&label, 10, 0);
    row.set_child(Some(&label));
    row
}

fn meta_text(m: &Message) -> String {
    let time = glib::DateTime::from_unix_local(m.sent_at.div_euclid(1000))
        .ok()
        .and_then(|t| t.format("%H:%M").ok())
        .map(|t| t.to_string())
        .unwrap_or_default();
    let timer = if m.expires_at.is_some() { " ⏱" } else { "" };
    if !m.outgoing {
        return format!("{time}{timer}");
    }
    let state = match m.state {
        MessageState::Queued => " …".to_owned(),
        MessageState::Sent => " ✓".to_owned(),
        MessageState::Relayed => format!(" · {}", s("delivery_relayed")),
        MessageState::Read | MessageState::Seen => " ✓✓".to_owned(),
        MessageState::Failed => format!(" · {}", s("delivery_failed")),
        MessageState::Received => String::new(),
    };
    format!("{time}{timer}{state}")
}

const EXTENSIONS: [(&str, &str); 16] = [
    ("image/jpeg", "jpg"),
    ("image/png", "png"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/heic", "heic"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/3gpp", "3gp"),
    ("audio/mp4", "m4a"),
    ("audio/aac", "aac"),
    ("audio/ogg", "ogg"),
    ("audio/mpeg", "mp3"),
    ("audio/opus", "opus"),
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("application/zip", "zip"),
];

/// The extension a file of type `mime` is saved with.
pub fn extension_for(mime: &str) -> &'static str {
    let clean = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    EXTENSIONS.iter().find(|(m, _)| *m == clean).map_or("bin", |(_, e)| e)
}

const BY_EXTENSION: [(&str, &str); 27] = [
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("jpe", "image/jpeg"),
    ("png", "image/png"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("bmp", "image/bmp"),
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("3gp", "video/3gpp"),
    ("m4a", "audio/mp4"),
    ("aac", "audio/aac"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/opus"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("flac", "audio/flac"),
    ("pdf", "application/pdf"),
    ("txt", "text/plain"),
    ("zip", "application/zip"),
    ("svg", "image/svg+xml"),
];

/// The type a file is sent as, which decides how the other side shows it: a photo as a photo,
/// not as a nameless file. By extension first, since that's what the phone goes by too; then by
/// what the desktop's own type database makes of the name and first bytes.
pub fn mime_type_of(path: &std::path::Path) -> String {
    let extension = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if let Some((_, mime)) = BY_EXTENSION.iter().find(|(e, _)| *e == extension) {
        return (*mime).to_owned();
    }
    let mut head = vec![0u8; 4096];
    let read = std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    head.truncate(read);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (content_type, _) = gio::content_type_guess(Some(name.as_str()), head.as_slice());
    let guessed = gio::content_type_get_mime_type(&content_type).map(|m| m.to_ascii_lowercase());
    guessed.filter(|m| valid_mime(m)).unwrap_or_else(|| "application/octet-stream".to_owned())
}

fn valid_mime(mime: &str) -> bool {
    let Some((kind, sub)) = mime.split_once('/') else { return false };
    let ok = |part: &str, max: usize| {
        !part.is_empty()
            && part.len() <= max
            && part.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '+' | '-'))
    };
    ok(kind, 41) && ok(sub, 81)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_typed_by_extension() {
        assert_eq!(mime_type_of(std::path::Path::new("/nonexistent/a.JPG")), "image/jpeg");
        assert_eq!(extension_for("audio/ogg; codecs=opus"), "ogg");
        assert_eq!(extension_for("application/x-unknown"), "bin");
        assert!(valid_mime("image/png"));
        assert!(!valid_mime("image/PNG"));
    }
}
