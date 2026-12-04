//! Starting a conversation (adding a contact by code, or making a group), this account's own
//! code, and a group's members.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use niix_app::NiixEngine;
use niix_app::core::account::ContactCode;
use niix_app::core::devices::{LinkCode, MAX_LINKED_DEVICES};
use niix_app::core::engine::EngineError;
use niix_app::core::store::{Contact, Id};
use niix_app::messages::Describe;

use niix_app::i18n::tr;

use crate::res::{s, sf};
use crate::ui::{confirm, margins, toast, vbox, wrapping_label};

/// A dialog with a header bar and scrolling content, the shape most of these share.
struct Frame {
    dialog: adw::Dialog,
    header: adw::HeaderBar,
    view: adw::ToolbarView,
}

fn frame(title: &str, width: i32, height: i32) -> Frame {
    let dialog = adw::Dialog::builder().title(title).content_width(width).content_height(height).build();
    let header = adw::HeaderBar::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    dialog.set_child(Some(&view));
    Frame { dialog, header, view }
}

fn pill(label: &str, suggested: bool) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    if suggested {
        button.add_css_class("suggested-action");
    }
    button.add_css_class("pill");
    button.set_halign(gtk::Align::Center);
    button
}

fn window_of(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Window> {
    widget.root().and_then(|r| r.downcast::<gtk::Window>().ok())
}

/// Starting a conversation: adding a contact from their code (pasted, or read from a picture of
/// their QR code), or making a group from existing contacts. A device link code pasted here is
/// recognised and offered as linking instead.
pub fn new_chat(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine, on_open: impl Fn(Id) + 'static) {
    let on_open: Rc<dyn Fn(Id)> = Rc::new(on_open);
    let f = frame(&s("new_message_title"), 520, 640);
    let stack = adw::ViewStack::new();
    let switcher = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build();
    f.header.set_title_widget(Some(&switcher));
    let busy = Rc::new(Cell::new(false));

    // Adding by code.
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    group.set_description(Some(&s("add_contact_hint")));
    let name_row = adw::EntryRow::builder().title(s("hint_contact_name")).build();
    let code_row = adw::EntryRow::builder().title(s("hint_share_code")).build();
    let paste = gtk::Button::from_icon_name("edit-paste-symbolic");
    paste.set_tooltip_text(Some(&s("action_paste")));
    paste.add_css_class("flat");
    paste.set_valign(gtk::Align::Center);
    paste.connect_clicked(glib::clone!(
        #[weak]
        code_row,
        move |_| {
            let clipboard = code_row.clipboard();
            glib::spawn_future_local(async move {
                if let Ok(Some(text)) = clipboard.read_text_future().await {
                    let text = text.trim();
                    if !text.is_empty() {
                        code_row.set_text(text);
                    }
                }
            });
        }
    ));
    let image = gtk::Button::from_icon_name("image-x-generic-symbolic");
    image.set_tooltip_text(Some(&s("desktop_read_qr_image")));
    image.add_css_class("flat");
    image.set_valign(gtk::Align::Center);
    let dialog = f.dialog.clone();
    image.connect_clicked(glib::clone!(
        #[weak]
        code_row,
        #[weak]
        dialog,
        move |_| {
            let chooser = gtk::FileDialog::builder().title(s("desktop_read_qr_image")).modal(true).build();
            let window = window_of(&dialog);
            glib::spawn_future_local(async move {
                let Ok(file) = chooser.open_future(window.as_ref()).await else { return };
                let Some(path) = file.path() else { return };
                let text = gtk::gio::spawn_blocking(move || crate::qr_view::read_code(&path)).await.ok().flatten();
                match text {
                    Some(text) => {
                        code_row.set_text(&text);
                        toast(&s("scan_captured"));
                    }
                    None => toast(&s("desktop_no_qr_found")),
                }
            });
        }
    ));
    code_row.add_suffix(&paste);
    code_row.add_suffix(&image);
    group.add(&name_row);
    group.add(&code_row);
    page.add(&group);

    let add = pill(&s("action_add_contact"), true);
    let mine = pill(&s("action_show_my_code"), false);
    mine.set_margin_top(12);
    let column = vbox(6);
    column.append(&add);
    column.append(&mine);
    let buttons = adw::PreferencesGroup::new();
    buttons.add(&column);
    page.add(&buttons);
    let add_contact = {
        let (engine, dialog, busy, on_open) = (engine.clone(), f.dialog.clone(), Rc::clone(&busy), Rc::clone(&on_open));
        let (name_row, code_row) = (name_row.clone(), code_row.clone());
        Rc::new(move || {
            if busy.get() {
                return;
            }
            let code = code_row.text().trim().to_owned();
            let name = name_row.text().trim().to_owned();
            if code.is_empty() {
                toast(&s("add_contact_need_code"));
                return;
            }
            if let Ok(link) = LinkCode::parse(&code) {
                let closer = dialog.clone();
                link_device(&dialog, &engine, link, move || {
                    closer.close();
                });
                return;
            }
            let Ok(parsed) = ContactCode::parse(&code) else {
                toast(&sf(
                    "toast_failed",
                    &[&niix_app::i18n::tr("That isn't a contact code. Check it and try again.")],
                ));
                return;
            };
            // Without a name, the start of their code tells them apart until renamed.
            let name = if name.is_empty() {
                parsed.address.to_string().chars().filter(char::is_ascii_alphanumeric).take(8).collect()
            } else {
                name
            };
            busy.set(true);
            let added = engine.add_contact(&parsed, &name).and_then(|contact| engine.conversation_with(contact));
            busy.set(false);
            match added {
                Ok(conversation) => {
                    toast(&s("toast_contact_added"));
                    dialog.close();
                    on_open(conversation);
                }
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
        })
    };
    let run = Rc::clone(&add_contact);
    add.connect_clicked(move |_| run());
    let run = Rc::clone(&add_contact);
    code_row.connect_entry_activated(move |_| run());
    let (engine_mine, dialog) = (engine.clone(), f.dialog.clone());
    mine.connect_clicked(move |_| my_code(&dialog, &engine_mine));
    stack.add_titled_with_icon(&page, Some("code"), &s("tab_enter_code"), "contact-new-symbolic");

    // Making a group.
    let page = adw::PreferencesPage::new();
    let name_group = adw::PreferencesGroup::new();
    let group_name = adw::EntryRow::builder().title(s("hint_group_name")).build();
    name_group.add(&group_name);
    page.add(&name_group);
    let members = adw::PreferencesGroup::builder().title(s("create_group_pick")).build();
    page.add(&members);
    let checks: Rc<RefCell<Vec<(gtk::CheckButton, Id)>>> = Rc::new(RefCell::new(Vec::new()));
    let mut contacts: Vec<Contact> =
        engine.contacts().unwrap_or_default().into_iter().filter(|c| c.accepted && !c.blocked).collect();
    contacts.sort_by_key(|c| c.name.to_lowercase());
    if contacts.is_empty() {
        members.add(&wrapping_label(&s("create_group_no_contacts"), &["dim-label"]));
    }
    for contact in contacts {
        let row = adw::ActionRow::builder().title(&contact.name).use_markup(false).build();
        let check = gtk::CheckButton::new();
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        checks.borrow_mut().push((check, contact.id));
        members.add(&row);
    }
    let create = pill(&s("action_create_group"), true);
    let buttons = adw::PreferencesGroup::new();
    buttons.add(&create);
    page.add(&buttons);
    let (engine_group, dialog, busy_group, on_open_group) =
        (engine.clone(), f.dialog.clone(), Rc::clone(&busy), Rc::clone(&on_open));
    create.connect_clicked(move |button| {
        if busy_group.get() {
            return;
        }
        let name = group_name.text().trim().to_owned();
        if name.is_empty() {
            toast(&s("create_group_need_name"));
            return;
        }
        let chosen: Vec<Id> = checks.borrow().iter().filter(|(c, _)| c.is_active()).map(|(_, id)| *id).collect();
        if chosen.is_empty() {
            toast(&s("create_group_need_members"));
            return;
        }
        busy_group.set(true);
        button.set_sensitive(false);
        button.set_label(&s("create_group_creating"));
        let made = engine_group.create_group(&name, &chosen);
        busy_group.set(false);
        match made {
            Ok(conversation) => {
                toast(&s("create_group_done"));
                dialog.close();
                on_open_group(conversation);
            }
            Err(problem) => {
                button.set_sensitive(true);
                button.set_label(&s("action_create_group"));
                toast(&sf("toast_failed", &[&problem.describe()]));
            }
        }
    });
    stack.add_titled_with_icon(&page, Some("group"), &s("create_group_title"), "system-users-symbolic");
    f.view.set_content(Some(&stack));
    f.dialog.present(Some(parent));
}

/// "New message": the contacts, searchable, to start writing to one; or adding someone new.
pub fn contacts(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine, on_open: impl Fn(Id) + 'static) {
    let on_open: Rc<dyn Fn(Id)> = Rc::new(on_open);
    let mut people: Vec<Contact> =
        engine.contacts().unwrap_or_default().into_iter().filter(|c| c.accepted && !c.blocked).collect();
    people.sort_by_cached_key(|c| c.name.to_lowercase());
    let f = frame(&tr("New message"), 420, 560);
    let search = gtk::SearchEntry::builder().placeholder_text(tr("Search")).hexpand(true).build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");

    let add = adw::ActionRow::builder().title(tr("Add a contact")).use_markup(false).activatable(true).build();
    add.add_prefix(&gtk::Image::from_icon_name("contact-new-symbolic"));
    let (dialog, engine_add, open_add, anchor) =
        (f.dialog.clone(), engine.clone(), Rc::clone(&on_open), parent.clone().upcast::<gtk::Widget>());
    add.connect_activated(move |_| {
        dialog.close();
        let open = Rc::clone(&open_add);
        new_chat(&anchor, &engine_add, move |id| open(id));
    });
    list.append(&add);

    let mut rows: Vec<(String, adw::ActionRow)> = Vec::new();
    for contact in &people {
        let row = adw::ActionRow::builder().title(&contact.name).use_markup(false).activatable(true).build();
        if !contact.verified {
            row.set_subtitle(&tr("Not verified"));
        }
        let picture = contact.has_picture.then(|| engine.contact_picture(contact.id)).flatten();
        let avatar = crate::util::avatar(36, &contact.name, picture.as_deref());
        row.add_prefix(&avatar);
        let (dialog, engine, open, id) = (f.dialog.clone(), engine.clone(), Rc::clone(&on_open), contact.id);
        row.connect_activated(move |_| {
            dialog.close();
            match engine.conversation_with(id) {
                Ok(conversation) => open(conversation),
                Err(problem) => toast(&problem.describe()),
            }
        });
        list.append(&row);
        rows.push((contact.name.to_lowercase(), row));
    }
    let empty = adw::StatusPage::builder()
        .icon_name("system-users-symbolic")
        .title(tr("No contacts yet"))
        .description(tr("Add someone with their contact code, or give them yours."))
        .vexpand(true)
        .visible(people.is_empty())
        .build();
    search.connect_search_changed(move |entry| {
        let wanted = entry.text().to_lowercase();
        let wanted = wanted.trim();
        for (name, row) in &rows {
            row.set_visible(wanted.is_empty() || name.contains(wanted));
        }
    });
    let column = vbox(12);
    margins(&column, 12, 12);
    column.append(&list);
    column.append(&empty);
    let scroller =
        gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&column).build();
    let bar = adw::Clamp::builder().child(&search).margin_start(12).margin_end(12).margin_top(6).build();
    f.view.add_top_bar(&bar);
    f.view.set_content(Some(&scroller));
    f.dialog.set_focus(Some(&search));
    f.dialog.present(Some(parent));
}

/// Hands this account to another device, after asking: linking gives the other device the
/// account's key, so a code passed off as something harmless would give the account away.
pub fn link_device(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine, code: LinkCode, on_done: impl Fn() + 'static) {
    let parent: gtk::Widget = parent.clone().upcast();
    let engine = engine.clone();
    glib::spawn_future_local(async move {
        if !confirm(
            &parent,
            &s("devices_link_confirm_title"),
            &s("devices_link_confirm_body"),
            &s("devices_link_confirm"),
            false,
        )
        .await
        {
            return;
        }
        match engine.link_device(&code) {
            Ok(()) => toast(&s("devices_linking")),
            Err(EngineError::Invalid("too many linked devices")) => {
                toast(&sf("devices_too_many", &[&MAX_LINKED_DEVICES.saturating_add(1)]));
            }
            Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
        }
        on_done();
    });
}

/// This account's identity key as hex in groups of five, for comparing by eye.
pub fn fingerprint(engine: &NiixEngine) -> String {
    let key = engine.contact_code().identity_key.serialize();
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    hex.as_bytes().chunks(5).filter_map(|c| std::str::from_utf8(c).ok()).collect::<Vec<_>>().join(" ")
}

/// The code a contact needs to add this account, as a QR code and as text to copy.
pub fn my_code(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine) {
    let f = frame(&s("menu_my_code"), 440, 640);
    let column = vbox(14);
    margins(&column, 18, 18);
    let name = gtk::Label::new(Some(&engine.name().unwrap_or_default()));
    name.add_css_class("title-2");
    column.append(&name);
    let code = engine.contact_code().to_string();
    if let Some(qr) = crate::qr_view::qr_widget(&code, 260) {
        qr.set_halign(gtk::Align::Center);
        qr.add_css_class("qr-frame");
        column.append(&qr);
    }
    let code_label = wrapping_label(&code, &["monospace", "caption"]);
    code_label.set_wrap_mode(gtk::pango::WrapMode::Char);
    code_label.set_selectable(true);
    column.append(&code_label);
    let copy = pill(&s("action_copy_code"), true);
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&code);
        toast(&s("toast_copied"));
    });
    column.append(&copy);
    let heading = gtk::Label::new(Some(&s("label_fingerprint")));
    heading.add_css_class("heading");
    heading.set_xalign(0.0);
    column.append(&heading);
    let print = wrapping_label(&fingerprint(engine), &["monospace", "caption", "dim-label"]);
    print.set_selectable(true);
    column.append(&print);
    let scroller = gtk::ScrolledWindow::builder().child(&column).vexpand(true).build();
    f.view.set_content(Some(&scroller));
    f.dialog.present(Some(parent));
}

