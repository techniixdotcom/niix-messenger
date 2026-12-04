//! Settings, grouped as on the phone, with the desktop's own options where they belong.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};
use niix_app::core::backup::MIN_PASSPHRASE_CHARS;
use niix_app::core::devices::Standing;
use niix_app::core::nostr::RelayUrl;
use niix_app::core::store::Contact;
use niix_app::messages::Describe;
use niix_app::prefs::Prefs;
use niix_app::{App, NiixEngine};

use niix_app::i18n::tr;

use crate::dialogs::{ask_secret, ask_text, choose};
use crate::res::{plural, s, sf};
use crate::shell::{MIN_PASSCODE_LENGTH, Shell};
use crate::ui::{confirm, flag, inform, margins, set_flag, toast, vbox, wrapping_label};

/// The choices for "wipe if not used", in hours; 0 is never.
const WIPE_HOURS: [u32; 11] = [0, 3, 6, 12, 24, 48, 72, 96, 120, 144, 168];

/// Shows a subpage's contents again, once it is built.
type Reload = Rc<std::cell::RefCell<Option<Rc<dyn Fn()>>>>;
type Opener = fn(&Rc<Settings>);

struct Settings {
    shell: Rc<Shell>,
    app: Arc<App>,
    engine: NiixEngine,
    dialog: adw::PreferencesDialog,
    refreshing: Cell<bool>,
    name_row: adw::ActionRow,
}

/// Opens the settings over `parent`.
pub fn present(shell: &Rc<Shell>, parent: &impl IsA<gtk::Widget>) {
    let Some(engine) = shell.app.engine() else { return };
    let dialog = adw::PreferencesDialog::builder().title(s("action_settings")).search_enabled(true).build();
    let settings = Rc::new(Settings {
        shell: Rc::clone(shell),
        app: Arc::clone(&shell.app),
        engine,
        dialog: dialog.clone(),
        refreshing: Cell::new(false),
        name_row: action_row(&s("profile_change_name"), Some(""), "go-next-symbolic"),
    });
    dialog.add(&settings.profile_page());
    dialog.add(&settings.theme_page());
    dialog.add(&settings.privacy_page());
    dialog.add(&settings.security_page());
    dialog.add(&settings.backup_page());
    dialog.add(&settings.about_page());
    dialog.present(Some(parent));
}

fn page(title: &str, icon: &str) -> adw::PreferencesPage {
    adw::PreferencesPage::builder().title(title).icon_name(icon).build()
}

fn group(title: Option<&str>, description: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    if let Some(title) = title {
        group.set_title(title);
    }
    if let Some(description) = description {
        group.set_description(Some(description));
    }
    group
}

fn action_row(title: &str, subtitle: Option<&str>, icon: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).use_markup(false).activatable(true).build();
    if let Some(subtitle) = subtitle {
        row.set_subtitle(subtitle);
    }
    row.add_suffix(&gtk::Image::from_icon_name(icon));
    row
}

fn switch_row(title: &str, subtitle: &str, active: bool) -> adw::SwitchRow {
    adw::SwitchRow::builder().title(title).subtitle(subtitle).use_markup(false).active(active).build()
}

fn short(text: &str, length: usize) -> String {
    format!("{}…", text.chars().take(length).collect::<String>())
}

fn wipe_duration(hours: u32) -> String {
    if hours < 24 {
        plural("duration_hours", u64::from(hours), &[])
    } else {
        plural("duration_days", u64::from(hours / 24), &[])
    }
}

/// A subpage with a header bar and a preferences page in it.
fn subpage(dialog: &adw::PreferencesDialog, title: &str) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    dialog.push_subpage(&adw::NavigationPage::new(&view, title));
    page
}

impl Settings {
    fn window(&self) -> Option<gtk::Window> {
        Some(self.shell.window.clone().upcast())
    }

    /// Changes the preferences with `change` and saves them.
    fn change_prefs(&self, change: impl FnOnce(&mut Prefs)) -> bool {
        let mut prefs = self.app.prefs();
        change(&mut prefs);
        self.app.set_prefs(&prefs).is_ok()
    }

