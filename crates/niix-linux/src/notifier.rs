//! Desktop notifications, through GLib (the notification portal inside a Flatpak). With
//! "Private notifications" on, which is the default, a message notification says only that there
//! is a new message, never who it's from or what it says.

use std::cell::RefCell;

use gtk::gio;
use gtk::prelude::*;

use crate::res::s;

const MESSAGE_ID: &str = "message";
const CALL_ID: &str = "call";
const MISSED_ID: &str = "missed-call";

/// The flag file for "Private notifications".
pub const PRIVACY_FLAG: &str = "notification-privacy";

/// Sends and takes back the app's notifications.
pub struct Notifier {
    app: gio::Application,
    sent: RefCell<Vec<String>>,
}

impl Notifier {
    pub fn new(app: &impl IsA<gio::Application>) -> Self {
        Self { app: app.clone().upcast(), sent: RefCell::new(Vec::new()) }
    }

    fn send(&self, id: &str, notification: &gio::Notification) {
        {
            let mut sent = self.sent.borrow_mut();
            if !sent.iter().any(|s| s == id) {
                sent.push(id.to_owned());
            }
        }
        self.app.send_notification(Some(id), notification);
    }

    /// A message arrived in `conversation`, called `title`, saying `preview`.
    pub fn message(&self, conversation: i64, title: &str, preview: &str) {
        let private = crate::ui::flag(PRIVACY_FLAG, true);
        let notification = gio::Notification::new(&if private { s("app_name") } else { title.to_owned() });
        notification.set_body(Some(&if private { s("notif_new_message_generic") } else { preview.to_owned() }));
        notification.set_priority(gio::NotificationPriority::High);
        if private {
            notification.set_default_action("app.show");
            self.send(MESSAGE_ID, &notification);
        } else {
            notification.set_default_action_and_target_value("app.open-conversation", Some(&conversation.to_variant()));
            self.send(&format!("message-{conversation}"), &notification);
        }
    }

    /// Something arrived while NiiX was locked: who from and what it says stay locked away.
    pub fn locked_message(&self) {
        let notification = gio::Notification::new(&s("app_name"));
        notification.set_body(Some(&s("notif_new_message_generic")));
        notification.set_priority(gio::NotificationPriority::High);
        notification.set_default_action("app.show");
        self.send(MESSAGE_ID, &notification);
    }

    /// A call is ringing. Never says who: that shows in the window, once it's unlocked.
    pub fn incoming_call(&self) {
        let notification = gio::Notification::new(&s("app_name"));
        notification.set_body(Some(&s("notif_incoming_call")));
        notification.set_priority(gio::NotificationPriority::Urgent);
        notification.set_default_action("app.show");
        notification.add_button(&s("call_answer"), "app.answer-call");
        notification.add_button(&s("call_decline"), "app.decline-call");
        self.send(CALL_ID, &notification);
    }

    pub fn cancel_incoming_call(&self) {
        self.app.withdraw_notification(CALL_ID);
    }

    pub fn missed_call(&self) {
        let notification = gio::Notification::new(&s("notif_missed_call"));
        notification.set_priority(gio::NotificationPriority::Normal);
        notification.set_default_action("app.show");
        self.send(MISSED_ID, &notification);
    }

    /// Takes back everything shown, when the app locks or quits.
    pub fn withdraw_all(&self) {
        for id in self.sent.borrow_mut().drain(..) {
            self.app.withdraw_notification(&id);
        }
    }
}
