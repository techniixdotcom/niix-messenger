//! The chats: a sidebar with requests, group invites, groups and contacts, and the open chat
//! beside it (or in place of it, when the window is narrow).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use niix_app::NiixEngine;
use niix_app::core::devices::Standing;
use niix_app::core::engine::{CallState, Event};
use niix_app::core::store::{Chat, Id};
use niix_app::i18n::tr;
use niix_app::messages::Describe;

use crate::call_banner::CallBanner;
use crate::chat_page::ChatPage;
use crate::conversation_actions::ConversationActions;
use crate::res::{s, sf};
use crate::shell::Shell;
use crate::ui::{margins, popover_menu, toast, vbox, wrapping_label};

const ROW_PREFIX: &str = "conversation:";
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(250);
const CONNECTION_POLL: Duration = Duration::from_secs(1);
const AVATAR_CACHE: Duration = Duration::from_secs(60);
const ACTION_NAMES: [&str; 6] = ["new-chat", "my-code", "settings", "contacts", "refresh", "wipe"];

/// The chats screen.
pub struct MainPage {
    shell: Weak<Shell>,
    /// The engine, while open.
    pub engine: NiixEngine,
    split: adw::NavigationSplitView,
    bin: adw::BreakpointBin,
    unlinked_banner: adw::Banner,
    list: gtk::ListBox,
    title: adw::WindowTitle,
    connection_banner: adw::Banner,
    update_banner: adw::Banner,
    install: RefCell<Option<async_channel::Sender<()>>>,
    content_page: adw::NavigationPage,
    chat: RefCell<Option<Rc<ChatPage>>>,
    call_banner: Rc<CallBanner>,
    avatars: RefCell<HashMap<String, (Instant, Option<gdk::Texture>)>>,
    reload_due: Cell<bool>,
    disposed: Cell<bool>,
}

impl MainPage {
    pub fn new(shell: &Rc<Shell>, engine: NiixEngine) -> Rc<Self> {
        let sidebar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new(&s("app_name"), "");
        header.set_title_widget(Some(&title));
        let new_chat = gtk::Button::from_icon_name("list-add-symbolic");
        new_chat.set_tooltip_text(Some(&s("new_message_title")));
        new_chat.set_action_name(Some("app.new-chat"));
        header.pack_start(&new_chat);
        let menu = gio::Menu::new();
        menu.append(Some(&tr("New message")), Some("app.contacts"));
        menu.append(Some(&s("menu_my_code")), Some("app.my-code"));
        menu.append(Some(&tr("Check for messages")), Some("app.refresh"));
        menu.append(Some(&s("action_settings")), Some("app.settings"));
        menu.append(Some(&s("desktop_lock_now")), Some("app.lock"));
        menu.append(Some(&s("desktop_quit")), Some("app.quit"));
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .tooltip_text(s("menu_more"))
            .build();
        header.pack_end(&menu_button);
        let erase = gtk::Button::from_icon_name("user-trash-full-symbolic");
        erase.set_tooltip_text(Some(&s("setting_wipe_now")));
        erase.add_css_class("error");
        erase.set_action_name(Some("app.wipe"));
        header.pack_end(&erase);
        sidebar_view.add_top_bar(&header);
        let unlinked_banner = adw::Banner::builder()
            .title(tr("This device was unlinked from its account"))
            .button_label(s("setting_wipe_now"))
            .revealed(engine.standing() == Standing::Unlinked)
            .build();
        unlinked_banner.set_action_name(Some("app.wipe"));
        sidebar_view.add_top_bar(&unlinked_banner);
        let connection_banner = adw::Banner::new("");
        connection_banner.set_revealed(false);
        sidebar_view.add_top_bar(&connection_banner);
        let update_banner = adw::Banner::new("");
        update_banner.set_revealed(false);
        sidebar_view.add_top_bar(&update_banner);
        let call_banner = CallBanner::new(engine.clone());
        sidebar_view.add_top_bar(call_banner.widget());

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.add_css_class("navigation-sidebar");
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&list)
            .vexpand(true)
            .build();
        sidebar_view.set_content(Some(&scroller));

