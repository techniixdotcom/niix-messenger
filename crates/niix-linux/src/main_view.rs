//! The chats: the list on the left, the open chat on the right.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};
use niix_app::NiixEngine;
use niix_app::core::devices::Standing;
use niix_app::core::engine::{CallEnd, CallState, Event};
use niix_app::core::store::{Chat, Id};
use niix_app::i18n::{tr, trf, trn};
use niix_app::messages::Describe;

use crate::call_view::CallWindow;
use crate::chat::ChatPane;
use crate::shell::Shell;
use crate::{dialogs, util};

/// What reaches the window from the engine's side.
enum Signal {
    /// Something specific changed.
    Event(Event),
    /// So much changed that events were dropped: read everything again.
    Everything,
}

/// The main view.
pub struct MainView {
    /// The window it is in.
    pub shell: Weak<Shell>,
    /// The engine.
    pub engine: NiixEngine,
    split: adw::NavigationSplitView,
    list: gtk::ListBox,
    banner: adw::Banner,
    unlinked: adw::Banner,
    update: adw::Banner,
    install: RefCell<Option<async_channel::Sender<()>>>,
    content: adw::NavigationPage,
    chats: RefCell<Vec<Chat>>,
    pane: RefCell<Option<Rc<ChatPane>>>,
    call: RefCell<Option<Rc<CallWindow>>>,
    closed: Cell<bool>,
}

impl MainView {
    /// Builds the view and starts following the engine.
    pub fn new(shell: &Rc<Shell>, engine: NiixEngine) -> Rc<Self> {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
        list.add_css_class("navigation-sidebar");
        list.set_placeholder(Some(
            &adw::StatusPage::builder()
                .title(tr("No chats yet"))
                .description(tr("Add someone with their contact code, or give them yours. Groups are under the menu."))
                .build(),
        ));
        let banner = adw::Banner::new(&tr("Connecting to Tor…"));
        let unlinked = adw::Banner::builder()
            .title(tr("This device was unlinked from its account"))
            .button_label(tr("Delete everything"))
            .build();

        let menu = gio::Menu::new();
        menu.append(Some(tr("New message").as_str()), Some("main.contacts"));
        menu.append(Some(tr("New group").as_str()), Some("main.new-group"));
        menu.append(Some(tr("My contact code").as_str()), Some("main.my-code"));
        menu.append(Some(tr("Check for messages").as_str()), Some("main.refresh"));
        menu.append(Some(tr("Settings").as_str()), Some("main.settings"));
        menu.append(Some(tr("Lock").as_str()), Some("win.lock"));
        menu.append(Some(tr("Quit").as_str()), Some("app.quit"));
        let header = adw::HeaderBar::new();
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(tr("Add contact"))
            .action_name("main.add")
            .build();
        header.pack_start(&add);
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .tooltip_text(tr("Menu"))
                .menu_model(&menu)
                .build(),
        );
        let erase = gtk::Button::builder()
            .icon_name("user-trash-full-symbolic")
            .tooltip_text(tr("Delete everything"))
            .action_name("main.wipe")
            .build();
        erase.add_css_class("error");
        header.pack_end(&erase);