    /// A switch over one of the preferences.
    fn prefs_switch(
        self: &Rc<Self>,
        title: &str,
        subtitle: &str,
        get: fn(&Prefs) -> bool,
        set: fn(&mut Prefs, bool),
    ) -> adw::SwitchRow {
        let row = switch_row(title, subtitle, get(&self.app.prefs()));
        let weak = Rc::downgrade(self);
        row.connect_active_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            let on = row.is_active();
            if !settings.change_prefs(|p| set(p, on)) {
                toast(&s("toast_change_failed"));
            }
        });
        row
    }

    /// A switch over one of the engine's settings.
    fn engine_switch(
        self: &Rc<Self>,
        title: &str,
        subtitle: &str,
        get: fn(&NiixEngine) -> bool,
        set: fn(&NiixEngine, bool) -> Result<(), niix_app::core::engine::EngineError>,
    ) -> adw::SwitchRow {
        let row = switch_row(title, subtitle, get(&self.engine));
        let weak = Rc::downgrade(self);
        row.connect_active_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            if settings.refreshing.get() {
                return;
            }
            if let Err(problem) = set(&settings.engine, row.is_active()) {
                toast(&sf("toast_failed", &[&problem.describe()]));
                settings.revert(row, !row.is_active());
            }
        });
        row
    }

    fn revert(&self, row: &adw::SwitchRow, value: bool) {
        self.refreshing.set(true);
        row.set_active(value);
        self.refreshing.set(false);
    }

    fn profile_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_profile"), "avatar-default-symbolic");
        let g = group(None, Some(&s("profile_name_desc")));
        self.name_row.set_subtitle(&self.engine.name().unwrap_or_default());
        let weak = Rc::downgrade(self);
        self.name_row.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.change_name();
            }
        });
        g.add(&self.name_row);
        let photo = action_row(&s("profile_change_photo"), Some(&s("setting_profile_photo_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        photo.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.choose_photo();
            }
        });
        g.add(&photo);
        let remove = action_row(&s("profile_remove_photo"), None, "user-trash-symbolic");
        let weak = Rc::downgrade(self);
        remove.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.remove_photo();
            }
        });
        g.add(&remove);
        let code = action_row(&s("profile_my_code"), Some(&s("profile_code_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        code.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                crate::contact_dialogs::my_code(&settings.dialog, &settings.engine);
            }
        });
        g.add(&code);
        page.add(&g);
        page
    }

    fn change_name(self: &Rc<Self>) {
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let current = settings.engine.name().unwrap_or_default();
            let Some(name) = ask_text(
                &settings.dialog,
                &s("profile_change_name"),
                &s("profile_change_name_body"),
                &current,
                "",
                &s("dialog_save"),
                64,
            )
            .await
            else {
                return;
            };
            let ok = settings.engine.set_name(&name).is_ok();
            toast(&s(if ok { "profile_name_changed" } else { "profile_name_invalid" }));
            if ok {
                settings.name_row.set_subtitle(&name);
            }
        });
    }

    fn choose_photo(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.add_pixbuf_formats();
        filter.set_name(Some(&s("profile_change_photo")));
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let chooser = gtk::FileDialog::builder()
            .title(s("profile_change_photo"))
            .filters(&filters)
            .default_filter(&filter)
            .modal(true)
            .build();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.open_future(settings.window().as_ref()).await else { return };
            let Some(path) = file.path() else { return };
            let engine = settings.engine.clone();
            let shown = crate::crop::adjust(Some(&settings.dialog), &path, move |bytes| {
                let ok = engine.set_picture(Some(&bytes)).is_ok();
                toast(&if ok { s("toast_profile_updated") } else { sf("toast_failed", &[&""]) });
            });
            if !shown {
                toast(&sf("toast_failed", &[&""]));
            }
        });
    }

    fn remove_photo(self: &Rc<Self>) {
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !confirm(
                &settings.dialog,
                &s("profile_remove_photo"),
                &s("profile_remove_photo_confirm"),
                &s("action_delete"),
                true,
            )
            .await
            {
                return;
            }
            match settings.engine.set_picture(None) {
                Ok(()) => toast(&s("toast_profile_updated")),
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
        });
    }

    /// One row per theme, as on the phone: a swatch of its background ringed in its colour.
    fn theme_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_theme"), "applications-graphics-symbolic");
        let g = group(None, None);
        let current = crate::style::current();
        let mut first: Option<gtk::CheckButton> = None;
        for theme in crate::style::THEMES {
            let row = adw::ActionRow::builder().title(theme.name()).use_markup(false).build();
            let swatch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            swatch.add_css_class("theme-swatch");
            swatch.add_css_class(&theme.swatch_class());
            swatch.set_valign(gtk::Align::Center);
            row.add_prefix(&swatch);
            let check = gtk::CheckButton::new();
            check.set_valign(gtk::Align::Center);
            match &first {
                Some(leader) => check.set_group(Some(leader)),
                None => first = Some(check.clone()),
            }
            check.set_active(theme.key == current.key);
            check.connect_toggled(move |check| {
                if check.is_active() {
                    crate::style::select(theme);
                }
            });
            row.add_suffix(&check);
            row.set_activatable_widget(Some(&check));
            g.add(&row);
        }
        page.add(&g);
        page.add(&self.language_group());
        page
    }

    /// The language: the system's, or one chosen here. Windows are built in one language, so
    /// the change shows when NiiX next starts.
    fn language_group(self: &Rc<Self>) -> adw::PreferencesGroup {
        let g = group(None, None);
        let mut names = vec![tr("System default")];
        names.extend(niix_app::i18n::LANGUAGES.iter().map(|(_, name)| (*name).to_owned()));
        let model = gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let row = adw::ComboRow::builder().title(tr("Language")).use_markup(false).model(&model).build();
        let at = self
            .app
            .prefs()
            .language
            .and_then(|code| niix_app::i18n::LANGUAGES.iter().position(|(c, _)| *c == code))
            .and_then(|i| u32::try_from(i.saturating_add(1)).ok())
            .unwrap_or(0);
        row.set_selected(at);
        let weak = Rc::downgrade(self);
        row.connect_selected_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            let chosen = usize::try_from(row.selected())
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| niix_app::i18n::LANGUAGES.get(i))
                .map(|(code, _)| *code);
            if settings.change_prefs(|p| p.language = chosen) {
                toast(&tr("The new language shows when NiiX next starts."));
            } else {
                toast(&s("toast_change_failed"));
            }
        });
        g.add(&row);
        g
    }

    fn privacy_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_privacy"), "security-medium-symbolic");
        let messages = group(Some(&s("settings_section_privacy")), None);
        let privacy = switch_row(
            &s("setting_notification_privacy"),
            &s("setting_notif_desc"),
            flag(crate::notifier::PRIVACY_FLAG, true),
        );
        privacy.connect_active_notify(|row| set_flag(crate::notifier::PRIVACY_FLAG, row.is_active()));
        messages.add(&privacy);
        messages.add(&self.engine_switch(
            &tr("Read receipts"),
            &tr("Tell people when you have read their messages"),
            |engine| engine.read_receipts().unwrap_or(true),
            NiixEngine::set_read_receipts,
        ));
        messages.add(&self.prefs_switch(
            &s("setting_blur_messages"),
            &s("setting_blur_messages_desc"),
            |p| p.blur_previews,
            |p, on| p.blur_previews = on,
        ));
        messages.add(&self.engine_switch(
            &s("setting_allowlist_only"),
            &s("setting_allowlist_desc"),
            NiixEngine::allowlist_only,
            NiixEngine::set_allowlist_only,
        ));
        page.add(&messages);

        let network = group(Some(&s("desktop_network")), None);
        network.add(&self.engine_switch(
            &s("setting_nostr"),
            &s("setting_nostr_desc"),
            NiixEngine::offline_delivery,
            NiixEngine::set_offline_delivery,
        ));
        let relays = action_row(&s("setting_nostr_relays"), Some(&s("setting_nostr_relays_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        relays.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.edit_relays();
            }
        });
        network.add(&relays);
        network.add(&self.engine_switch(
            &s("setting_announce_online"),
            &s("setting_announce_online_desc"),
            NiixEngine::announce_online,
            NiixEngine::set_announce_online,
        ));
        network.add(&self.engine_switch(
            &s("setting_cover_traffic"),
            &s("setting_cover_traffic_desc"),
            NiixEngine::cover_traffic,
            NiixEngine::set_cover_traffic,
        ));
        page.add(&network);
        page
    }

    fn edit_relays(self: &Rc<Self>) {
        let current: Vec<String> = self.engine.relays().iter().map(|r| r.as_str().to_owned()).collect();
        let text = gtk::TextView::builder().wrap_mode(gtk::WrapMode::Char).monospace(true).build();
        text.buffer().set_text(&current.join("\n"));
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&text)
            .vexpand(true)
            .build();
        margins(&scroller, 12, 12);
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let save = gtk::Button::with_label(&s("dialog_save"));
        save.add_css_class("suggested-action");
        let reset = gtk::Button::with_label(&s("nostr_relays_reset"));
        header.pack_end(&save);
        header.pack_start(&reset);
        view.add_top_bar(&header);
        let column = vbox(8);
        let explanation = wrapping_label(&s("nostr_relays_explanation"), &["dim-label"]);
        margins(&explanation, 12, 12);
        column.append(&explanation);
        column.append(&scroller);
        view.set_content(Some(&column));
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            let Some(settings) = weak.upgrade() else { return };
            let buffer = text.buffer();
            let typed = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let lines: Vec<&str> = typed.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let parsed: Vec<RelayUrl> = lines.iter().filter_map(|l| RelayUrl::parse(l)).collect();
            if parsed.len() < lines.len() {
                toast(&s("toast_nostr_relays_none"));
                return;
            }
            match settings.engine.set_relays(&parsed) {
                Ok(()) => {
                    let saved = settings.engine.relays().len();
                    if parsed.is_empty() {
                        toast(&s("toast_nostr_relays_none"));
                    } else {
                        toast(&plural("toast_nostr_relays_saved", saved as u64, &[&saved]));
                    }
                    settings.dialog.pop_subpage();
                }
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
        });
        let weak = Rc::downgrade(self);
        reset.connect_clicked(move |_| {
            let Some(settings) = weak.upgrade() else { return };
            if let Err(problem) = settings.engine.set_relays(&[]) {
                toast(&sf("toast_failed", &[&problem.describe()]));
            }
            settings.dialog.pop_subpage();
        });
        self.dialog.push_subpage(&adw::NavigationPage::new(&view, &s("setting_nostr_relays")));
    }

    fn security_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_security"), "system-lock-screen-symbolic");
        let lock = group(Some(&s("settings_section_security")), None);
        let passcode =
            switch_row(&s("setting_require_passcode"), &s("setting_require_passcode_desc"), self.app.has_passcode());
        let weak = Rc::downgrade(self);
        passcode.connect_active_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            if settings.refreshing.get() {
                return;
            }
            if row.is_active() {
                settings.enable_passcode(row);
            } else {
                settings.disable_passcode(row);
            }
        });
        lock.add(&passcode);
        let change = action_row(&tr("Change passcode"), None, "go-next-symbolic");
        change.set_visible(self.app.has_passcode());
        let weak = Rc::downgrade(self);
        change.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.change_passcode();
            }
        });
        lock.add(&change);
        let shown = change.clone();
        passcode.connect_active_notify(move |row| shown.set_visible(row.is_active()));
        lock.add(&self.prefs_switch(
            &tr("Lock by itself"),
            &tr("With a passcode: when the window is closed to the tray, or after five minutes without use."),
            |p| p.auto_lock,
            |p, on| p.auto_lock = on,
        ));
        let duress = action_row(&s("setting_set_duress"), Some(&s("setting_duress_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        duress.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.set_duress();
            }
        });
        lock.add(&duress);
        let remove_duress = action_row(&tr("Remove duress passcode"), None, "user-trash-symbolic");
        remove_duress.set_visible(self.app.has_duress());
        let weak = Rc::downgrade(self);
        remove_duress.connect_activated(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            match settings.app.set_duress(None) {
                Ok(()) => {
                    toast(&tr("Duress passcode removed."));
                    row.set_visible(false);
                }
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
        });
        lock.add(&remove_duress);

        let current = self.app.prefs().wipe_after_hours;
        let mut options: Vec<u32> = WIPE_HOURS.to_vec();
        if !options.contains(&current) {
            options.push(current);
            options.sort_unstable();
        }
        let labels: Vec<String> =
            options.iter().map(|h| if *h == 0 { s("timer_off") } else { wipe_duration(*h) }).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let inactivity = adw::ComboRow::builder()
            .title(s("setting_inactivity_wipe"))
            .subtitle(s("inactivity_wipe_note"))
            .use_markup(false)
            .model(&gtk::StringList::new(&label_refs))
            .build();
        let selected = options.iter().position(|h| *h == current).unwrap_or(0);
        inactivity.set_selected(u32::try_from(selected).unwrap_or(0));
        let weak = Rc::downgrade(self);
        inactivity.connect_selected_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            let hours = usize::try_from(row.selected()).ok().and_then(|i| options.get(i).copied()).unwrap_or(0);
            if !settings.change_prefs(|p| p.wipe_after_hours = hours) {
                toast(&s("toast_change_failed"));
            }
        });
        lock.add(&inactivity);
        lock.add(&self.prefs_switch(
            &s("setting_disconnect_locked"),
            &s("setting_disconnect_locked_desc"),
            |p| p.disconnect_when_locked,
            |p, on| p.disconnect_when_locked = on,
        ));
        lock.add(&self.prefs_switch(
            &s("setting_ring_locked"),
            &s("setting_ring_locked_desc"),
            |p| p.ring_when_locked,
            |p, on| p.ring_when_locked = on,
        ));
        let key_store = adw::ActionRow::builder()
            .title(s("desktop_key_storage"))
            .subtitle(s(if crate::secret::in_file(&crate::util::data_dir()) {
                "desktop_key_storage_file"
            } else {
                "desktop_key_storage_keyring"
            }))
            .use_markup(false)
            .build();
        lock.add(&key_store);
        page.add(&lock);

        let devices = group(Some(&s("desktop_devices_and_contacts")), None);
        let rows: [(&str, &str, Opener); 3] = [
            ("setting_devices", "setting_devices_desc", Self::devices_page),
            ("setting_blocked", "setting_blocked_desc", Self::blocked_page),
            ("setting_remote_wipe", "setting_remote_wipe_desc", Self::remote_wipe_page),
        ];
        for (title, subtitle, open) in rows {
            let row = action_row(&s(title), Some(&s(subtitle)), "go-next-symbolic");
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(settings) = weak.upgrade() {
                    open(&settings);
                }
            });
            devices.add(&row);
        }
        page.add(&devices);

        let desktop = group(Some(&s("desktop_section")), None);
        let autostart =
            switch_row(&s("desktop_autostart"), &s("desktop_autostart_desc"), self.app.prefs().start_at_login);
        let weak = Rc::downgrade(self);
        autostart.connect_active_notify(move |row| {
            let Some(settings) = weak.upgrade() else { return };
            if settings.refreshing.get() {
                return;
            }
            let on = row.is_active();
            if crate::autostart::set(on) && settings.change_prefs(|p| p.start_at_login = on) {
                return;
            }
            toast(&s("toast_change_failed"));
            settings.revert(row, !on);
        });
        desktop.add(&autostart);
        let tray = self.prefs_switch(
            &tr("Keep running in the tray"),
            &tr("Closing or minimising the window leaves NiiX running, so messages and calls still reach you. Quit from the tray icon's menu."),
            |p| p.close_to_tray,
            |p, on| p.close_to_tray = on,
        );
        desktop.add(&tray);
        page.add(&desktop);

        let danger = group(Some(&s("setting_wipe_now")), None);
        danger.add(&self.prefs_switch(
            &s("setting_wipe_no_confirm"),
            &s("setting_wipe_no_confirm_desc"),
            |p| p.wipe_without_asking,
            |p, on| p.wipe_without_asking = on,
        ));
        let wipe = action_row(&s("setting_wipe_now"), Some(&s("setting_wipe_now_desc")), "user-trash-symbolic");
        wipe.add_css_class("danger");
        let weak = Rc::downgrade(self);
        wipe.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.wipe_now();
            }
        });
        danger.add(&wipe);
        page.add(&danger);
        page
    }

    fn enable_passcode(self: &Rc<Self>, row: &adw::SwitchRow) {
        let (settings, row) = (Rc::clone(self), row.clone());
        glib::spawn_future_local(async move {
            let code = ask_secret(
                &settings.dialog,
                &s("enable_passcode_title"),
                &sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]),
                true,
                &s("dialog_ok"),
            )
            .await;
            let Some(code) = code else {
                settings.revert(&row, false);
                return;
            };
            if code.chars().count() < MIN_PASSCODE_LENGTH {
                toast(&sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]));
                settings.revert(&row, false);
                return;
            }
            let app = Arc::clone(&settings.app);
            let ok = gio::spawn_blocking(move || app.set_passcode(Some(&code)).is_ok()).await.unwrap_or(false);
            toast(&s(if ok { "toast_passcode_enabled" } else { "toast_change_failed" }));
            if !ok {
                settings.revert(&row, false);
            }
            settings.shell.update_tray();
        });
    }

    fn disable_passcode(self: &Rc<Self>, row: &adw::SwitchRow) {
        let (settings, row) = (Rc::clone(self), row.clone());
        glib::spawn_future_local(async move {
            let sure = confirm(
                &settings.dialog,
                &s("warn_disable_passcode_title"),
                &s("warn_disable_passcode_body"),
                &s("warn_disable_passcode_confirm"),
                true,
            )
            .await;
            if !sure {
                settings.revert(&row, true);
                return;
            }
            let app = Arc::clone(&settings.app);
            let ok = gio::spawn_blocking(move || {
                // A duress passcode only works with a passcode: it goes with it.
                if app.has_duress() {
                    app.set_duress(None)?;
                }
                app.set_passcode(None)
            })
            .await
            .is_ok_and(|r| r.is_ok());
            toast(&s(if ok { "toast_passcode_disabled" } else { "toast_change_failed" }));
            if !ok {
                settings.revert(&row, true);
            }
            settings.shell.update_tray();
        });
    }

    fn change_passcode(self: &Rc<Self>) {
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(code) = ask_secret(
                &settings.dialog,
                &tr("Change passcode"),
                &tr("There is no way to recover it. If it is forgotten, the data can't be opened."),
                true,
                &s("dialog_save"),
            )
            .await
            else {
                return;
            };
            if code.chars().count() < MIN_PASSCODE_LENGTH {
                toast(&sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]));
                return;
            }
            let app = Arc::clone(&settings.app);
            let ok = gio::spawn_blocking(move || app.set_passcode(Some(&code)).is_ok()).await.unwrap_or(false);
            toast(&if ok { tr("Passcode saved.") } else { s("toast_change_failed") });
        });
    }

    fn set_duress(self: &Rc<Self>) {
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !settings.app.has_passcode() {
                toast(&s("duress_needs_passcode"));
                return;
            }
            let Some(code) = ask_secret(
                &settings.dialog,
                &s("setting_set_duress"),
                &s("duress_explanation"),
                true,
                &s("dialog_save"),
            )
            .await
            else {
                return;
            };
            if code.chars().count() < MIN_PASSCODE_LENGTH {
                toast(&sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]));
                return;
            }
            let name =
                settings.engine.name().ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| s("default_username"));
            let app = Arc::clone(&settings.app);
            let ok = gio::spawn_blocking(move || app.set_duress(Some((&code, &name))).is_ok()).await.unwrap_or(false);
            toast(&s(if ok { "toast_duress_set" } else { "duress_invalid" }));
        });
    }

    fn wipe_now(self: &Rc<Self>) {
        let dialog = self.dialog.clone();
        wipe(&self.shell, &self.dialog, move || {
            dialog.force_close();
        });
    }

    /// The account's devices: which there are, linking another and removing one.
    fn devices_page(self: &Rc<Self>) {
        let page = subpage(&self.dialog, &s("setting_devices"));
        let holder = Rc::new(std::cell::RefCell::new(Vec::<adw::PreferencesGroup>::new()));
        let reload: Reload = Rc::new(std::cell::RefCell::new(None));
        let weak = Rc::downgrade(self);
        let again = Rc::clone(&reload);
        let run: Rc<dyn Fn()> = Rc::new(move || {
            let Some(settings) = weak.upgrade() else { return };
            for old in holder.borrow_mut().drain(..) {
                page.remove(&old);
            }
            let standing = settings.engine.standing();
            let main = standing == Standing::Main;
            let explained = match standing {
                Standing::Main => s("devices_explain"),
                Standing::Linked => {
                    tr("This device is linked to an account. Devices are linked and unlinked on the main one.")
                }
                Standing::Unlinked => tr("This device was unlinked and can no longer send."),
                Standing::Waiting => String::new(),
            };
            let list = group(None, Some(&explained));
            for device in settings.engine.devices() {
                let title = match (device.main, device.this) {
                    (true, true) => tr("Main device (this one)"),
                    (true, false) => tr("Main device"),
                    (false, true) => tr("Linked device (this one)"),
                    (false, false) => tr("Linked device"),
                };
                let row = adw::ActionRow::builder()
                    .title(&title)
                    .subtitle(short(&device.address.to_string(), 16))
                    .use_markup(false)
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name(if device.main {
                    "phone-symbolic"
                } else {
                    "computer-symbolic"
                }));
                if main && !device.this && !device.main {
                    let remove = gtk::Button::with_label(&s("devices_remove"));
                    remove.add_css_class("destructive-action");
                    remove.set_valign(gtk::Align::Center);
                    let (settings, again, address) = (Rc::clone(&settings), Rc::clone(&again), device.address);
                    remove.connect_clicked(move |_| {
                        let (settings, again) = (Rc::clone(&settings), Rc::clone(&again));
                        glib::spawn_future_local(async move {
                            if !confirm(
                                &settings.dialog,
                                &s("devices_remove_title"),
                                &s("devices_remove_body"),
                                &s("devices_remove"),
                                true,
                            )
                            .await
                            {
                                return;
                            }
                            match settings.engine.unlink_device(&address) {
                                Ok(()) => toast(&s("devices_removed")),
                                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
                            }
                            if let Some(reload) = again.borrow().clone() {
                                reload();
                            }
                        });
                    });
                    row.add_suffix(&remove);
                }
                list.add(&row);
            }
            page.add(&list);
            holder.borrow_mut().push(list);
            if main {
                let actions = adw::PreferencesGroup::new();
                let link =
                    action_row(&s("devices_link_new"), Some(&s("desktop_devices_link_desc")), "list-add-symbolic");
                let (inner, again_link) = (Rc::clone(&settings), Rc::clone(&again));
                link.connect_activated(move |_| inner.enter_link_code(Rc::clone(&again_link)));
                actions.add(&link);
                let picture = action_row(&s("desktop_read_qr_image"), None, "image-x-generic-symbolic");
                let (inner, again_picture) = (Rc::clone(&settings), Rc::clone(&again));
                picture.connect_activated(move |_| inner.read_link_qr(Rc::clone(&again_picture)));
                actions.add(&picture);
                page.add(&actions);
                holder.borrow_mut().push(actions);
            }
        });
        *reload.borrow_mut() = Some(Rc::clone(&run));
        run();
    }

    fn link(self: &Rc<Self>, code: &str, reload: Reload) {
        let Ok(code) = niix_app::core::devices::LinkCode::parse(code.trim()) else {
            toast(&s("devices_not_link_code"));
            return;
        };
        crate::contact_dialogs::link_device(&self.dialog, &self.engine, code, move || {
            if let Some(reload) = reload.borrow().clone() {
                reload();
            }
        });
    }

    fn enter_link_code(self: &Rc<Self>, reload: Reload) {
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(code) = ask_text(
                &settings.dialog,
                &s("devices_link_new"),
                &s("desktop_devices_link_desc"),
                "",
                "niix-link:…",
                &s("devices_link_confirm"),
                0,
            )
            .await
            else {
                return;
            };
            if !code.is_empty() {
                settings.link(&code, reload);
            }
        });
    }

    fn read_link_qr(self: &Rc<Self>, reload: Reload) {
        let chooser = gtk::FileDialog::builder().title(s("desktop_read_qr_image")).modal(true).build();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.open_future(settings.window().as_ref()).await else { return };
            let Some(path) = file.path() else { return };
            let code = gio::spawn_blocking(move || crate::qr_view::read_code(&path)).await.ok().flatten();
            match code {
                Some(code) => settings.link(&code, reload),
                None => toast(&s("desktop_no_qr_found")),
            }
        });
    }

    /// Blocked people, and unblocking them.
    fn blocked_page(self: &Rc<Self>) {
        let page = subpage(&self.dialog, &s("setting_blocked"));
        let holder: Rc<std::cell::RefCell<Option<adw::PreferencesGroup>>> = Rc::new(std::cell::RefCell::new(None));
        let reload: Reload = Rc::new(std::cell::RefCell::new(None));
        let weak = Rc::downgrade(self);
        let again = Rc::clone(&reload);
        let run: Rc<dyn Fn()> = Rc::new(move || {
            let Some(settings) = weak.upgrade() else { return };
            if let Some(old) = holder.borrow_mut().take() {
                page.remove(&old);
            }
            let list = group(None, Some(&s("blocked_explain")));
            let blocked: Vec<Contact> =
                settings.engine.contacts().unwrap_or_default().into_iter().filter(|c| c.blocked).collect();
            if blocked.is_empty() {
                list.add(&wrapping_label(&s("blocked_empty"), &["dim-label"]));
            }
            for contact in blocked {
                let address = contact.address.to_string();
                let title = if contact.name.is_empty() { short(&address, 12) } else { contact.name.clone() };
                let row =
                    adw::ActionRow::builder().title(&title).subtitle(short(&address, 16)).use_markup(false).build();
                let unblock = gtk::Button::with_label(&s("menu_unblock"));
                unblock.set_valign(gtk::Align::Center);
                let (settings, again, id) = (Rc::clone(&settings), Rc::clone(&again), contact.id);
                unblock.connect_clicked(move |_| {
                    let (settings, again) = (Rc::clone(&settings), Rc::clone(&again));
                    glib::spawn_future_local(async move {
                        if !confirm(
                            &settings.dialog,
                            &s("blocked_unblock_title"),
                            &s("blocked_unblock_body"),
                            &s("menu_unblock"),
                            false,
                        )
                        .await
                        {
                            return;
                        }
                        match settings.engine.set_blocked(id, false) {
                            Ok(()) => toast(&s("toast_unblocked")),
                            Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
                        }
                        if let Some(reload) = again.borrow().clone() {
                            reload();
                        }
                    });
                });
                row.add_suffix(&unblock);
                list.add(&row);
            }
            page.add(&list);
            *holder.borrow_mut() = Some(list);
        });
        *reload.borrow_mut() = Some(Rc::clone(&run));
        run();
    }

    /// Remote wipe, as on the phone: choosing who may erase this device, revoking that, and
    /// erasing the device of someone who chose this one.
    fn remote_wipe_page(self: &Rc<Self>) {
        let page = subpage(&self.dialog, &s("setting_remote_wipe"));
        let holder: Rc<std::cell::RefCell<Option<adw::PreferencesGroup>>> = Rc::new(std::cell::RefCell::new(None));
        let reload: Reload = Rc::new(std::cell::RefCell::new(None));
        let weak = Rc::downgrade(self);
        let again = Rc::clone(&reload);
        let run: Rc<dyn Fn()> = Rc::new(move || {
            let Some(settings) = weak.upgrade() else { return };
            if let Some(old) = holder.borrow_mut().take() {
                page.remove(&old);
            }
            let contacts = settings.engine.contacts().unwrap_or_default();
            let content = group(Some(&s("remote_wipe_title")), Some(&s("remote_wipe_explain")));
            let row = |title: &str, icon: &str, run: Box<dyn Fn()>| {
                let r = action_row(title, None, icon);
                r.connect_activated(move |_| run());
                content.add(&r);
            };
            let (inner, again_nominate) = (Rc::clone(&settings), Rc::clone(&again));
            row(
                &s("remote_wipe_nominate"),
                "list-add-symbolic",
                Box::new(move || inner.nominate(Rc::clone(&again_nominate))),
            );
            for contact in contacts.iter().filter(|c| c.may_wipe) {
                let (inner, again_revoke, id) = (Rc::clone(&settings), Rc::clone(&again), contact.id);
                let label = sf("remote_wipe_revoke", &[&contact.name]);
                row(
                    &label,
                    "edit-delete-symbolic",
                    Box::new(move || {
                        match inner.engine.set_may_wipe(id, false) {
                            Ok(()) => toast(&s("remote_wipe_revoked")),
                            Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
                        }
                        if let Some(reload) = again_revoke.borrow().clone() {
                            reload();
                        }
                    }),
                );
            }
            let inner = Rc::clone(&settings);
            row(&s("remote_wipe_send"), "user-trash-symbolic", Box::new(move || inner.send_wipe()));
            page.add(&content);
            *holder.borrow_mut() = Some(content);
        });
        *reload.borrow_mut() = Some(Rc::clone(&run));
        run();
    }

    fn nominate(self: &Rc<Self>, reload: Reload) {
        let candidates: Vec<Contact> = self
            .engine
            .contacts()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.accepted && !c.blocked && !c.may_wipe)
            .collect();
        if candidates.is_empty() {
            toast(&s("remote_wipe_none_nominated"));
            return;
        }
        let labels: Vec<String> =
            candidates.iter().map(|c| format!("{} ({})", c.name, short(&c.address.to_string(), 8))).collect();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(index) = choose(&settings.dialog, &s("remote_wipe_nominate"), "", &labels).await else { return };
            let Some(contact) = candidates.get(index) else { return };
            // They are told straight away; until they know, they can't act on it.
            match settings.engine.set_may_wipe(contact.id, true) {
                Ok(()) => toast(&s("remote_wipe_nominated_toast")),
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
            if let Some(reload) = reload.borrow().clone() {
                reload();
            }
        });
    }

    fn send_wipe(self: &Rc<Self>) {
        let allowed: Vec<Contact> =
            self.engine.contacts().unwrap_or_default().into_iter().filter(|c| c.can_wipe && !c.blocked).collect();
        if allowed.is_empty() {
            inform(&self.dialog, &s("remote_wipe_send"), &s("remote_wipe_nobody_nominated_you"));
            return;
        }
        let labels: Vec<String> = allowed.iter().map(|c| c.name.clone()).collect();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(index) = choose(&settings.dialog, &s("remote_wipe_send"), "", &labels).await else { return };
            let Some(contact) = allowed.get(index) else { return };
            if !confirm(
                &settings.dialog,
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
            match settings.engine.wipe_contact(contact.id) {
                Ok(()) => toast(&s("remote_wipe_sent")),
                Err(problem) => toast(&sf("toast_failed", &[&problem.describe()])),
            }
        });
    }

    fn backup_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_backup"), "document-save-symbolic");
        let g = group(Some(&s("settings_section_backup")), Some(&s("settings_cat_backup_desc")));
        let export = action_row(&s("setting_export"), Some(&s("setting_export_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        export.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.export();
            }
        });
        g.add(&export);
        let import = action_row(&s("setting_import"), Some(&s("setting_import_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        import.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.import();
            }
        });
        g.add(&import);
        page.add(&g);
        page
    }

    fn export(self: &Rc<Self>) {
        let stamp = glib::DateTime::now_local()
            .ok()
            .and_then(|t| t.format("%Y%m%d-%H%M%S").ok())
            .map(|t| t.to_string())
            .unwrap_or_default();
        let chooser = gtk::FileDialog::builder()
            .title(s("setting_export"))
            .initial_name(format!("niix-backup-{stamp}.niix"))
            .modal(true)
            .build();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.save_future(settings.window().as_ref()).await else { return };
            let Some(path) = file.path() else { return };
            let Some(phrase) = ask_secret(
                &settings.dialog,
                &s("setting_export"),
                &sf("backup_path_hint", &[&path.display()]),
                true,
                &s("dialog_ok"),
            )
            .await
            else {
                return;
            };
            if phrase.chars().count() < MIN_PASSPHRASE_CHARS {
                toast(&sf("lock_too_short", &[&MIN_PASSPHRASE_CHARS]));
                return;
            }
            let app = Arc::clone(&settings.app);
            let done = gio::spawn_blocking(move || app.backup(&phrase, &path).map_err(|e| e.describe()))
                .await
                .unwrap_or_else(|_| Err(String::new()));
            match done {
                Ok(()) => toast(&s("toast_exported")),
                Err(problem) => toast(&sf("toast_failed", &[&problem])),
            }
        });
    }

    fn import(self: &Rc<Self>) {
        let chooser = gtk::FileDialog::builder().title(s("setting_import")).modal(true).build();
        let settings = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.open_future(settings.window().as_ref()).await else { return };
            let Some(path) = file.path() else { return };
            let Some(phrase) = ask_secret(
                &settings.dialog,
                &s("setting_import"),
                &sf("backup_path_hint", &[&path.display()]),
                false,
                &s("dialog_ok"),
            )
            .await
            else {
                return;
            };
            // Importing replaces the account here, so it asks for the passcode the restored
            // account opens with when this one has one.
            let passcode = if settings.app.has_passcode() {
                let Some(code) = ask_secret(
                    &settings.dialog,
                    &s("hint_new_passcode"),
                    &s("setting_import_desc"),
                    true,
                    &s("dialog_ok"),
                )
                .await
                else {
                    return;
                };
                if code.chars().count() < MIN_PASSCODE_LENGTH {
                    toast(&sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]));
                    return;
                }
                Some(code)
            } else {
                None
            };
            toast(&s("desktop_restoring"));
            let app = Arc::clone(&settings.app);
            let done = gio::spawn_blocking(move || {
                app.replace_from_backup(&phrase, &path, passcode.as_deref()).map_err(|e| e.describe())
            })
            .await
            .unwrap_or_else(|_| Err(String::new()));
            match done {
                Ok(()) => {
                    toast(&s("toast_imported"));
                    settings.dialog.force_close();
                    // Everything on screen belonged to the account that was replaced.
                    settings.shell.after_unlock();
                }
                Err(problem) => toast(&sf("toast_failed", &[&problem])),
            }
        });
    }

    fn about_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = page(&s("settings_cat_about"), "help-about-symbolic");
        let g = group(Some(&s("settings_section_about")), None);
        let version = adw::ActionRow::builder()
            .title(s("app_name"))
            .subtitle(niix_app::VERSION)
            .subtitle_selectable(true)
            .use_markup(false)
            .build();
        version.add_css_class("property");
        g.add(&version);
        let source_url = format!("https://{}", s("setting_source_url"));
        let source = action_row(&s("setting_source"), Some(&source_url), "adw-external-link-symbolic");
        let weak = Rc::downgrade(self);
        source.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.launch_uri(&source_url);
            }
        });
        g.add(&source);
        let feedback =
            action_row(&s("setting_feedback"), Some(&s("setting_feedback_desc")), "adw-external-link-symbolic");
        let weak = Rc::downgrade(self);
        feedback.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.launch_uri(&s("feedback_url"));
            }
        });
        g.add(&feedback);
        let diagnostics =
            action_row(&s("setting_diagnostics"), Some(&s("setting_diagnostics_desc")), "go-next-symbolic");
        let weak = Rc::downgrade(self);
        diagnostics.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.show_diagnostics();
            }
        });
        g.add(&diagnostics);
        let donate = action_row(
            &tr("Donate (Monero)"),
            Some(&tr("Monero address for supporting development")),
            "go-next-symbolic",
        );
        let weak = Rc::downgrade(self);
        donate.connect_activated(move |_| {
            if let Some(settings) = weak.upgrade() {
                settings.donation();
            }
        });
        g.add(&donate);
        page.add(&g);
        page
    }

    /// What has happened recently, kept only in memory, to read or copy into a bug report.
    fn show_diagnostics(&self) {
        let text = diagnostics_text();
        let label = gtk::Label::builder()
            .label(&text)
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
        let dialog = adw::AlertDialog::new(Some(&s("setting_diagnostics")), Some(&s("setting_diagnostics_desc")));
        dialog.set_extra_child(Some(&scroller));
        dialog.add_response("close", &s("dialog_close"));
        dialog.add_response("copy", &s("action_copy"));
        dialog.set_close_response("close");
        dialog.set_default_response(Some("copy"));
        dialog.connect_response(Some("copy"), move |dialog, _| {
            dialog.clipboard().set_text(&text);
            toast(&s("diagnostics_copied"));
        });
        dialog.present(Some(&self.dialog));
    }

    fn donation(&self) {
        // The address is shown whole: broken across lines with hyphens, it could be copied wrong.
        const SPOT: &str = "@@NIIX_ADDRESS@@";
        let text = niix_app::i18n::trf(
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
        dialog.add_response("close", &s("dialog_close"));
        dialog.add_response("copy", &tr("Copy address"));
        dialog.set_close_response("close");
        dialog.set_default_response(Some("copy"));
        dialog.connect_response(Some("copy"), |dialog, _| {
            dialog.clipboard().set_text(niix_app::DONATION_ADDRESS);
            toast(&tr("Address copied"));
        });
        dialog.present(Some(&self.dialog));
    }

    fn launch_uri(&self, uri: &str) {
        gtk::UriLauncher::new(uri).launch(self.window().as_ref(), gio::Cancellable::NONE, |_| {});
    }
}

