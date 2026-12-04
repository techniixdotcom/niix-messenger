//! People: a contact's own page, and the list of contacts to start a chat from.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};
use niix_app::core::store::Contact;
use niix_app::i18n::{tr, trf};
use niix_app::messages::Describe;

use crate::chat::ChatPane;
use crate::main_view::MainView;
use crate::{dialogs, util};

/// The open chat's contact: picture, name, address, whether they are verified, and the
/// switches that are about them.
pub fn contact_info(pane: &Rc<ChatPane>) {
    let Some(id) = pane.contact().map(|c| c.id) else { return };
    let Ok(contact) = pane.engine.contact(id) else { return };
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title(&tr("Contact"));
    let page = adw::PreferencesPage::new();

    let picture = contact.has_picture.then(|| pane.engine.contact_picture(contact.id)).flatten();
    let avatar = util::avatar(96, &contact.name, picture.as_deref());
    let name = gtk::Label::builder()
        .label(&contact.name)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .selectable(true)
        .build();
    name.add_css_class("title-2");
    let standing = gtk::Label::builder()
        .label(if contact.verified {
            tr("Verified. You've compared safety numbers.")
        } else {
            tr("Not verified. Compare safety numbers to be sure it's them.")
        })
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
    let address = adw::ActionRow::builder()
        .title(tr("Address"))
        .subtitle(contact.address.to_string())
        .subtitle_selectable(true)
        .build();
    address.add_css_class("property");
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(tr("Copy"))
        .valign(gtk::Align::Center)
        .build();
    copy.add_css_class("flat");
    let text = contact.address.to_string();
    copy.connect_clicked(glib::clone!(
        #[weak]
        pane,
        move |button| {
            button.clipboard().set_text(&text);
            pane.toast(&tr("Copied"));
        }
    ));
    address.add_suffix(&copy);
    about.add(&address);
    let state = if contact.blocked {
        tr("Blocked")
    } else if contact.accepted {
        tr("One of your contacts")
    } else {
        tr("Not one of your contacts")
    };
    about.add(&adw::ActionRow::builder().title(tr("Status")).subtitle(state).build());
    page.add(&about);

    let actions = adw::PreferencesGroup::new();
    let safety = link_row(&tr("Safety number"), "security-high-symbolic");
    safety.connect_activated(glib::clone!(
        #[weak]
        pane,
        #[weak]
        dialog,
        move |_| {
            dialog.close();
            dialogs::safety_number(&pane);
        }
    ));
    actions.add(&safety);
    let rename = link_row(&tr("Rename"), "document-edit-symbolic");
    rename.connect_activated(glib::clone!(
        #[weak]
        pane,
        #[weak]
        dialog,
        move |_| {
            dialog.close();
            dialogs::rename(&pane);
        }
    ));
    actions.add(&rename);
    page.add(&actions);

    let switches = adw::PreferencesGroup::new();
    let muted = adw::SwitchRow::builder().title(tr("Mute")).active(pane.engine.is_muted(pane.conversation)).build();
    muted.connect_active_notify(glib::clone!(
        #[weak]
        pane,
        move |row| {
            if let Err(problem) = pane.engine.set_muted(pane.conversation, row.is_active()) {
                pane.toast(&problem.describe());
            }
            pane.changed();
        }
    ));
    switches.add(&muted);
    let calls = adw::SwitchRow::builder()
        .title(tr("Calls"))
        .subtitle(if contact.they_allow_calls { tr("They allow calls with you.") } else { String::new() })
        .active(contact.calls)
        .build();
    calls.connect_active_notify(glib::clone!(
        #[weak]
        pane,
        move |row| {
            if let Err(problem) = pane.engine.set_calls_allowed(id, row.is_active()) {
                pane.toast(&problem.describe());
            }
            pane.changed();
        }
    ));
    switches.add(&calls);
    let may_wipe = adw::SwitchRow::builder()
        .title(tr("Let them erase this device"))
        .subtitle(tr("They can now erase this device from theirs, if it is ever taken."))
        .active(contact.may_wipe)
        .build();
    may_wipe.connect_active_notify(glib::clone!(
        #[weak]
        pane,
        move |row| {
            if let Err(problem) = pane.engine.set_may_wipe(id, row.is_active()) {
                pane.toast(&problem.describe());
            }
            pane.changed();
        }
    ));
    switches.add(&may_wipe);
    let blocked = adw::SwitchRow::builder().title(tr("Block")).active(contact.blocked).build();
    blocked.connect_active_notify(glib::clone!(
        #[weak]
        pane,
        move |row| {
            if let Err(problem) = pane.engine.set_blocked(id, row.is_active()) {
                pane.toast(&problem.describe());
            }
            pane.changed();
        }
    ));
    switches.add(&blocked);
    page.add(&switches);

    let danger = adw::PreferencesGroup::new();
    if contact.can_wipe {
        let wipe = link_row(&tr("Erase their device"), "edit-delete-symbolic");
        wipe.add_css_class("error");
        wipe.connect_activated(glib::clone!(
            #[weak]
            pane,
            #[weak]
            dialog,
            move |_| {
                dialog.close();
                dialogs::wipe_contact(&pane);
            }
        ));
        danger.add(&wipe);
    }
    let delete = link_row(&tr("Delete contact"), "user-trash-symbolic");
    delete.add_css_class("error");
    delete.connect_activated(glib::clone!(
        #[weak]
        pane,
        #[weak]
        dialog,
        move |_| {
            dialog.close();
            dialogs::delete_contact(&pane);
        }
    ));
    danger.add(&delete);
    page.add(&danger);

    dialog.add(&page);
    dialog.present(pane.parent().as_ref());
}