        let sidebar = adw::ToolbarView::new();
        sidebar.add_top_bar(&header);
        let update = adw::Banner::builder().title(tr("A new version of NiiX is ready")).button_label("Update").build();
        sidebar.add_top_bar(&update);
        sidebar.add_top_bar(&unlinked);
        sidebar.add_top_bar(&banner);
        sidebar.set_content(Some(
            &gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).build(),
        ));

        let content = adw::NavigationPage::builder().title("NiiX").child(&placeholder()).build();
        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::builder().title("NiiX").child(&sidebar).build())
            .content(&content)
            .min_sidebar_width(260.0)
            .max_sidebar_width(360.0)
            .build();
        // Narrow windows show one pane at a time, like a phone.
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            640.0,
            adw::LengthUnit::Sp,
        ));
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        shell.window.add_breakpoint(breakpoint);

        let view = Rc::new(Self {
            shell: Rc::downgrade(shell),
            engine,
            split,
            list,
            banner,
            unlinked,
            update,
            install: RefCell::new(None),
            content,
            chats: RefCell::new(Vec::new()),
            pane: RefCell::new(None),
            call: RefCell::new(None),
            closed: Cell::new(false),
        });
        view.add_actions(shell);
        view.list.connect_row_activated(glib::clone!(
            #[weak]
            view,
            move |_, row| {
                let chosen =
                    usize::try_from(row.index()).ok().and_then(|i| view.chats.borrow().get(i).map(|c| c.conversation));
                if let Some(conversation) = chosen {
                    view.open(conversation);
                }
            }
        ));
        view.unlinked.connect_button_clicked(glib::clone!(
            #[weak]
            view,
            move |_| dialogs::wipe(&view)
        ));
        view.follow_updates(shell);
        view.follow_engine(shell);
        view.follow_tor();
        // Reading happens when the window is looked at, not merely when a message arrives.
        shell.window.connect_is_active_notify(glib::clone!(
            #[weak]
            view,
            move |window| {
                if window.is_active() {
                    view.mark_open_chat_read();
                }
            }
        ));
        view.reload();
        view
    }

    /// The widget to put in the window.
    pub fn widget(&self) -> &adw::NavigationSplitView {
        &self.split
    }

    /// Stops following the engine. The view is not used again.
    pub fn close(&self) {
        self.closed.set(true);
        self.pane.borrow_mut().take();
        if let Some(shell) = self.shell.upgrade() {
            shell.window.insert_action_group("main", None::<&gio::SimpleActionGroup>);
            shell.window.insert_action_group("chat", None::<&gio::SimpleActionGroup>);
        }
    }

    /// Reads the chat list again.
    pub fn reload(self: &Rc<Self>) {
        self.unlinked.set_revealed(self.engine.standing() == Standing::Unlinked);
        let Ok(chats) = self.engine.chats() else { return };
        let open = self.pane.borrow().as_ref().map(|p| p.conversation);
        self.list.remove_all();
        for chat in &chats {
            let picture = match &chat.contact {
                Some(contact) if contact.has_picture => self.engine.contact_picture(contact.id),
                Some(_) => None,
                None if chat.has_picture => self.engine.group_picture(chat.conversation),
                None => None,
            };
            let row = chat_row(chat, picture.as_deref());
            self.attach_menu(&row, chat);
            self.list.append(&row);
            if Some(chat.conversation) == open {
                self.list.select_row(Some(&row));
            }
        }
        // The open chat may be gone: its contact was deleted.
        if open.is_some_and(|open| !chats.iter().any(|c| c.conversation == open)) {
            self.close_chat();
        }
        if let Some(shell) = self.shell.upgrade() {
            shell.set_unread(chats.iter().fold(0u32, |sum, c| sum.saturating_add(c.unread)));
        }
        *self.chats.borrow_mut() = chats;
    }

    /// The chat's menu on its row: right-click, a long press on a touch screen, or the Menu key.
    fn attach_menu(self: &Rc<Self>, row: &gtk::ListBoxRow, chat: &Chat) {
        let conversation = chat.conversation;
        let menu = crate::chat::chat_menu(chat, "row", true);
        let show = {
            let view = Rc::downgrade(self);
            let menu = menu.clone();
            move |row: &gtk::ListBoxRow, at: Option<(f64, f64)>| {
                let Some(view) = view.upgrade() else { return };
                view.pop_menu(row, &menu, conversation, at);
            }
        };

        let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        let on_click = show.clone();
        click.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(row) = gesture.widget().and_downcast::<gtk::ListBoxRow>() {
                on_click(&row, Some((x, y)));
            }
        });
        row.add_controller(click);

        let press = gtk::GestureLongPress::builder().touch_only(true).build();
        let on_press = show.clone();
        press.connect_pressed(move |gesture, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(row) = gesture.widget().and_downcast::<gtk::ListBoxRow>() {
                on_press(&row, Some((x, y)));
            }
        });
        row.add_controller(press);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let menu_key = key == gtk::gdk::Key::Menu
                || (key == gtk::gdk::Key::F10 && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK));
            if !menu_key {
                return glib::Propagation::Proceed;
            }
            if let Some(row) = controller.widget().and_downcast::<gtk::ListBoxRow>() {
                show(&row, None);
            }
            glib::Propagation::Stop
        });
        row.add_controller(keys);
    }

    /// Shows a chat's menu on its row. Choosing an entry opens the chat and does it there, so
    /// the list and the open chat behave the same.
    fn pop_menu(self: &Rc<Self>, row: &gtk::ListBoxRow, menu: &gio::Menu, conversation: Id, at: Option<(f64, f64)>) {
        let popover = gtk::PopoverMenu::from_model(Some(menu));
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        if let Some((x, y)) = at {
            #[allow(clippy::cast_possible_truncation)]
            popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        }
        popover.set_parent(row);

        // The popover goes before anything else happens: the row it hangs on is replaced when
        // the list reloads.
        let release = |popover: &gtk::PopoverMenu| {
            if popover.parent().is_some() {
                popover.unparent();
            }
        };
        let actions = gio::SimpleActionGroup::new();
        for name in crate::chat::CHAT_ACTIONS {
            let action = gio::SimpleAction::new(name, None);
            let view = Rc::downgrade(self);
            let popover = popover.downgrade();
            action.connect_activate(move |_, _| {
                let (view, popover) = (view.clone(), popover.clone());
                glib::idle_add_local_once(move || {
                    if let Some(popover) = popover.upgrade() {
                        release(&popover);
                    }
                    let Some(view) = view.upgrade() else { return };
                    view.open(conversation);
                    let pane = view.pane.borrow().clone();
                    if let Some(pane) = pane.filter(|p| p.conversation == conversation) {
                        pane.actions().activate_action(name, None);
                    }
                });
            });
            actions.add_action(&action);
        }
        popover.insert_action_group("row", Some(&actions));
        popover.connect_closed(move |popover| {
            let popover = popover.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(popover) = popover.upgrade() {
                    release(&popover);
                }
            });
        });
        popover.popup();
    }

    /// Opens a chat in the right-hand pane.
    pub fn open(self: &Rc<Self>, conversation: Id) {
        let Some(chat) =
            self.engine.chats().ok().and_then(|all| all.into_iter().find(|c| c.conversation == conversation))
        else {
            return;
        };
        let pane = ChatPane::new(self, &chat);
        self.content.set_title(&chat.title);
        self.content.set_child(Some(pane.widget()));
        if let Some(shell) = self.shell.upgrade() {
            shell.window.insert_action_group("chat", Some(pane.actions()));
        }
        *self.pane.borrow_mut() = Some(pane);
        self.split.set_show_content(true);
        self.mark_open_chat_read();
        self.reload();
    }

    /// Sets the title of the open chat's page.
    pub fn set_title(&self, title: &str) {
        self.content.set_title(title);
    }

    /// Closes the open chat, if any.
    pub fn close_chat(&self) {
        self.pane.borrow_mut().take();
        self.content.set_title("NiiX");
        self.content.set_child(Some(&placeholder()));
        self.split.set_show_content(false);
    }

    /// A short message at the bottom of the window.
    pub fn toast(&self, text: &str) {
        if let Some(shell) = self.shell.upgrade() {
            shell.toast(text);
        }
    }

    fn add_actions(self: &Rc<Self>, shell: &Rc<Shell>) {
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = view)]
                self,
                move |_, _| run(&view)
            ));
            group.add_action(&action);
        };
        add("add", dialogs::add_contact);
        add("new-group", dialogs::new_group);
        add("my-code", dialogs::my_code);
        add("settings", dialogs::settings);
        add("wipe", dialogs::wipe);
        add("contacts", crate::people::contacts);
        add("refresh", |view| {
            if !view.engine.transport().progress().ready {
                view.toast(&tr("Not connected yet. New messages will arrive once the connection is up."));
                return;
            }
            match view.engine.retry_now() {
                Ok(()) => view.toast(&tr("Still checking. Anything new will appear when it arrives.")),
                Err(problem) => view.toast(&problem.describe()),
            }
        });
        shell.window.insert_action_group("main", Some(&group));
        if let Some(application) = shell.window.application() {
            application.set_accels_for_action("main.refresh", &["<Control>r", "F5"]);
            application.set_accels_for_action("main.contacts", &["<Control>n"]);
        }
    }

    fn mark_open_chat_read(self: &Rc<Self>) {
        let active = self.shell.upgrade().is_some_and(|s| s.window.is_active());
        let open = self.pane.borrow().as_ref().map(|p| p.conversation);
        if let (true, Some(conversation)) = (active, open) {
            let had_unread = self.chats.borrow().iter().any(|c| c.conversation == conversation && c.unread > 0);
            let _ = self.engine.mark_read(conversation);
            if had_unread {
                self.reload();
            }
        }
    }

    /// Carries the engine's events from its threads to this one.
    fn follow_engine(self: &Rc<Self>, shell: &Rc<Shell>) {
        let (tx, rx) = async_channel::unbounded();
        let mut events = self.engine.events();
        shell.app.runtime().spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let signal = match events.recv().await {
                    Ok(event) => Signal::Event(event),
                    Err(RecvError::Lagged(_)) => Signal::Everything,
                    Err(RecvError::Closed) => return,
                };
                if tx.send(signal).await.is_err() {
                    return;
                }
            }
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(signal) = rx.recv().await {
                let Some(view) = weak.upgrade() else { return };
                if view.closed.get() {
                    return;
                }
                view.on_signal(&signal);
            }
        });
    }

    fn on_signal(self: &Rc<Self>, signal: &Signal) {
        let pane = self.pane.borrow().clone();
        match signal {
            Signal::Event(Event::MessageReceived { conversation, .. }) => {
                if let Some(pane) = pane.filter(|p| p.conversation == *conversation) {
                    pane.reload();
                    self.mark_open_chat_read();
                }
                if !self.engine.is_muted(*conversation) {
                    self.notify();
                }
            }
            Signal::Event(Event::ContactRequest { .. }) => {}
            Signal::Event(Event::IdentityChanged { contact }) => {
                if let Ok(contact) = self.engine.contact(*contact) {
                    self.toast(&trf(
                        "{name}'s safety number changed. Open the chat to check it.",
                        &[("name", &contact.name)],
                    ));
                }
                if let Some(pane) = pane {
                    pane.refresh_contact();
                }
            }
            Signal::Event(Event::GroupChanged { conversation }) => {
                if let Some(pane) = pane.filter(|p| p.conversation == *conversation) {
                    pane.refresh_contact();
                    pane.reload();
                }
            }
            Signal::Event(Event::Call(info)) => {
                let open = self.call.borrow().clone().filter(|w| w.id() == info.id);
                match open {
                    Some(window) => window.update(info.clone()),
                    None if !matches!(info.state, CallState::Ended(_)) => {
                        *self.call.borrow_mut() = Some(CallWindow::open(self, info.clone()));
                    }
                    None => {}
                }
                match info.state {
                    CallState::Incoming => self.notify_call(&tr("Incoming call")),
                    CallState::Ended(CallEnd::Missed) => self.notify_call(&tr("Missed call")),
                    _ => {}
                }
            }
            Signal::Event(Event::WipeRequested) => {
                // Already erased by the time this is heard: leave for the setup screen.
                if let Some(shell) = self.shell.upgrade() {
                    let _ = shell.app.wipe();
                    shell.restart();
                }
                return;
            }
            Signal::Event(Event::DevicesChanged) => {
                if self.engine.standing() == Standing::Unlinked {
                    self.toast(&tr("The main device unlinked this one. Nothing more can be sent from here."));
                }
            }
            Signal::Event(
                Event::MessageChanged { .. }
                | Event::TimerChanged { .. }
                | Event::MessagesExpired
                | Event::AttachmentChanged { .. }
                | Event::Synced { .. }
                | Event::MessageDeleted { .. }
                | Event::ContactOnline
                | Event::ContactsChanged,
            )
            | Signal::Everything => {
                if let Some(pane) = pane {
                    pane.reload();
                }
            }
        }
        self.reload();
    }

    /// A desktop notification, when the window isn't the one being looked at. It never says who
    /// wrote or what: notifications are kept by the desktop and shown on lock screens.
    fn notify(&self) {
        let Some(shell) = self.shell.upgrade() else { return };
        if shell.window.is_active() {
            return;
        }
        if let Some(application) = shell.window.application() {
            let notification = gio::Notification::new("NiiX");
            notification.set_body(Some(tr("New message").as_str()));
            application.send_notification(Some("message"), &notification);
        }
    }

    /// Offers updates as Flatpak finds them: install, then restart into the new version.
    fn follow_updates(self: &Rc<Self>, shell: &Rc<Shell>) {
        if !crate::updates::in_flatpak() {
            return;
        }
        let (tx, rx) = async_channel::unbounded();
        *self.install.borrow_mut() = Some(crate::updates::watch(shell.app.runtime(), tx));
        self.update.connect_button_clicked(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |banner| {
                if banner.button_label().as_deref() == Some(tr("Restart").as_str()) {
                    view.restart_into_update();
                    return;
                }
                let sender = view.install.borrow().clone();
                if let Some(sender) = sender {
                    let _ = sender.try_send(());
                    banner.set_title(&tr("Updating…"));
                    banner.set_button_label(None);
                }
            }
        ));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(news) = rx.recv().await {
                let Some(view) = weak.upgrade() else { return };
                match news {
                    crate::updates::News::Available => {
                        view.update.set_title(&tr("A new version of NiiX is ready"));
                        view.update.set_button_label(Some(tr("Update").as_str()));
                    }
                    crate::updates::News::Installing(percent) => {
                        view.update.set_title(&trf("Updating… {percent}%", &[("percent", &percent.to_string())]));
                        view.update.set_button_label(None);
                    }
                    crate::updates::News::Installed => {
                        view.update.set_title(&tr("Updated. Restart NiiX to use the new version."));
                        view.update.set_button_label(Some(tr("Restart").as_str()));
                    }
                    crate::updates::News::Failed(problem) => {
                        view.update.set_title(&trf("The update failed: {problem}", &[("problem", &problem)]));
                        view.update.set_button_label(Some(tr("Try again").as_str()));
                    }
                }
                view.update.set_revealed(true);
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
            let outcome = rx.recv().await.unwrap_or_else(|_| Err("restart failed".to_owned()));
            let Some(shell) = weak.upgrade() else { return };
            match outcome {
                Ok(()) => {
                    if let Some(application) = shell.window.application() {
                        application.quit();
                    }
                }
                Err(_) => shell.toast(&tr("Couldn't restart. Close NiiX and open it again.")),
            }
        });
    }

    /// A call's window has closed.
    pub fn call_closed(&self, id: u64) {
        let mut call = self.call.borrow_mut();
        if call.as_ref().is_some_and(|w| w.id() == id) {
            *call = None;
        }
    }

    /// A desktop notification about a call. Like a message's, it never says who.
    fn notify_call(&self, text: &str) {
        let Some(shell) = self.shell.upgrade() else { return };
        if let Some(application) = shell.window.application() {
            let notification = gio::Notification::new("NiiX");
            notification.set_body(Some(text));
            notification.set_priority(gio::NotificationPriority::Urgent);
            application.send_notification(Some("call"), &notification);
        }
    }

    /// Keeps the "Connecting to Tor" banner honest.
    fn follow_tor(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let update = move || {
            let Some(view) = weak.upgrade().filter(|v| !v.closed.get()) else {
                return glib::ControlFlow::Break;
            };
            let progress = view.engine.transport().progress();
            if progress.ready {
                if view.banner.is_revealed() {
                    view.banner.set_revealed(false);
                    // Whatever was waiting for the network can go now.
                    let _ = view.engine.retry_now();
                }
            } else {
                view.banner
                    .set_title(&trf("Connecting to Tor… {percent}%", &[("percent", &progress.percent.to_string())]));
                view.banner.set_revealed(true);
            }
            glib::ControlFlow::Continue
        };
        update();
        glib::timeout_add_seconds_local(1, update);
    }
}

