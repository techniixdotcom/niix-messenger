use std::path::PathBuf;

use gtk::glib::prelude::ToVariant;
use gtk::{gio, glib};

pub const HIDDEN_FLAG: &str = "--background";

fn entry_path() -> PathBuf {
    glib::user_config_dir().join("autostart").join(format!("{}.desktop", crate::APP_ID))
}

fn quoted(argument: &str) -> String {
    let mut out = String::from('"');
    for c in argument.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out.replace('\\', "\\\\")
}

pub fn set(on: bool) -> bool {
    if crate::updates::in_flatpak() {
        return ask_portal(on);
    }
    let path = entry_path();
    if !on {
        return std::fs::remove_file(&path).is_ok() || !path.exists();
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let Some(exe) = exe.to_str() else { return false };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=NiiX\nExec={} {HIDDEN_FLAG}\nIcon={}\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        quoted(exe),
        crate::APP_ID
    );
    path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&path, entry).is_ok()
}

fn ask_portal(on: bool) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return false };
    let options = glib::VariantDict::new(None);
    options.insert("reason", crate::res::s("desktop_background_reason"));
    options.insert("autostart", on);
    options.insert("commandline", vec!["niix".to_owned(), HIDDEN_FLAG.to_owned()]);
    let arguments = ("", options.end()).to_variant();
    bus.call(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Background",
        "RequestBackground",
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        30_000,
        gio::Cancellable::NONE,
        |_| {},
    );
    true
}

// ---- Tests ----
#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn exec_arguments_are_quoted_as_the_specification_says() {
        assert_eq!(quoted("/usr/bin/niix"), "\"/usr/bin/niix\"");
        assert_eq!(quoted("/my apps/ni\"x"), "\"/my apps/ni\\\\\"x\"");
        assert_eq!(quoted("/a\\b$"), "\"/a\\\\\\\\b\\\\$\"");
    }
}