fn link_row(title: &str, icon: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).activatable(true).build();
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

/// Everyone added, to search and start a chat with.
pub fn contacts(view: &Rc<MainView>) {
    let Some(shell) = view.shell.upgrade() else { return };
    let mut people: Vec<Contact> =
        view.engine.contacts().unwrap_or_default().into_iter().filter(|c| c.accepted && !c.blocked).collect();
    people.sort_by_cached_key(|c| c.name.to_lowercase());

    let dialog = adw::Dialog::builder().title(tr("New message")).content_width(420).content_height(560).build();
    let search = gtk::SearchEntry::builder().placeholder_text(tr("Search")).hexpand(true).build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");

    let add = adw::ActionRow::builder().title(tr("Add a contact")).activatable(true).build();
    add.add_prefix(&gtk::Image::from_icon_name("contact-new-symbolic"));
    add.connect_activated(glib::clone!(
        #[weak]
        view,
        #[weak]
        dialog,
        move |_| {
            dialog.close();
            dialogs::add_contact(&view);
        }
    ));
    list.append(&add);

    let rows: Vec<(String, adw::ActionRow)> = people
        .iter()
        .map(|contact| {
            let picture = contact.has_picture.then(|| view.engine.contact_picture(contact.id)).flatten();
            let row = adw::ActionRow::builder().title(&contact.name).activatable(true).build();
            if !contact.verified {
                row.set_subtitle(&tr("Not verified"));
            }
            row.add_prefix(&util::avatar(36, &contact.name, picture.as_deref()));
            let id = contact.id;
            row.connect_activated(glib::clone!(
                #[weak]
                view,
                #[weak]
                dialog,
                move |_| {
                    dialog.close();
                    match view.engine.conversation_with(id) {
                        Ok(conversation) => view.open(conversation),
                        Err(problem) => view.toast(&problem.describe()),
                    }
                }
            ));
            list.append(&row);
            (contact.name.to_lowercase(), row)
        })
        .collect();

    let empty = adw::StatusPage::builder()
        .icon_name("system-users-symbolic")
        .title(tr("No contacts yet"))
        .description(tr("Add someone with their contact code, or give them yours."))
        .vexpand(true)
        .visible(people.is_empty())
        .build();
    let rows = Rc::new(rows);
    search.connect_search_changed(glib::clone!(
        #[strong]
        rows,
        move |entry| {
            let wanted = entry.text().to_lowercase();
            for (name, row) in rows.iter() {
                row.set_visible(wanted.is_empty() || name.contains(wanted.trim()));
            }
        }
    ));

    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    column.append(&list);
    column.append(&empty);
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
    scroller.set_child(Some(&column));
    let header = adw::HeaderBar::new();
    let content = adw::ToolbarView::new();
    content.add_top_bar(&header);
    let bar = adw::Clamp::builder().child(&search).margin_start(12).margin_end(12).margin_top(6).build();
    content.add_top_bar(&bar);
    content.set_content(Some(&scroller));
    dialog.set_child(Some(&content));
    dialog.set_focus(Some(&search));
    dialog.present(Some(&shell.window));
}