        let split = adw::NavigationSplitView::new();
        split.set_sidebar(Some(&adw::NavigationPage::new(&sidebar_view, &s("app_name"))));
        split.set_min_sidebar_width(280.0);
        split.set_max_sidebar_width(380.0);
        let content_page = adw::NavigationPage::new(&vbox(0), &s("app_name"));
        split.set_content(Some(&content_page));
        // Narrow windows show one pane at a time, like a phone.
        let bin = adw::BreakpointBin::builder().width_request(360).height_request(300).child(&split).build();
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            640.0,
            adw::LengthUnit::Sp,
        ));
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        bin.add_breakpoint(breakpoint);

        let page = Rc::new(Self {
            shell: Rc::downgrade(shell),
            engine,
            split,
            bin,
            unlinked_banner,
            list,
            title,
            connection_banner,
            update_banner,
            install: RefCell::new(None),
            content_page,
            chat: RefCell::new(None),
            call_banner,
            avatars: RefCell::new(HashMap::new()),
            reload_due: Cell::new(false),
            disposed: Cell::new(false),
        });
        page.show_placeholder();
        page.wire_list();
        page.register_actions(shell);
        page.listen(shell);
        page.poll_connection();
        page.follow_updates(shell);
        page.reload();
        for call in page.engine.calls() {
            page.show_call(&call);
        }
        page
    }

    pub fn widget(&self) -> gtk::Widget {
        self.bin.clone().upcast()
    }

    /// Offers updates as Flatpak finds them: install, then restart into the new version.
    fn follow_updates(self: &Rc<Self>, shell: &Rc<Shell>) {
        use niix_app::i18n::trf;
        if !crate::updates::in_flatpak() {
            return;
        }
        let (tx, rx) = async_channel::unbounded();
        *self.install.borrow_mut() = Some(crate::updates::watch(shell.app.runtime(), tx));
        let weak = Rc::downgrade(self);
        self.update_banner.connect_button_clicked(move |banner| {
            let Some(page) = weak.upgrade() else { return };
            if banner.button_label().as_deref() == Some(tr("Restart").as_str()) {
                page.restart_into_update();
                return;
            }
            let sender = page.install.borrow().clone();
            if let Some(sender) = sender {
                let _ = sender.try_send(());
                banner.set_title(&tr("Updating…"));
                banner.set_button_label(None);
            }
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(news) = rx.recv().await {
                let Some(page) = weak.upgrade() else { return };
                if page.disposed.get() {
                    return;
                }
                let banner = &page.update_banner;
                match news {
                    crate::updates::News::Available => {
                        banner.set_title(&tr("A new version of NiiX is ready"));
                        banner.set_button_label(Some(tr("Update").as_str()));
                    }
                    crate::updates::News::Installing(percent) => {
                        banner.set_title(&trf("Updating… {percent}%", &[("percent", &percent.to_string())]));
                        banner.set_button_label(None);
                    }
                    crate::updates::News::Installed => {
                        banner.set_title(&tr("Updated. Restart NiiX to use the new version."));
                        banner.set_button_label(Some(tr("Restart").as_str()));
                    }
                    crate::updates::News::Failed(problem) => {
                        banner.set_title(&trf("The update failed: {problem}", &[("problem", &problem)]));
                        banner.set_button_label(Some(tr("Try again").as_str()));
                    }
                }
                banner.set_revealed(true);
            }
        });
    }

    fn restart_into_update(&self) {
        let Some(shell) = self.shell.upgrade() else { return };
        let (tx, rx) = async_channel::bounded(1);
        shell.app.runtime().spawn(async move {
            let _ = tx.send(crate::updates::restart_into_latest().await).await;
        });
        let weak = self.shell.clone();
        glib::spawn_future_local(async move {
            let outcome = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
            let Some(shell) = weak.upgrade() else { return };
            match outcome {
                Ok(()) => shell.quit(),
                Err(_) => toast(&niix_app::i18n::tr("Couldn't restart. Close NiiX and open it again.")),
            }
        });
    }

    fn wire_list(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.list.connect_row_activated(move |_, row| {
            let Some(page) = weak.upgrade() else { return };
            if let Some(id) = row.widget_name().strip_prefix(ROW_PREFIX).and_then(|id| id.parse().ok()) {
                page.open_conversation(id);
            }
        });
        // Right-click (or a long press on a touchscreen) on a chat: what its own menu offers.
        // Held by the list rather than a row, since rows are replaced whenever the list reloads.
        let right_click = gtk::GestureClick::new();
        right_click.set_button(3);
        let weak = Rc::downgrade(self);
        right_click.connect_pressed(move |_, _, x, y| {
            if let Some(page) = weak.upgrade() {
                page.show_row_options(x, y);
            }
        });
        self.list.add_controller(right_click);
        let long_press = gtk::GestureLongPress::new();
        long_press.set_touch_only(true);
        let weak = Rc::downgrade(self);
        long_press.connect_pressed(move |_, x, y| {
            if let Some(page) = weak.upgrade() {
                page.show_row_options(x, y);
            }
        });
        self.list.add_controller(long_press);
    }

    fn register_actions(self: &Rc<Self>, shell: &Rc<Shell>) {
        let Some(application) = shell.window.application() else { return };
        for name in ACTION_NAMES {
            application.remove_action(name);
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |action, _| {
                let Some(page) = weak.upgrade() else { return };
                if page.disposed.get() {
                    return;
                }
                match action.name().as_str() {
                    "new-chat" => {
                        let target = Rc::downgrade(&page);
                        crate::contact_dialogs::new_chat(&page.split, &page.engine, move |id| {
                            if let Some(page) = target.upgrade() {
                                page.reload();
                                page.open_conversation(id);
                            }
                        });
                    }
                    "my-code" => crate::contact_dialogs::my_code(&page.split, &page.engine),
                    "contacts" => {
                        let target = Rc::downgrade(&page);
                        crate::contact_dialogs::contacts(&page.split, &page.engine, move |id| {
                            if let Some(page) = target.upgrade() {
                                page.open_conversation(id);
                            }
                        });
                    }
                    "refresh" => page.check_for_messages(),
                    "wipe" => {
                        if let Some(shell) = page.shell.upgrade() {
                            crate::settings::wipe(&shell, &page.split, || {});
                        }
                    }
                    "settings" => {
                        if let Some(shell) = page.shell.upgrade() {
                            crate::settings::present(&shell, &page.split);
                        }
                    }
                    _ => {}
                }
            });
            application.add_action(&action);
        }
        application.set_accels_for_action("app.new-chat", &["<Control>n"]);
        application.set_accels_for_action("app.settings", &["<Control>comma"]);
        application.set_accels_for_action("app.refresh", &["<Control>r", "F5"]);
    }

    /// Asks every relay and contact again now, rather than at the next round.
    fn check_for_messages(&self) {
        let ready = self.shell.upgrade().and_then(|s| s.app.tor_progress()).is_some_and(|p| p.ready);
        if !ready {
            toast(&tr("Not connected yet. New messages will arrive once the connection is up."));
            return;
        }
        match self.engine.retry_now() {
            Ok(()) => toast(&tr("Still checking. Anything new will appear when it arrives.")),
            Err(problem) => toast(&problem.describe()),
        }
    }

    /// Everything the engine says, as it happens: lists to read again, messages to tell of,
    /// calls to show.
    fn listen(self: &Rc<Self>, shell: &Rc<Shell>) {
        let (tx, rx) = async_channel::unbounded::<Option<Event>>();
        let mut events = self.engine.events();
        shell.app.runtime().spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let event = match events.recv().await {
                    Ok(event) => Some(event),
                    Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => return,
                };
                if tx.send(event).await.is_err() {
                    return;
                }
            }
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                let Some(page) = weak.upgrade() else { return };
                if page.disposed.get() {
                    return;
                }
                page.handle(event);
            }
        });
    }

    fn handle(self: &Rc<Self>, event: Option<Event>) {
        match &event {
            Some(Event::Call(info)) => {
                self.show_call(info);
                return;
            }
            Some(Event::WipeRequested) => {
                if let Some(shell) = self.shell.upgrade() {
                    shell.wiped();
                }
                return;
            }
            Some(Event::MessageReceived { conversation, message }) => self.tell(*conversation, *message),
            Some(Event::DevicesChanged) => {
                let unlinked = self.engine.standing() == Standing::Unlinked;
                if unlinked && !self.unlinked_banner.is_revealed() {
                    toast(&tr("The main device unlinked this one. Nothing more can be sent from here."));
                }
                self.unlinked_banner.set_revealed(unlinked);
            }
            _ => {}
        }
        self.reload_soon();
    }

    /// A message arrived: a notification, unless its chat is in front, or it is muted.
    fn tell(&self, conversation: Id, message: Id) {
        let Some(shell) = self.shell.upgrade() else { return };
        if shell.window.is_active() && self.is_showing(conversation) {
            return;
        }
        let Some(chat) = self.engine.chats().ok().and_then(|c| c.into_iter().find(|c| c.conversation == conversation))
        else {
            return;
        };
        if chat.muted {
            return;
        }
        let preview = self
            .engine
            .messages(conversation)
            .ok()
            .and_then(|m| m.into_iter().find(|m| m.id == message))
            .map(|m| if m.attachment.is_some() { s("attachment_label") } else { m.body })
            .unwrap_or_default();
        shell.notifier.message(conversation, &chat.title, &preview);
    }

    /// One reload per burst of changes.
    fn reload_soon(self: &Rc<Self>) {
        if self.reload_due.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(CHANGE_DEBOUNCE, move || {
            let Some(page) = weak.upgrade() else { return };
            page.reload_due.set(false);
            if page.disposed.get() {
                return;
            }
            page.reload();
            let chat = page.chat.borrow().clone();
            if let Some(chat) = chat {
                chat.reload();
            }
        });
    }

    fn show_call(&self, info: &niix_app::core::engine::CallInfo) {
        if let Some(shell) = self.shell.upgrade() {
            if info.state == CallState::Incoming {
                shell.notifier.incoming_call();
                shell.start_ringing();
            } else if !shell.locked_ringing() {
                shell.notifier.cancel_incoming_call();
                shell.stop_ringing();
            }
            if matches!(info.state, CallState::Ended(niix_app::core::engine::CallEnd::Missed)) {
                shell.notifier.missed_call();
            }
        }
        self.call_banner.update(info);
    }

    /// Picks up the call that's ringing, from its notification.
    pub fn answer_call(&self) {
        self.call_banner.answer();
    }

    /// True while a call rings on the banner.
    pub fn call_is_ringing(&self) -> bool {
        self.call_banner.is_ringing()
    }

    /// Stops this screen's work, before another screen replaces it.
    pub fn dispose(&self) {
        if self.disposed.replace(true) {
            return;
        }
        if let Some(chat) = self.chat.borrow_mut().take() {
            chat.dispose();
        }
        self.call_banner.dispose();
        self.install.borrow_mut().take();
        if let Some(application) = self.shell.upgrade().and_then(|s| s.window.application()) {
            for name in ACTION_NAMES {
                application.remove_action(name);
            }
        }
    }

    /// Reads the open chat again, if there is one.
    pub fn reload_open_chat(&self) {
        let chat = self.chat.borrow().clone();
        if let Some(chat) = chat {
            chat.reload();
        }
    }

    /// True if `conversation` is the chat on screen.
    pub fn is_showing(&self, conversation: Id) -> bool {
        self.chat.borrow().as_ref().is_some_and(|c| c.conversation == conversation)
            && (self.split.shows_content() || !self.split.is_collapsed())
    }

    pub fn open_conversation(self: &Rc<Self>, conversation: Id) {
        if self.disposed.get() {
            return;
        }
        let current = self.chat.borrow().as_ref().map(|c| c.conversation);
        if current != Some(conversation) {
            if let Some(old) = self.chat.borrow_mut().take() {
                old.dispose();
            }
            let Some(shell) = self.shell.upgrade() else { return };
            let weak = Rc::downgrade(self);
            let page = ChatPage::new(&shell, self.engine.clone(), conversation, move || {
                if let Some(main) = weak.upgrade() {
                    if let Some(chat) = main.chat.borrow_mut().take() {
                        chat.dispose();
                    }
                    main.show_placeholder();
                    main.reload();
                }
            });
            self.content_page.set_child(Some(&page.widget()));
            self.content_page.set_title(&s("app_name"));
            let content_page = self.content_page.clone();
            page.set_on_title(move |title| content_page.set_title(title));
            *self.chat.borrow_mut() = Some(page);
        }
        self.split.set_show_content(true);
        self.select_row(conversation);
    }

    /// The options for the chat under (`x`, `y`) in the list, if there is one there.
    fn show_row_options(self: &Rc<Self>, x: f64, y: f64) {
        if self.disposed.get() {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        let Some(row) = self.list.row_at_y(y as i32) else { return };
        // Requests have their own buttons; headers and empty notes have nothing to offer.
        if row.has_css_class("request-row") {
            return;
        }
        let Some(id) = row.widget_name().strip_prefix(ROW_PREFIX).and_then(|id| id.parse::<Id>().ok()) else { return };
        let weak = Rc::downgrade(self);
        let on_changed: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(page) = weak.upgrade() {
                page.reload();
                if let Some(chat) = page.chat.borrow().clone().filter(|c| c.conversation == id) {
                    chat.reload();
                }
            }
        });
        let weak = Rc::downgrade(self);
        let on_gone: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(page) = weak.upgrade() {
                let showing = page.chat.borrow().as_ref().is_some_and(|c| c.conversation == id);
                if showing {
                    if let Some(chat) = page.chat.borrow_mut().take() {
                        chat.dispose();
                    }
                    page.show_placeholder();
                }
                page.reload();
            }
        });
        let ops = ConversationActions::new(self.engine.clone(), id, &self.split, on_changed, on_gone);
        let Some(state) = ops.load() else { return };
        // The list may have gone while that was read; a popover needs a parent on screen.
        if self.list.root().is_none() || !self.list.is_mapped() {
            return;
        }
        let items = ops.items(&state).into_iter().map(|item| (item.label, item.destructive, item.run)).collect();
        popover_menu(&self.list, x, y, items);
    }

    fn show_placeholder(&self) {
        self.content_page.set_child(Some(&crate::ui::status_page(
            &format!("{}-symbolic", crate::APP_ID),
            &s("app_name"),
            &s("desktop_pick_chat"),
        )));
        self.content_page.set_title(&s("app_name"));
    }

    fn poll_connection(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.update_connection();
        glib::timeout_add_local(CONNECTION_POLL, move || {
            let Some(page) = weak.upgrade() else { return glib::ControlFlow::Break };
            if page.disposed.get() {
                return glib::ControlFlow::Break;
            }
            page.update_connection();
            glib::ControlFlow::Continue
        });
    }

    fn update_connection(&self) {
        let Some(shell) = self.shell.upgrade() else { return };
        let online = gio::NetworkMonitor::default().is_network_available();
        let progress = shell.app.tor_progress();
        let (text, show) = match progress {
            _ if !online => (s("desktop_offline"), true),
            Some(p) if p.ready => (String::new(), false),
            Some(p) => (sf("notif_connecting", &[&p.percent]), true),
            None => (s("desktop_connection_failed"), true),
        };
        self.title.set_subtitle(&if show { String::new() } else { s("desktop_connected") });
        self.connection_banner.set_title(&text);
        self.connection_banner.set_revealed(show);
    }

    /// Reads the chats again and shows them.
    pub fn reload(self: &Rc<Self>) {
        if self.disposed.get() {
            return;
        }
        let Ok(chats) = self.engine.chats() else { return };
        let blur = self.shell.upgrade().is_none_or(|s| s.app.prefs().blur_previews);
        let selected = self.chat.borrow().as_ref().map(|c| c.conversation);
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut requests: Vec<&Chat> = chats.iter().filter(|c| !c.accepted && !c.is_group()).collect();
        let mut invites: Vec<&Chat> = chats.iter().filter(|c| !c.accepted && c.is_group()).collect();
        let mut groups: Vec<&Chat> = chats.iter().filter(|c| c.accepted && c.is_group()).collect();
        let mut direct: Vec<&Chat> = chats.iter().filter(|c| c.accepted && !c.is_group()).collect();
        for set in [&mut requests, &mut invites, &mut groups, &mut direct] {
            set.sort_by_key(|c| std::cmp::Reverse(c.last_at));
        }
        if !requests.is_empty() || !invites.is_empty() {
            self.list.append(&section_header(&s("section_requests")));
            for chat in requests {
                let preview = sf("request_unverified_prefix", &[&preview_of(chat)]);
                let contact = chat.contact.as_ref().map(|c| c.id);
                self.list.append(&self.request_row(chat, &preview, true, contact, true));
            }
            for chat in invites {
                let inviter: String = chat.last_sender.clone().unwrap_or_default().chars().take(10).collect();
                let preview = sf("group_invite_preview", &[&chat.members, &inviter]);
                self.list.append(&self.request_row(chat, &preview, false, None, false));
            }
        }
        self.list.append(&section_header(&s("section_groups")));
        if groups.is_empty() {
            self.list.append(&empty_row(&s("groups_empty")));
        }
        for chat in groups {
            self.list.append(&self.conversation_row(chat, true, blur));
        }
        self.list.append(&section_header(&s("section_contacts")));
        if direct.is_empty() {
            self.list.append(&empty_row(&s("contacts_empty")));
        }
        for chat in direct {
            self.list.append(&self.conversation_row(chat, false, blur));
        }
        if let Some(id) = selected {
            self.select_row(id);
        }
    }

    fn select_row(&self, conversation: Id) {
        let name = format!("{ROW_PREFIX}{conversation}");
        let mut child = self.list.first_child();
        while let Some(current) = child {
            if let Some(row) = current.downcast_ref::<gtk::ListBoxRow>()
                && row.widget_name() == name
            {
                self.list.select_row(Some(row));
                return;
            }
            child = current.next_sibling();
        }
    }

    fn conversation_row(&self, chat: &Chat, group: bool, blur: bool) -> gtk::ListBoxRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&chat.title);
        let hidden = blur && chat.last_body.is_some() && !chat.last_outgoing && chat.last_notice.is_none();
        let preview = if hidden { s("message_tap_to_reveal") } else { preview_of(chat).replace('\n', " ") };
        row.set_subtitle(&preview);
        row.set_subtitle_lines(1);
        row.set_title_lines(1);
        row.set_activatable(true);
        let avatar = adw::Avatar::new(36, Some(&chat.title), true);
        if group {
            avatar.add_css_class("group-avatar");
        }
        row.add_prefix(&avatar);
        self.load_avatar(chat, &avatar);
        let side = vbox(4);
        side.set_valign(gtk::Align::Center);
        let time = gtk::Label::new(Some(&crate::util::friendly_time(chat.last_at)));
        time.add_css_class("bubble-meta");
        time.set_halign(gtk::Align::End);
        side.append(&time);
        if chat.unread > 0 {
            let badge = gtk::Label::new(Some(&chat.unread.min(999).to_string()));
            badge.add_css_class("unread");
            badge.set_halign(gtk::Align::End);
            side.append(&badge);
        }
        row.add_suffix(&side);
        row.set_widget_name(&format!("{ROW_PREFIX}{}", chat.conversation));
        row.upcast()
    }

    /// The chat's picture, read again after a minute so a change shows.
    fn load_avatar(&self, chat: &Chat, avatar: &adw::Avatar) {
        let key = chat.conversation.to_string();
        if let Some((loaded, texture)) = self.avatars.borrow().get(&key) {
            avatar.set_custom_image(texture.as_ref());
            if loaded.elapsed() < AVATAR_CACHE {
                return;
            }
        }
        let bytes = if chat.is_group() {
            self.engine.group_picture(chat.conversation)
        } else {
            chat.contact.as_ref().and_then(|c| self.engine.contact_picture(c.id))
        };
        let texture = bytes.and_then(|b| gdk::Texture::from_bytes(&glib::Bytes::from_owned(b)).ok());
        avatar.set_custom_image(texture.as_ref());
        self.avatars.borrow_mut().insert(key, (Instant::now(), texture));
    }

    fn request_row(
        self: &Rc<Self>,
        chat: &Chat,
        preview: &str,
        openable: bool,
        contact: Option<Id>,
        is_contact: bool,
    ) -> gtk::ListBoxRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&chat.title);
        row.set_subtitle(&preview.replace('\n', " "));
        row.set_subtitle_lines(2);
        row.add_css_class("request-row");
        let accept = gtk::Button::with_label(&s("request_accept"));
        accept.add_css_class("suggested-action");
        accept.set_valign(gtk::Align::Center);
        let reject = gtk::Button::with_label(&s("request_block"));
        reject.add_css_class("destructive-action");
        reject.set_valign(gtk::Align::Center);
        let conversation = chat.conversation;
        let respond = {
            let (accept, reject) = (accept.clone(), reject.clone());
            let weak = Rc::downgrade(self);
            Rc::new(move |yes: bool| {
                accept.set_sensitive(false);
                reject.set_sensitive(false);
                let Some(page) = weak.upgrade() else { return };
                let done = match (is_contact, yes, contact) {
                    (true, true, Some(id)) => page.engine.accept_contact(id),
                    (true, false, Some(id)) => page.engine.set_blocked(id, true),
                    (false, true, _) => page.engine.accept_group(conversation),
                    (false, false, _) => page.engine.delete_group(conversation),
                    _ => Ok(()),
                };
                if let Err(problem) = done {
                    crate::ui::toast(&niix_app::messages::Describe::describe(&problem));
                }
                page.reload();
            })
        };
        let yes = Rc::clone(&respond);
        accept.connect_clicked(move |_| yes(true));
        reject.connect_clicked(move |_| respond(false));
        row.add_suffix(&accept);
        row.add_suffix(&reject);
        if openable {
            row.set_activatable(true);
            row.set_widget_name(&format!("{ROW_PREFIX}{conversation}"));
        } else {
            row.set_activatable(false);
            row.set_selectable(false);
        }
        row.upcast()
    }
}

/// What a chat's newest message says, for its row.
pub fn preview_of(chat: &Chat) -> String {
    if let Some(notice) = &chat.last_notice {
        return crate::util::notice_text(notice, if chat.last_outgoing { None } else { chat.last_sender.as_deref() });
    }
    if chat.last_has_attachment {
        return s("attachment_label");
    }
    chat.last_body.clone().filter(|b| !b.is_empty()).unwrap_or_else(|| s("no_messages"))
}

fn section_header(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.set_selectable(false);
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    label.add_css_class("dim-label");
    margins(&label, 10, 8);
    row.set_child(Some(&label));
    row
}

fn empty_row(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.set_selectable(false);
    let label = wrapping_label(text, &["dim-label", "caption"]);
    margins(&label, 6, 12);
    row.set_child(Some(&label));
    row
}
