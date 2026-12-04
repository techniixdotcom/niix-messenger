//! Small pieces the screens share: where toasts go, boxes, labels that wrap, and questions.

use std::cell::RefCell;

use adw::prelude::*;
use gtk::glib;

use crate::res::s;

thread_local! {
    static TOASTS: RefCell<Option<adw::ToastOverlay>> = const { RefCell::new(None) };
}

/// Where toasts go; set by the window once it exists.
pub fn set_toast_overlay(overlay: &adw::ToastOverlay) {
    TOASTS.with(|t| *t.borrow_mut() = Some(overlay.clone()));
}

/// A short message at the bottom of the window. Toasts show error messages and names, so their
/// text is never read as markup.
pub fn toast(message: &str) {
    TOASTS.with(|t| {
        if let Some(overlay) = t.borrow().as_ref() {
            let toast = adw::Toast::builder().title(message).timeout(4).use_markup(false).build();
            overlay.add_toast(toast);
        }
    });
}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

/// The same margin all round.
pub fn margins(widget: &impl IsA<gtk::Widget>, vertical: i32, horizontal: i32) {
    widget.set_margin_top(vertical);
    widget.set_margin_bottom(vertical);
    widget.set_margin_start(horizontal);
    widget.set_margin_end(horizontal);
}

/// A label that wraps, for explanations and message text.
pub fn wrapping_label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_halign(gtk::Align::Fill);
    for class in classes {
        label.add_css_class(class);
    }
    label
}

/// Removes every child of a box.
pub fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

/// Asks a yes/no question. True only for the confirming button; closing the dialog any other
/// way counts as no.
pub async fn confirm(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
) -> bool {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_response("cancel", &s("dialog_cancel"));
    dialog.add_response("confirm", confirm_label);
    dialog.set_response_appearance(
        "confirm",
        if destructive { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested },
    );
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(parent)).await == "confirm"
}

/// A message with a single OK button.
pub fn inform(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_response("ok", &s("dialog_ok"));
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present(Some(parent));
}

/// Shown when something can't be done, so a screen is never just empty.
pub fn status_page(icon: &str, title: &str, description: &str) -> adw::StatusPage {
    adw::StatusPage::builder()
        .icon_name(icon)
        .title(title)
        .description(glib::markup_escape_text(description).as_str())
        .build()
}

/// A button with text, flat, its label at the start: an entry in a popover's list.
pub fn menu_item(label: &str, destructive: bool) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.add_css_class("flat");
    if destructive {
        button.add_css_class("destructive-action");
    }
    if let Some(text) = button.child().and_downcast::<gtk::Label>() {
        text.set_xalign(0.0);
    }
    button
}

/// Shows `items` in a popover pointing at (`x`, `y`) on `anchor`. Each is a label, whether it is
/// destructive, and what it does.
/// One entry of a popover menu: its label, whether it is destructive, and what it does.
pub type MenuItem = (String, bool, Box<dyn Fn()>);

pub fn popover_menu(anchor: &impl IsA<gtk::Widget>, x: f64, y: f64, items: Vec<MenuItem>) {
    let popover = gtk::Popover::new();
    let column = vbox(0);
    for (label, destructive, run) in items {
        let button = menu_item(&label, destructive);
        let weak = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = weak.upgrade() {
                popover.popdown();
            }
            run();
        });
        column.append(&button);
    }
    popover.set_child(Some(&column));
    popover.set_parent(anchor);
    popover.set_position(gtk::PositionType::Bottom);
    #[allow(clippy::cast_possible_truncation)]
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || {
            if popover.parent().is_some() {
                popover.unparent();
            }
        });
    });
    popover.popup();
}

/// A small on/off setting that only the screens use, kept in a file of its own beside the data.
pub fn flag(name: &str, default: bool) -> bool {
    std::fs::read_to_string(crate::util::data_dir().join(name)).map_or(default, |v| v.trim() == "1")
}

/// Stores a [`flag`].
pub fn set_flag(name: &str, on: bool) {
    let dir = crate::util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = niix_app::write_private(&dir.join(name), if on { b"1" } else { b"0" });
}