/// A group's members, and what an admin can do with them; leaving the group.
pub fn group_info(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine, conversation: Id, on_gone: Rc<dyn Fn()>) {
    let f = frame(&s("group_info_title"), 520, 640);
    let page = adw::PreferencesPage::new();
    f.view.set_content(Some(&page));
    let info = Rc::new(GroupInfo {
        engine: engine.clone(),
        conversation,
        dialog: f.dialog.clone(),
        page,
        groups: RefCell::new(Vec::new()),
        on_gone,
    });
    info.reload();
    f.dialog.present(Some(parent));
}

struct GroupInfo {
    engine: NiixEngine,
    conversation: Id,
    dialog: adw::Dialog,
    page: adw::PreferencesPage,
    groups: RefCell<Vec<adw::PreferencesGroup>>,
    on_gone: Rc<dyn Fn()>,
}

impl GroupInfo {
    fn reload(self: &Rc<Self>) {
        let Ok(details) = self.engine.group(self.conversation) else {
            self.dialog.close();
            return;
        };
        for old in self.groups.borrow_mut().drain(..) {
            self.page.remove(&old);
        }
        let in_group = !details.group.left;
        let admin = details.admin_is_me;
        let about = adw::PreferencesGroup::new();
        let name = adw::EntryRow::builder()
            .title(s("hint_group_name"))
            .text(&details.group.title)
            .show_apply_button(true)
            .editable(in_group)
            .build();
        let weak = Rc::downgrade(self);
        name.connect_apply(move |row| {
            let Some(info) = weak.upgrade() else { return };
            if let Err(problem) = info.engine.rename_group(info.conversation, &row.text()) {
                toast(&sf("toast_failed", &[&problem.describe()]));
            }
        });
        about.add(&name);
        let current = self.engine.group_picture(self.conversation);
        let picture = adw::ActionRow::builder().title(s("group_photo")).use_markup(false).build();
        let avatar = crate::util::avatar(40, &details.group.title, current.as_deref());
        picture.add_prefix(&avatar);
        if in_group {
            let choose = gtk::Button::builder().label(tr("Choose…")).valign(gtk::Align::Center).build();
            let weak = Rc::downgrade(self);
            choose.connect_clicked(move |_| {
                if let Some(info) = weak.upgrade() {
                    info.choose_picture();
                }
            });
            picture.add_suffix(&choose);
            if current.is_some() {
                let remove = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .tooltip_text(s("group_photo_remove"))
                    .valign(gtk::Align::Center)
                    .build();
                remove.add_css_class("flat");
                let weak = Rc::downgrade(self);
                remove.connect_clicked(move |_| {
                    let Some(info) = weak.upgrade() else { return };
                    if let Err(problem) = info.engine.set_group_picture(info.conversation, None) {
                        toast(&sf("toast_failed", &[&problem.describe()]));
                    }
                    info.reload();
                });
                picture.add_suffix(&remove);
            }
        }
        about.add(&picture);
        let members_group = adw::PreferencesGroup::builder().title(s("group_members")).build();
        let you = s("desktop_you");
        let me = adw::ActionRow::builder()
            .title(if admin { sf("group_member_admin", &[&you]) } else { you })
            .use_markup(false)
            .build();
        if in_group {
            members_group.add(&me);
        }
        let mut members = details.members.clone();
        members.sort_by_key(|m| (details.group.admin != Some(m.address), m.name.to_lowercase()));
        for member in members {
            let is_admin = details.group.admin == Some(member.address);
            let address = member.address.to_string();
            let short: String = address.chars().take(16).collect();
            let title = if is_admin { sf("group_member_admin", &[&member.name]) } else { member.name.clone() };
            let row = adw::ActionRow::builder().title(&title).subtitle(format!("{short}…")).use_markup(false).build();
            if in_group {
                if !member.accepted {
                    let (id, name) = (member.id, member.name.clone());
                    row.add_suffix(&self.small_button(&s("group_add_to_contacts"), false, None, move |engine, _| {
                        engine.accept_contact(id)?;
                        toast(&sf("toast_added_to_contacts", &[&name]));
                        Ok(())
                    }));
                }
                if admin && !is_admin {
                    let id = member.id;
                    row.add_suffix(&self.small_button(&s("group_promote"), false, None, move |engine, conv| {
                        engine.make_admin(conv, id)
                    }));
                }
                if admin {
                    let id = member.id;
                    row.add_suffix(&self.small_button(
                        &s("group_remove"),
                        true,
                        Some(sf("group_remove_confirm", &[&member.name])),
                        move |engine, conv| engine.remove_group_member(conv, id),
                    ));
                }
            }
            members_group.add(&row);
        }
        let actions = adw::PreferencesGroup::new();
        if in_group {
            let add =
                adw::ActionRow::builder().title(s("group_add_members")).use_markup(false).activatable(true).build();
            add.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
            let weak = Rc::downgrade(self);
            add.connect_activated(move |_| {
                if let Some(info) = weak.upgrade() {
                    info.add_members();
                }
            });
            actions.add(&add);
            let leave = adw::ActionRow::builder()
                .title(s("group_leave"))
                .subtitle(s("group_leave_desc"))
                .use_markup(false)
                .activatable(true)
                .build();
            leave.add_css_class("danger");
            let weak = Rc::downgrade(self);
            leave.connect_activated(move |_| {
                if let Some(info) = weak.upgrade() {
                    info.leave();
                }
            });
            actions.add(&leave);
        }
        self.page.add(&about);
        self.page.add(&members_group);
        self.page.add(&actions);
        self.groups.borrow_mut().extend([about, members_group, actions]);
    }