/// What has happened recently, kept only in memory, to copy into a bug report.
pub fn diagnostics(view: &Rc<MainView>) {
    let Some(shell) = view.shell.upgrade() else { return };
    let text = niix_app::core::diag::lines()
        .iter()
        .map(|(at, line)| format!("{} {line}", util::clock_time(*at)))
        .collect::<Vec<_>>()
        .join("\n");
    let shown = if text.is_empty() { tr("Nothing has happened yet.") } else { text.clone() };
    let label = gtk::Label::builder()
        .label(&shown)
        .selectable(true)
        .xalign(0.0)
        .yalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    label.add_css_class("monospace");
    label.add_css_class("caption");
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(320)
        .max_content_height(480)
        .propagate_natural_height(true)
        .child(&label)
        .build();
    let dialog = adw::AlertDialog::new(
        Some(&tr("Diagnostics")),
        Some(&tr("Recent activity, kept in memory only. Erased when the app locks.")),
    );
    dialog.set_extra_child(Some(&scroller));
    dialog.add_response("close", &tr("Close"));
    dialog.add_response("copy", &tr("Copy"));
    dialog.set_response_enabled("copy", !text.is_empty());
    dialog.set_close_response("close");
    dialog.set_default_response(Some("copy"));
    dialog.connect_response(
        Some("copy"),
        glib::clone!(
            #[weak]
            view,
            move |_, _| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&text);
                }
                view.toast(&tr("Copied"));
            }
        ),
    );
    dialog.present(Some(&shell.window));
}

/// Where the code is, where to report problems, and how to donate.
pub fn about(view: &Rc<MainView>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(tr("About")).build();
    let version =
        adw::ActionRow::builder().title(tr("Version")).subtitle(niix_app::VERSION).subtitle_selectable(true).build();
    version.add_css_class("property");
    group.add(&version);
    let recent = adw::ActionRow::builder()
        .title(tr("Diagnostics"))
        .subtitle(tr("Recent activity, kept in memory only. Erased when the app locks."))
        .activatable(true)
        .build();
    recent.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    recent.connect_activated(glib::clone!(
        #[weak]
        view,
        move |_| diagnostics(&view)
    ));
    group.add(&recent);
    for (title, subtitle, url) in [
        (tr("Source code"), niix_app::SOURCE_URL.trim_start_matches("https://").to_owned(), niix_app::SOURCE_URL),
        (
            tr("Report a bug or request a feature"),
            tr("Opens the issues page on GitHub in your browser"),
            niix_app::FEEDBACK_URL,
        ),
    ] {
        let row = adw::ActionRow::builder().title(title).subtitle(subtitle).activatable(true).build();
        row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        row.connect_activated(glib::clone!(
            #[weak]
            view,
            move |row| {
                let launcher = gtk::UriLauncher::new(url);
                let parent = row.root().and_downcast::<gtk::Window>();
                let weak = Rc::downgrade(&view);
                launcher.launch(parent.as_ref(), gtk::gio::Cancellable::NONE, move |done| {
                    if done.is_err()
                        && let Some(view) = weak.upgrade()
                    {
                        view.toast(&tr("No browser available to open the link"));
                    }
                });
            }
        ));
        group.add(&row);
    }
    let donate = adw::ActionRow::builder()
        .title(tr("Donate (Monero)"))
        .subtitle(tr("Monero address for supporting development"))
        .activatable(true)
        .build();
    donate.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    donate.connect_activated(glib::clone!(
        #[weak]
        view,
        move |row| donation(&view, row)
    ));
    group.add(&donate);
    group
}

fn donation(view: &Rc<MainView>, from: &adw::ActionRow) {
    // The address is shown whole: broken across lines with hyphens, it could be copied wrong.
    const SPOT: &str = "@@NIIX_ADDRESS@@";
    let text = trf(
        "NiiX is free and has no funding behind it. If it is useful to you, this is the Monero address:\n\n{address}\n\nCheck the address against the one on the project page before sending anything. Nobody is asked to donate, and nothing in the app changes if you do.",
        &[("address", SPOT)],
    );
    let body = glib::markup_escape_text(&text).replace(
        SPOT,
        &format!(
            "<span font_family=\"monospace\" insert_hyphens=\"false\">{}</span>",
            glib::markup_escape_text(niix_app::DONATION_ADDRESS)
        ),
    );
    let dialog = adw::AlertDialog::new(Some(&tr("Donate (Monero)")), None);
    dialog.set_body_use_markup(true);
    dialog.set_body(&body);
    dialog.add_response("close", &tr("Close"));
    dialog.add_response("copy", &tr("Copy address"));
    dialog.set_close_response("close");
    dialog.set_default_response(Some("copy"));
    dialog.connect_response(
        Some("copy"),
        glib::clone!(
            #[weak]
            view,
            move |_, _| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(niix_app::DONATION_ADDRESS);
                }
                view.toast(&tr("Address copied"));
            }
        ),
    );
    dialog.present(Some(from));
}
