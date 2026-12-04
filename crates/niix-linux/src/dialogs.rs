//! Questions and the safety number, as dialogs.

use adw::prelude::*;
use gtk::glib;
use niix_app::NiixEngine;
use niix_app::core::store::Id;

use crate::res::s;
use crate::ui::{toast, vbox, wrapping_label};

/// Asks for one line of text. None if cancelled.
pub async fn ask_text(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    initial: &str,
    placeholder: &str,
    confirm_label: &str,
    max_length: i32,
) -> Option<String> {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    let entry = gtk::Entry::builder().text(initial).placeholder_text(placeholder).activates_default(true).build();
    if max_length > 0 {
        entry.set_max_length(max_length);
    }
    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", &s("dialog_cancel"));
    dialog.add_response("ok", confirm_label);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    let focus = entry.clone();
    glib::idle_add_local_once(move || {
        focus.grab_focus();
    });
    let answer = dialog.choose_future(Some(parent)).await;
    (answer == "ok").then(|| entry.text().trim().to_owned())
}

/// Asks for a passphrase, twice when `confirm_twice`. None if cancelled or left empty.
pub async fn ask_secret(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    confirm_twice: bool,
    confirm_label: &str,
) -> Option<String> {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    let first =
        gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(s("backup_passphrase_hint")).build();
    let second =
        gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(s("backup_passphrase_confirm")).build();
    let column = vbox(8);
    column.append(&first);
    if confirm_twice {
        column.append(&second);
    }
    dialog.set_extra_child(Some(&column));
    dialog.add_response("cancel", &s("dialog_cancel"));
    dialog.add_response("ok", confirm_label);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    // Enter moves on to the second field, then confirms, as a form would.
    second.set_activates_default(true);
    if confirm_twice {
        first.connect_activate(glib::clone!(
            #[weak]
            second,
            move |_| {
                second.grab_focus();
            }
        ));
    } else {
        first.set_activates_default(true);
    }
    let focus = first.clone();
    glib::idle_add_local_once(move || {
        focus.grab_focus();
    });
    let answer = dialog.choose_future(Some(parent)).await;
    let (a, b) = (first.text().to_string(), second.text().to_string());
    first.set_text("");
    second.set_text("");
    if answer != "ok" || a.is_empty() {
        return None;
    }
    if confirm_twice && a != b {
        toast(&s("backup_passphrase_mismatch"));
        return None;
    }
    Some(a)
}

/// One of several choices, or None if cancelled.
pub async fn choose(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str, options: &[String]) -> Option<usize> {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    for (index, label) in options.iter().enumerate() {
        dialog.add_response(&format!("o{index}"), label);
    }
    dialog.add_response("cancel", &s("dialog_cancel"));
    dialog.set_close_response("cancel");
    let answer = dialog.choose_future(Some(parent)).await;
    answer.strip_prefix('o').and_then(|n| n.parse().ok())
}

/// The safety number in twelve groups of five, four to a line, as both phones show it.
pub fn formatted_safety_number(number: &str) -> String {
    let digits: Vec<char> = number.chars().filter(char::is_ascii_digit).collect();
    let groups: Vec<String> = digits.chunks(5).map(|c| c.iter().collect()).collect();
    groups.chunks(4).map(|line| line.join(" ")).collect::<Vec<_>>().join("\n")
}

/// The safety number with a contact, as digits and as a QR code, with the option to mark them
/// verified once it's been compared in person.
pub fn show_safety_number(
    parent: &impl IsA<gtk::Widget>,
    engine: &NiixEngine,
    contact: Id,
    on_verified: impl Fn() + 'static,
) {
    let number = engine.safety_number(contact).ok().flatten();
    let verified = engine.contact(contact).ok().is_some_and(|c| c.verified);
    let Some(number) = number else {
        toast(&s("toast_no_session"));
        return;
    };
    let dialog = adw::AlertDialog::new(Some(&s("action_safety_number")), Some(&s("safety_number_explainer")));
    let column = vbox(12);
    let digits = wrapping_label(&formatted_safety_number(&number), &["monospace", "title-4"]);
    digits.set_selectable(true);
    digits.set_halign(gtk::Align::Center);
    digits.set_justify(gtk::Justification::Center);
    column.append(&digits);
    if let Some(qr) = crate::qr_view::qr_widget(&number, 220) {
        qr.set_halign(gtk::Align::Center);
        qr.add_css_class("qr-frame");
        column.append(&qr);
    }
    if verified {
        column.append(&wrapping_label(&s("contact_profile_verified"), &["success"]));
    }
    dialog.set_extra_child(Some(&column));
    dialog.add_response("close", &s("dialog_close"));
    if !verified {
        dialog.add_response("verify", &s("action_mark_verified"));
        dialog.set_response_appearance("verify", adw::ResponseAppearance::Suggested);
    }
    dialog.set_close_response("close");
    let engine = engine.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "verify" {
            return;
        }
        let pinned = engine.set_verified(contact, true).is_ok();
        toast(&s(if pinned { "toast_verified" } else { "toast_verify_no_identity" }));
        if pinned {
            on_verified();
        }
    });
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    #[test]
    fn safety_numbers_are_grouped() {
        let number: String = (0..60).map(|i| char::from(b'0' + u8::try_from(i % 10).unwrap_or(0))).collect();
        let shown = super::formatted_safety_number(&number);
        assert_eq!(shown.lines().count(), 3);
        assert_eq!(shown.lines().next(), Some("01234 56789 01234 56789"));
    }
}