    fn choose_picture(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.add_pixbuf_formats();
        filter.set_name(Some(&s("group_photo")));
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let chooser = gtk::FileDialog::builder()
            .title(s("group_photo"))
            .filters(&filters)
            .default_filter(&filter)
            .modal(true)
            .build();
        let info = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.open_future(window_of(&info.dialog).as_ref()).await else { return };
            let Some(path) = file.path() else { return };
            let target = Rc::downgrade(&info);
            let shown = crate::crop::adjust(Some(&info.dialog), &path, move |image| {
                let Some(info) = target.upgrade() else { return };
                if let Err(problem) = info.engine.set_group_picture(info.conversation, Some(&image)) {
                    toast(&sf("toast_failed", &[&problem.describe()]));
                }
                info.reload();
            });
            if !shown {
                toast(&tr("That picture couldn't be used."));
            }
        });
    }

    fn small_button(
        self: &Rc<Self>,
        label: &str,
        destructive: bool,
        confirm_body: Option<String>,
        work: impl Fn(&NiixEngine, Id) -> Result<(), EngineError> + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        button.set_valign(gtk::Align::Center);
        button.add_css_class(if destructive { "destructive-action" } else { "flat" });
        let weak = Rc::downgrade(self);
        let label = label.to_owned();
        let work = Rc::new(work);
        button.connect_clicked(move |button| {
            let Some(info) = weak.upgrade() else { return };
            let (button, label, body, work) = (button.clone(), label.clone(), confirm_body.clone(), Rc::clone(&work));
            glib::spawn_future_local(async move {
                if let Some(body) = body
                    && !confirm(&info.dialog, &label, &body, &label, true).await
                {
                    return;
                }
                button.set_sensitive(false);
                if let Err(problem) = work(&info.engine, info.conversation) {
                    toast(&sf("toast_failed", &[&problem.describe()]));
                }
                info.reload();
            });
        });
        button
    }

    fn add_members(self: &Rc<Self>) {
        let Ok(details) = self.engine.group(self.conversation) else { return };
        let mut candidates: Vec<Contact> = self
            .engine
            .contacts()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.accepted && !c.blocked && !details.members.iter().any(|m| m.id == c.id))
            .collect();
        candidates.sort_by_key(|c| c.name.to_lowercase());
        if candidates.is_empty() {
            toast(&s("group_no_candidates"));
            return;
        }
        let weak = Rc::downgrade(self);
        picker(
            &self.dialog,
            &s("group_add_members"),
            candidates.into_iter().map(|c| (c.id, c.name)).collect(),
            move |chosen| {
                let Some(info) = weak.upgrade() else { return };
                if chosen.is_empty() {
                    return;
                }
                if let Err(problem) = info.engine.add_group_members(info.conversation, &chosen) {
                    toast(&sf("toast_failed", &[&problem.describe()]));
                }
                info.reload();
            },
        );
    }

    fn leave(self: &Rc<Self>) {
        let info = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(
                &info.dialog,
                &s("leave_group_title"),
                &s("leave_group_message"),
                &s("leave_group_confirm"),
                true,
            )
            .await
            {
                return;
            }
            match info.engine.leave_group(info.conversation) {
                Ok(()) => {
                    toast(&s("toast_left_group"));
                    info.dialog.close();
                    (info.on_gone)();
                }
                Err(_) => toast(&s("toast_change_failed")),
            }
        });
    }
}

/// A list of checkboxes and an OK button.
fn picker(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    items: Vec<(Id, String)>,
    on_chosen: impl Fn(Vec<Id>) + 'static,
) {
    let f = frame(title, 420, 520);
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    let checks: Vec<(gtk::CheckButton, Id)> = items
        .into_iter()
        .map(|(id, label)| {
            let row = adw::ActionRow::builder().title(&label).use_markup(false).build();
            let check = gtk::CheckButton::new();
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            group.add(&row);
            (check, id)
        })
        .collect();
    page.add(&group);
    f.view.set_content(Some(&page));
    let ok = gtk::Button::with_label(&s("dialog_ok"));
    ok.add_css_class("suggested-action");
    let dialog = f.dialog.clone();
    ok.connect_clicked(move |_| {
        on_chosen(checks.iter().filter(|(c, _)| c.is_active()).map(|(_, id)| *id).collect());
        dialog.close();
    });
    f.header.pack_end(&ok);
    f.dialog.present(Some(parent));
}
