//! What can be done with a chat or a contact: calling, renaming, the safety number, the
//! disappearing-message timer, muting, blocking and deleting. One place for it, so the chat's
//! menu and a right-click in the chat list offer the same things and do them the same way.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use niix_app::NiixEngine;
use niix_app::core::store::{Chat, Contact, Id};
use niix_app::messages::Describe;

use crate::dialogs::{ask_text, choose, show_safety_number};
use niix_app::i18n::{tr, trf};

use crate::res::{s, sf};
use crate::ui::{confirm, toast};

/// Where calls stand with a contact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallAvailability {
    Ready,
    WaitingForThem,
    NotAllowed,
    NeedsVerification,
    Unavailable,
}

/// Calls are only between two verified contacts who have both allowed them.
pub fn call_availability(contact: Option<&Contact>) -> CallAvailability {
    match contact {
        None => CallAvailability::Unavailable,
        Some(c) if c.blocked || !c.accepted => CallAvailability::Unavailable,
        Some(c) if c.calls && c.they_allow_calls => CallAvailability::Ready,
        Some(c) if c.calls => CallAvailability::WaitingForThem,
        Some(c) if !c.verified => CallAvailability::NeedsVerification,
        Some(_) => CallAvailability::NotAllowed,
    }
}

/// What the choices depend on, read fresh before they're offered.
#[derive(Clone)]
pub struct State {
    pub chat: Chat,
    pub calls: CallAvailability,
}

impl State {
    pub fn group(&self) -> bool {
        self.chat.is_group()
    }

    pub fn blocked(&self) -> bool {
        self.chat.contact.as_ref().is_some_and(|c| c.blocked)
    }

    pub fn muted(&self) -> bool {
        self.chat.muted
    }

    pub fn calls_allowed_by_me(&self) -> bool {
        matches!(self.calls, CallAvailability::Ready | CallAvailability::WaitingForThem)
    }
}

/// One of the choices.
pub struct Item {
    pub label: String,
    pub destructive: bool,
    pub run: Box<dyn Fn()>,
}

/// The actions for one chat.
pub struct ConversationActions {
    engine: NiixEngine,
    conversation: Id,
    parent: gtk::Widget,
    on_changed: Rc<dyn Fn()>,
    on_gone: Rc<dyn Fn()>,
}

impl ConversationActions {
    pub fn new(
        engine: NiixEngine,
        conversation: Id,
        parent: &impl IsA<gtk::Widget>,
        on_changed: Rc<dyn Fn()>,
        on_gone: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        Rc::new(Self { engine, conversation, parent: parent.clone().upcast(), on_changed, on_gone })
    }

    /// None if the chat no longer exists or the database has been locked.
    pub fn load(&self) -> Option<State> {
        let chat = self.engine.chats().ok()?.into_iter().find(|c| c.conversation == self.conversation)?;
        let calls =
            if chat.is_group() { CallAvailability::Unavailable } else { call_availability(chat.contact.as_ref()) };
        Some(State { chat, calls })
    }

    /// The choices for `state`, in the order the chat's menu has them.
    pub fn items(self: &Rc<Self>, state: &State) -> Vec<Item> {
        let mut items = Vec::new();
        let mut add = |label: String, destructive: bool, run: fn(&Rc<Self>, &State)| {
            let (me, state) = (Rc::clone(self), state.clone());
            items.push(Item { label, destructive, run: Box::new(move || run(&me, &state)) });
        };
        if !state.group() && !state.blocked() {
            add(s("menu_voice_call"), false, Self::place_call);
            add(
                s(if state.calls_allowed_by_me() { "menu_calls_stop" } else { "menu_calls_allow" }),
                false,
                Self::toggle_calls_allowed,
            );
        }
        add(s(if state.group() { "menu_group_info" } else { "contact_profile_title" }), false, Self::open_info);
        add(s("menu_rename"), false, Self::rename);
        if !state.group() {
            add(s("action_safety_number"), false, |me, _| me.safety_number());
        }
        add(s("menu_disappearing"), false, |me, _| me.choose_timer());
        add(s(if state.muted() { "conversation_unmute" } else { "conversation_mute" }), false, Self::toggle_mute);
        if state.group() {
            add(tr("Clear messages"), true, Self::clear_messages);
            if !state.chat.left {
                add(tr("Leave group"), true, Self::leave_group);
            }
        } else {
            add(s(if state.blocked() { "menu_unblock" } else { "menu_block" }), false, Self::toggle_block);
            add(tr("Delete contact"), true, Self::delete_contact);
        }
        add(s("action_delete"), true, Self::delete);
        items
    }

