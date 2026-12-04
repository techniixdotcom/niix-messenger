//! NiiX for Linux.
//!
//! A thin shell: every decision about keys, storage and messaging is made in the shared core.
//! What is here is windows, and the one thing only the desktop can supply, the device secret
//! from the keyring.

mod autostart;
mod call_audio;
mod call_banner;
mod camera;
mod chat_page;
mod contact_dialogs;
mod conversation_actions;
mod crop;
mod dialogs;
mod main_page;
mod media;
mod notifier;
mod qr_view;
mod res;
mod secret;
mod settings;
mod shell;
mod style;
mod tray;
mod ui;
mod updates;
mod util;
mod voice;

use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};

/// The app's id: its D-Bus name, its Flatpak id, its icon's name.
pub const APP_ID: &str = "app.niix.NiiX";

thread_local! {
    /// Started at login: the window stays hidden, in the tray.
    static HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn main() -> glib::ExitCode {
    let mut arguments: Vec<String> = std::env::args().collect();
    if arguments.iter().any(|a| a == "--version") {
        println!("NiiX {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        println!("Usage: niix [--background] [--version]");
        return glib::ExitCode::SUCCESS;
    }
    let before = arguments.len();
    // --hidden is what start-at-login entries made by earlier versions ask for.
    arguments.retain(|a| a != autostart::HIDDEN_FLAG && a != "--hidden");
    HIDDEN.set(arguments.len() != before);
    let application = adw::Application::builder().application_id(APP_ID).build();
    application.connect_startup(|_| {
        util::clear_temp();
        camera::clear_leftovers();
        style::apply(&util::data_dir());
    });
    application.connect_activate(activate);
    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(
        #[weak]
        application,
        move |_, _| shell::quit(&application)
    ));
    application.add_action(&quit);
    application.set_accels_for_action("app.quit", &["<Control>q"]);
    application.run_with_args(&arguments)
}

fn activate(application: &adw::Application) {
    // Started again while running: bring the window back rather than opening a second one.
    if let Some(window) = application.active_window() {
        window.present();
        return;
    }
    let dir = util::data_dir();
    choose_language(&dir);
    let started = secret::device_secret(&dir)
        .and_then(|secret| niix_app::App::new(&dir, secret).map(Arc::new).map_err(|e| e.to_string()));
    match started {
        Ok(app) => {
            let shell = shell::Shell::new(application, app);
            // Started at login: no window, until NiiX is opened from the tray or the app menu.
            if !HIDDEN.replace(false) {
                shell.present();
            }
        }
        Err(problem) => shell::fatal(application, &problem),
    }
}

/// Speaks the language chosen in the settings, or else the system's, and lays the windows out
/// right to left for Arabic and Persian.
fn choose_language(dir: &std::path::Path) {
    let chosen = niix_app::prefs::Prefs::load(dir).language;
    let system: Vec<String> = glib::language_names().iter().map(ToString::to_string).collect();
    let catalog = niix_app::i18n::Catalog::load(niix_app::i18n::choose(chosen, &system));
    gtk::Widget::set_default_direction(if catalog.is_rtl() {
        gtk::TextDirection::Rtl
    } else {
        gtk::TextDirection::Ltr
    });
    niix_app::i18n::set_current(catalog);
}