/// Deletes everything on this computer, after asking unless "wipe without asking" is on; with
/// linked devices, asks whether they are erased too (yes unless unticked). `before` runs once it
/// is certain to happen.
pub fn wipe(shell: &Rc<Shell>, parent: &impl IsA<gtk::Widget>, before: impl Fn() + 'static) {
    let others = shell.app.engine().is_some_and(|e| e.devices().len() > 1);
    let parent: gtk::Widget = parent.clone().upcast();
    let shell = Rc::clone(shell);
    glib::spawn_future_local(async move {
        let everywhere = if shell.app.prefs().wipe_without_asking {
            others
        } else {
            let dialog = adw::AlertDialog::new(Some(&s("wipe_now_title")), Some(&s("wipe_now_body")));
            dialog.add_response("cancel", &s("dialog_cancel"));
            dialog.add_response("wipe", &s("wipe_now_confirm"));
            dialog.set_response_appearance("wipe", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let tick = gtk::CheckButton::builder().label(tr("Also erase my linked devices")).active(true).build();
            if others {
                dialog.set_extra_child(Some(&tick));
            }
            if dialog.choose_future(Some(&parent)).await != "wipe" {
                return;
            }
            others && tick.is_active()
        };
        before();
        let app = Arc::clone(&shell.app);
        let _ = gio::spawn_blocking(move || {
            // Here, whatever happens to the request to the other devices.
            if !everywhere || app.wipe_everywhere().is_err() {
                let _ = app.wipe();
            }
        })
        .await;
        toast(&s("wipe_now_done"));
        shell.wiped();
    });
}

fn diagnostics_text() -> String {
    let mut out = format!(
        "NiiX desktop {}\n{} {}\nFlatpak: {}\nKey store: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::updates::in_flatpak(),
        if crate::secret::in_file(&crate::util::data_dir()) { "file" } else { "keyring" }
    );
    for (at, line) in niix_app::core::diag::lines() {
        out.push_str(&crate::util::clock_time(at));
        out.push(' ');
        out.push_str(&line);
        out.push('\n');
    }
    out
}