fn placeholder() -> adw::ToolbarView {
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.set_content(Some(
        &adw::StatusPage::builder()
            .title("NiiX")
            .description(tr("Choose a chat, or add someone with the + button."))
            .build(),
    ));
    view
}

fn chat_row(chat: &Chat, picture: Option<&[u8]>) -> gtk::ListBoxRow {
    let name = gtk::Label::builder()
        .label(&chat.title)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .hexpand(true)
        .build();
    name.add_css_class("heading");
    let time = gtk::Label::new(Some(&util::friendly_time(chat.last_at)));
    time.add_css_class("meta");
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top.append(&name);
    top.append(&time);

    let blocked = chat.contact.as_ref().is_some_and(|c| c.blocked);
    let preview = if blocked {
        tr("Blocked")
    } else if !chat.accepted {
        if chat.is_group() {
            tr("Added you to a group")
        } else if chat.contact.as_ref().is_some_and(|c| c.verified) {
            tr("Wants to talk to you")
        } else {
            trf("Not verified · {text}", &[("text", &tr("Wants to talk to you"))])
        }
    } else if let Some(notice) = &chat.last_notice {
        util::notice_text(notice, if chat.last_outgoing { None } else { chat.last_sender.as_deref() })
    } else {
        let what = match &chat.last_body {
            Some(body) if chat.last_voice && body.trim().is_empty() => Some(tr("Voice message")),
            Some(body) if chat.last_has_attachment && body.trim().is_empty() => Some(tr("Attachment")),
            Some(body) => Some(first_line(body)),
            None => None,
        };
        match (what, chat.last_sender.as_deref()) {
            (Some(text), _) if chat.last_outgoing => trf("You: {text}", &[("text", &text)]),
            (Some(text), Some(sender)) if chat.is_group() => format!("{sender}: {text}"),
            (Some(text), _) => text,
            (None, _) if chat.is_group() => {
                trn("{count} member", "{count} members", u64::from(chat.members.saturating_add(1)), &[])
            }
            (None, _) => tr("No messages yet"),
        }
    };
    let preview = gtk::Label::builder()
        .label(&preview)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .hexpand(true)
        .build();
    preview.add_css_class("dim-label");
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom.append(&preview);
    if chat.unread > 0 {
        let badge = gtk::Label::new(Some(&chat.unread.min(999).to_string()));
        badge.add_css_class("unread");
        badge.set_valign(gtk::Align::Center);
        bottom.append(&badge);
    }

    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    text.append(&top);
    text.append(&bottom);
    let line = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    line.append(&crate::util::avatar(40, &chat.title, picture));
    line.append(&text);
    gtk::ListBoxRow::builder().child(&line).build()
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().chars().take(120).collect()
}