    /// Deletes every message in the chat here; everyone else keeps theirs.
    pub fn clear_messages(self: &Rc<Self>, _state: &State) {
        let me = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(
                &me.parent,
                &tr("Clear messages?"),
                &tr("Every message in this chat is deleted from this computer. Everyone else keeps theirs."),
                &tr("Clear"),
                true,
            )
            .await
            {
                return;
            }
            if let Err(problem) = me.engine.clear_chat(me.conversation) {
                toast(&problem.describe());
            }
            (me.on_changed)();
        });
    }

    /// Leaves the group; its chat stays.
    pub fn leave_group(self: &Rc<Self>, _state: &State) {
        let me = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(&me.parent, &s("leave_group_title"), &s("leave_group_message"), &s("leave_group_confirm"), true)
                .await
            {
                return;
            }
            match me.engine.leave_group(me.conversation) {
                Ok(()) => toast(&s("toast_left_group")),
                Err(_) => toast(&s("toast_change_failed")),
            }
            (me.on_changed)();
        });
    }

    /// Deletes the contact with their chat. If they write again, they are someone new.
    pub fn delete_contact(self: &Rc<Self>, state: &State) {
        let Some(contact) = state.chat.contact.clone() else { return };
        let me = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(
                &me.parent,
                &trf("Delete {name}?", &[("name", &contact.name)]),
                &tr("The contact and the chat are deleted from this computer. If they write again, they show up as someone new."),
                &tr("Delete"),
                true,
            )
            .await
            {
                return;
            }
            if let Err(problem) = me.engine.delete_contact(contact.id) {
                toast(&problem.describe());
            }
            (me.on_gone)();
        });
    }

    /// Erases a contact's devices, after asking: for when theirs has been taken.
    pub fn wipe_them(self: &Rc<Self>, state: &State) {
        let Some(contact) = state.chat.contact.clone() else { return };
        let me = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(
                &me.parent,
                &s("remote_wipe_send"),
                &sf("remote_wipe_send_body", &[&contact.name]),
                &s("remote_wipe_send_confirm"),
                true,
            )
            .await
            {
                return;
            }
            // "Sent", not "wiped": nothing comes back, so anything stronger would be a guess.
            match me.engine.wipe_contact(contact.id) {
                Ok(()) => toast(&s("remote_wipe_sent")),
                Err(problem) => toast(&problem.describe()),
            }
        });
    }

    /// The contact's page: picture, name, address, verified or not, and everything that can be
    /// done with them.
    pub fn contact_info(self: &Rc<Self>) {
        let Some(state) = self.load() else { return };
        let Some(contact) = state.chat.contact.clone() else { return };
        let dialog = adw::PreferencesDialog::builder().title(s("contact_profile_title")).build();
        let page = adw::PreferencesPage::new();

        let picture = contact.has_picture.then(|| self.engine.contact_picture(contact.id)).flatten();
        let avatar = crate::util::avatar(96, &contact.name, picture.as_deref());
        let name = gtk::Label::builder()
            .label(&contact.name)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .selectable(true)
            .build();
        name.add_css_class("title-2");
        let standing = gtk::Label::builder()
            .label(s(if contact.verified { "contact_profile_verified" } else { "contact_profile_unverified" }))
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        standing.add_css_class(if contact.verified { "success" } else { "warning" });
        let top = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).margin_bottom(8).build();
        top.append(&avatar);
        top.append(&name);
        top.append(&standing);
        let head = adw::PreferencesGroup::new();
        head.add(&top);
        page.add(&head);

        let about = adw::PreferencesGroup::new();
        let text = contact.address.to_string();
        let address = adw::ActionRow::builder()
            .title(tr("Address"))
            .subtitle(text.as_str())
            .subtitle_selectable(true)
            .use_markup(false)
            .build();
        address.add_css_class("property");
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(s("action_copy"))
            .valign(gtk::Align::Center)
            .build();
        copy.add_css_class("flat");
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&text);
            toast(&s("toast_copied"));
        });
        address.add_suffix(&copy);
        about.add(&address);
        let status = if contact.blocked {
            tr("Blocked")
        } else if contact.accepted {
            tr("One of your contacts")
        } else {
            tr("Not one of your contacts")
        };
        about.add(&adw::ActionRow::builder().title(tr("Status")).subtitle(status).use_markup(false).build());
        page.add(&about);

        let actions = adw::PreferencesGroup::new();
        let link = |title: String, icon: &str, run: Box<dyn Fn()>| {
            let row = adw::ActionRow::builder().title(title).use_markup(false).activatable(true).build();
            row.add_suffix(&gtk::Image::from_icon_name(icon));
            let dialog = dialog.clone();
            row.connect_activated(move |_| {
                dialog.close();
                run();
            });
            row
        };
        let me = Rc::clone(self);
        actions.add(&link(s("action_safety_number"), "security-high-symbolic", Box::new(move || me.safety_number())));
        let (me, st) = (Rc::clone(self), state.clone());
        actions.add(&link(s("menu_rename"), "document-edit-symbolic", Box::new(move || me.rename(&st))));
        page.add(&actions);

        let switches = adw::PreferencesGroup::new();
        let muted = adw::SwitchRow::builder().title(s("conversation_mute")).active(state.muted()).build();
        let me = Rc::clone(self);
        muted.connect_active_notify(move |row| {
            if let Err(problem) = me.engine.set_muted(me.conversation, row.is_active()) {
                toast(&problem.describe());
            }
            (me.on_changed)();
        });
        switches.add(&muted);
        let calls = adw::SwitchRow::builder()
            .title(tr("Calls"))
            .subtitle(if contact.they_allow_calls { tr("They allow calls with you.") } else { String::new() })
            .active(contact.calls)
            .build();
        let (me, id) = (Rc::clone(self), contact.id);
        calls.connect_active_notify(move |row| {
            if let Err(problem) = me.engine.set_calls_allowed(id, row.is_active()) {
                toast(&problem.describe());
                row.set_active(false);
            }
            (me.on_changed)();
        });
        switches.add(&calls);
        let may_wipe = adw::SwitchRow::builder()
            .title(tr("Let them erase this device"))
            .subtitle(tr("They can now erase this device from theirs, if it is ever taken."))
            .active(contact.may_wipe)
            .build();
        let me = Rc::clone(self);
        may_wipe.connect_active_notify(move |row| {
            if let Err(problem) = me.engine.set_may_wipe(id, row.is_active()) {
                toast(&problem.describe());
            }
            (me.on_changed)();
        });
        switches.add(&may_wipe);
        let blocked = adw::SwitchRow::builder().title(s("menu_block")).active(contact.blocked).build();
        let me = Rc::clone(self);
        blocked.connect_active_notify(move |row| {
            if let Err(problem) = me.engine.set_blocked(id, row.is_active()) {
                toast(&problem.describe());
            }
            (me.on_changed)();
        });
        switches.add(&blocked);
        page.add(&switches);

        let danger = adw::PreferencesGroup::new();
        if contact.can_wipe {
            let (me, st) = (Rc::clone(self), state.clone());
            let wipe = link(s("remote_wipe_send"), "edit-delete-symbolic", Box::new(move || me.wipe_them(&st)));
            wipe.add_css_class("error");
            danger.add(&wipe);
        }
        let (me, st) = (Rc::clone(self), state.clone());
        let delete = link(tr("Delete contact"), "user-trash-symbolic", Box::new(move || me.delete_contact(&st)));
        delete.add_css_class("error");
        danger.add(&delete);
        page.add(&danger);

        dialog.add(&page);
        dialog.present(Some(&self.parent));
    }

    pub fn open_info(self: &Rc<Self>, state: &State) {
        if state.group() {
            let on_gone = Rc::clone(&self.on_gone);
            crate::contact_dialogs::group_info(&self.parent, &self.engine, self.conversation, on_gone);
        } else {
            self.contact_info();
        }
    }

    pub fn safety_number(self: &Rc<Self>) {
        let Some(contact) = self.load().and_then(|state| state.chat.contact.map(|c| c.id)) else { return };
        let on_changed = Rc::clone(&self.on_changed);
        show_safety_number(&self.parent, &self.engine, contact, move || on_changed());
    }

    pub fn rename(self: &Rc<Self>, state: &State) {
        let me = Rc::clone(self);
        let state = state.clone();
        glib::spawn_future_local(async move {
            let Some(name) = ask_text(
                &me.parent,
                &s("menu_rename"),
                "",
                &state.chat.title,
                &s("hint_contact_name"),
                &s("dialog_save"),
                64,
            )
            .await
            else {
                return;
            };
            if name.is_empty() {
                return;
            }
            let done = if state.group() {
                me.engine.rename_group(me.conversation, &name)
            } else {
                match &state.chat.contact {
                    Some(contact) => me.engine.rename_contact(contact.id, &name),
                    None => return,
                }
            };
            if let Err(problem) = done {
                toast(&problem.describe());
            }
            (me.on_changed)();
        });
    }

    pub fn choose_timer(self: &Rc<Self>) {
        let me = Rc::clone(self);
        glib::spawn_future_local(async move {
            let labels = vec![s("timer_off"), s("timer_5min"), s("timer_1hour"), s("timer_1day"), s("timer_1week")];
            let seconds = [0u32, 5 * 60, 60 * 60, 24 * 60 * 60, 7 * 24 * 60 * 60];
            let Some(index) = choose(&me.parent, &s("timer_title"), &s("timer_limits_note"), &labels).await else {
                return;
            };
            let Some(&secs) = seconds.get(index) else { return };
            match me.engine.set_timer(me.conversation, secs) {
                Ok(()) => toast(&s("toast_timer_set")),
                Err(problem) => toast(&problem.describe()),
            }
            (me.on_changed)();
        });
    }

    /// Calls if this side allows it, otherwise says what's missing and offers to allow it.
    pub fn place_call(self: &Rc<Self>, state: &State) {
        let fresh = self.load().map_or(CallAvailability::Unavailable, |s| s.calls);
        match fresh {
            // Waiting only means their "I allow calls" hasn't reached this device, which over
            // Tor can lag. Their device decides, and refuses before ringing if they haven't.
            CallAvailability::Ready | CallAvailability::WaitingForThem => {
                if let Err(problem) = self.engine.start_call(self.conversation)
                    && self.engine.calls().is_empty()
                {
                    toast(&format!("{} {}", s("call_failed"), problem.describe()));
                }
            }
            CallAvailability::NeedsVerification => toast(&s("calls_need_verification")),
            CallAvailability::NotAllowed => self.allow_calls(state),
            CallAvailability::Unavailable => toast(&s("calls_unavailable")),
        }
    }

    fn allow_calls(self: &Rc<Self>, state: &State) {
        let me = Rc::clone(self);
        let state = state.clone();
        glib::spawn_future_local(async move {
            if !confirm(
                &me.parent,
                &s("calls_allow_title"),
                &sf("calls_allow_body", &[&state.chat.title]),
                &s("call_allow_action"),
                false,
            )
            .await
            {
                return;
            }
            let Some(contact) = state.chat.contact.as_ref().map(|c| c.id) else { return };
            let ok = me.engine.set_calls_allowed(contact, true).is_ok();
            toast(&s(if ok { "calls_allowed_toast" } else { "calls_need_verification" }));
            (me.on_changed)();
        });
    }

    pub fn toggle_calls_allowed(self: &Rc<Self>, state: &State) {
        if state.calls_allowed_by_me() {
            if let Some(contact) = state.chat.contact.as_ref().map(|c| c.id) {
                let _ = self.engine.set_calls_allowed(contact, false);
            }
            toast(&s("calls_stopped_toast"));
            (self.on_changed)();
            return;
        }
        match self.load().map_or(CallAvailability::Unavailable, |s| s.calls) {
            CallAvailability::NeedsVerification => toast(&s("calls_need_verification")),
            CallAvailability::Unavailable => toast(&s("calls_unavailable")),
            _ => self.allow_calls(state),
        }
    }

    pub fn toggle_mute(self: &Rc<Self>, state: &State) {
        let mute = !state.muted();
        match self.engine.set_muted(self.conversation, mute) {
            Ok(()) => toast(&s(if mute { "conversation_muted" } else { "conversation_unmuted" })),
            Err(problem) => toast(&problem.describe()),
        }
        (self.on_changed)();
    }

    pub fn toggle_block(self: &Rc<Self>, state: &State) {
        let Some(contact) = state.chat.contact.as_ref().map(|c| c.id) else { return };
        if state.blocked() {
            let _ = self.engine.set_blocked(contact, false);
            toast(&s("toast_unblocked"));
            (self.on_changed)();
        } else {
            let _ = self.engine.set_blocked(contact, true);
            toast(&s("toast_blocked"));
            (self.on_gone)();
        }
    }

    pub fn delete(self: &Rc<Self>, state: &State) {
        let me = Rc::clone(self);
        let state = state.clone();
        glib::spawn_future_local(async move {
            let body = if state.group() {
                s("delete_conversation_group_message")
            } else {
                sf("delete_conversation_message", &[&state.chat.title])
            };
            if !confirm(&me.parent, &s("delete_conversation_title"), &body, &s("action_delete"), true).await {
                return;
            }
            let done = if state.group() {
                me.engine.delete_group(me.conversation)
            } else {
                me.engine.clear_chat(me.conversation)
            };
            if let Err(problem) = done {
                toast(&problem.describe());
            }
            (me.on_gone)();
        });
    }
}
