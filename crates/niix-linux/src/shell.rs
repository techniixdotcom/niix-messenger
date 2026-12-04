//! The application: one window, which shows setup, the lock screen, device linking or the chats,
//! and which hides rather than quits when closed, so messages keep arriving. Quitting is in the
//! menu.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use niix_app::core::devices::Standing;
use niix_app::messages::Describe;
use niix_app::{App, AppError, Stage};

use crate::call_audio::Ringer;
use crate::main_page::MainPage;
use crate::notifier::Notifier;
use crate::res::{s, sf};
use crate::tray::{Tray, TrayEvent};
use crate::ui::{self, hbox, margins, toast, vbox, wrapping_label};

thread_local! {
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

/// The shortest passcode NiiX asks for when one is chosen, in characters, as it always has.
pub const MIN_PASSCODE_LENGTH: usize = 8;
/// The shortest passcode tried at the lock screen: passcodes made before the minimum was
/// raised still open.
const MIN_UNLOCK_LENGTH: usize = 6;

/// How often the inactivity wipe is checked while NiiX keeps running.
const INACTIVITY_CHECK: Duration = Duration::from_secs(15 * 60);
/// How often the auto-lock looks.
const AUTO_LOCK_CHECK: Duration = Duration::from_secs(10);
/// Locks a minute after the window is closed to the background.
const HIDDEN_TIMEOUT: Duration = Duration::from_secs(60);
/// Locks five minutes after the window was last in front.
const INACTIVE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Screens not shown any more are dropped after this.
const STACK_CLEANUP: Duration = Duration::from_millis(600);
/// The file that says the background notice was shown.
const NOTICE_FILE: &str = "background-notice-shown";

/// Quits for real: the window closes rather than going to the background, and NiiX stops.
pub fn quit(application: &adw::Application) {
    QUITTING.with(|q| q.set(true));
    for window in application.windows() {
        window.close();
    }
    application.quit();
}

/// The app's one window, and what is in it.
pub struct Shell {
    /// The application layer.
    pub app: Arc<App>,
    /// The window.
    pub window: adw::ApplicationWindow,
    stack: gtk::Stack,
    /// Notifications.
    pub notifier: Notifier,
    tray: Tray,
    in_tray: Cell<bool>,
    main: RefCell<Option<Rc<MainPage>>>,
    unlock: RefCell<Option<Rc<UnlockPage>>>,
    /// A call rings while NiiX is locked.
    locked_ringing: Cell<bool>,
    /// Unlocking was asked for while it rang: the call is answered once unlocked.
    answer_after_unlock: Cell<bool>,
    ringer: RefCell<Option<Ringer>>,
    hidden_since: Cell<Option<Instant>>,
    inactive_since: Cell<Option<Instant>>,
    shown: Cell<u64>,
}

impl Shell {
    /// Builds the window and shows whatever the app's state calls for.
    pub fn new(application: &adw::Application, app: Arc<App>) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(application)
            .title(s("app_name"))
            .default_width(1100)
            .default_height(760)
            .width_request(360)
            .height_request(480)
            .build();
        let toasts = adw::ToastOverlay::new();
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        toasts.set_child(Some(&stack));
        window.set_content(Some(&toasts));
        ui::set_toast_overlay(&toasts);
        let (tray_events, heard) = async_channel::unbounded();
        let tray = Tray::start(app.runtime(), tray_events);
        let shell = Rc::new(Self {
            app,
            window,
            stack,
            notifier: Notifier::new(application),
            tray,
            in_tray: Cell::new(false),
            main: RefCell::new(None),
            unlock: RefCell::new(None),
            locked_ringing: Cell::new(false),
            answer_after_unlock: Cell::new(false),
            ringer: RefCell::new(None),
            hidden_since: Cell::new(None),
            inactive_since: Cell::new(None),
            shown: Cell::new(0),
        });
        shell.add_actions(application);
        shell.follow_tray(heard);
        shell.follow_locked_arrivals();
        shell.follow_locked_ringing();
        shell.auto_lock();
        shell.check_inactivity();
        shell.hide_when_minimised();
        // Closing the window leaves NiiX running, the way the phone app keeps its service, so
        // messages still arrive; it says so the first time. This handler is also what keeps the
        // shell alive for as long as its window: everything else holds it weakly.
        let keep = Rc::clone(&shell);
        shell.window.connect_close_request(move |window| {
            if QUITTING.with(Cell::get) {
                keep.close_main();
                return glib::Propagation::Proceed;
            }
            // "Keep running in the tray" off: closing the window quits.
            if !keep.app.prefs().close_to_tray {
                keep.quit();
                return glib::Propagation::Stop;
            }
            window.set_visible(false);
            keep.background_notice();
            glib::Propagation::Stop
        });
        shell.show_start();
        shell
    }

    fn add_actions(self: &Rc<Self>, application: &adw::Application) {
        let action = |name: &str, run: fn(&Rc<Self>)| {
            let a = gio::SimpleAction::new(name, None);
            let shell = Rc::downgrade(self);
            a.connect_activate(move |_, _| {
                if let Some(shell) = shell.upgrade() {
                    run(&shell);
                }
            });
            application.add_action(&a);
        };
        action("show", |shell| shell.present());
        action("lock", |shell| shell.lock_now());
        action("decline-call", |shell| {
            if let Some(engine) = shell.app.engine() {
                for call in engine.calls() {
                    engine.end_call(call.id);
                }
            }
            // A call ringing while locked isn't a call yet; it's declined at the doorbell.
            shell.app.decline_locked_call();
        });
        action("answer-call", |shell| {
            shell.present();
            if shell.app.stage() == Stage::Open {
                if let Some(main) = shell.main.borrow().clone() {
                    main.answer_call();
                }
            } else {
                // Picked up as soon as the passcode is in; the lock screen says so.
                shell.answer_after_unlock.set(true);
            }
        });
        let open = gio::SimpleAction::new("open-conversation", Some(glib::VariantTy::INT64));
        let shell = Rc::downgrade(self);
        open.connect_activate(move |_, parameter| {
            let Some(shell) = shell.upgrade() else { return };
            let Some(id) = parameter.and_then(glib::Variant::get::<i64>) else { return };
            shell.present();
            if let Some(main) = shell.main.borrow().clone() {
                main.open_conversation(id);
            }
        });
        application.add_action(&open);
        application.set_accels_for_action("app.lock", &["<Control>l"]);
    }

    /// Shows the window.
    pub fn present(&self) {
        self.window.present();
    }

    /// Tells the user once that closing the window didn't quit NiiX.
    fn background_notice(&self) {
        let marker = crate::util::data_dir().join(NOTICE_FILE);
        if marker.exists() {
            return;
        }
        let _ = niix_app::write_private(&marker, b"1");
        let Some(application) = self.window.application() else { return };
        let notification = gio::Notification::new(&s("app_name"));
        notification.set_body(Some(&s("desktop_background_notice")));
        notification.set_default_action("app.show");
        notification.add_button(&s("desktop_quit"), "app.quit");
        application.send_notification(Some("background"), &notification);
    }

    /// While locked, says that something arrived, and nothing more: what it is can't be known
    /// until unlocking, and notifications are kept by the desktop.
    fn follow_locked_arrivals(self: &Rc<Self>) {
        let (tx, rx) = async_channel::unbounded::<()>();
        let arrived = self.app.arrived_while_locked();
        self.app.runtime().spawn(async move {
            loop {
                arrived.notified().await;
                if tx.send(()).await.is_err() {
                    return;
                }
            }
        });
        let shell = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while rx.recv().await.is_ok() {
                let Some(shell) = shell.upgrade() else { return };
                if shell.app.stage() != Stage::Open {
                    shell.notifier.locked_message();
                }
            }
        });
    }

    /// A call ringing while NiiX is locked: it rings and says a call is coming in, and nothing
    /// more until the passcode is entered.
    fn follow_locked_ringing(self: &Rc<Self>) {
        let (tx, rx) = async_channel::unbounded::<bool>();
        let mut ringing = self.app.ringing_while_locked();
        self.app.runtime().spawn(async move {
            while ringing.changed().await.is_ok() {
                let now = *ringing.borrow_and_update();
                if tx.send(now).await.is_err() {
                    return;
                }
            }
        });
        let shell = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(ringing) = rx.recv().await {
                let Some(shell) = shell.upgrade() else { return };
                shell.locked_ringing.set(ringing);
                if let Some(page) = shell.unlock.borrow().as_ref() {
                    page.set_ringing(ringing);
                }
                if ringing {
                    shell.notifier.incoming_call();
                    shell.start_ringing();
                } else if !shell.main.borrow().as_ref().is_some_and(|m| m.call_is_ringing()) {
                    shell.notifier.cancel_incoming_call();
                    shell.stop_ringing();
                }
            }
        });
    }

    /// Rings, if it isn't already.
    pub fn start_ringing(&self) {
        let mut ringer = self.ringer.borrow_mut();
        if ringer.is_none() {
            *ringer = Ringer::start(true);
        }
    }

    /// Stops ringing.
    pub fn stop_ringing(&self) {
        self.ringer.borrow_mut().take();
    }

    /// True while a call rings behind the lock.
    pub fn locked_ringing(&self) -> bool {
        self.locked_ringing.get()
    }

    /// Locks NiiX by itself when it has a passcode: a minute after its window is closed to the
    /// background, and five minutes after the window was last in front. A call in progress holds
    /// it for as long as it lasts.
    fn auto_lock(self: &Rc<Self>) {
        let shell = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if let Some(shell) = shell.upgrade()
                && window.is_active()
            {
                shell.record_use();
                // Coming back to an open chat reads what arrived meanwhile.
                let main = shell.main.borrow().clone();
                if let Some(main) = main {
                    main.reload_open_chat();
                }
            }
        });
        let shell = Rc::downgrade(self);
        glib::timeout_add_local(AUTO_LOCK_CHECK, move || {
            let Some(shell) = shell.upgrade() else { return glib::ControlFlow::Break };
            shell.check_auto_lock();
            glib::ControlFlow::Continue
        });
    }

    fn record_use(&self) {
        self.hidden_since.set(None);
        self.inactive_since.set(None);
    }

    fn check_auto_lock(self: &Rc<Self>) {
        if !self.app.has_passcode() || self.app.stage() != Stage::Open || !self.app.prefs().auto_lock {
            self.record_use();
            return;
        }
        let now = Instant::now();
        if self.window.is_visible() {
            self.hidden_since.set(None);
        } else if self.hidden_since.get().is_none() {
            self.hidden_since.set(Some(now));
        }
        if self.window.is_active() {
            self.inactive_since.set(None);
            return;
        }
        if self.inactive_since.get().is_none() {
            self.inactive_since.set(Some(now));
        }
        let due = self.hidden_since.get().is_some_and(|t| now.duration_since(t) >= HIDDEN_TIMEOUT)
            || self.inactive_since.get().is_some_and(|t| now.duration_since(t) >= INACTIVE_TIMEOUT);
        if !due {
            return;
        }
        if self.app.engine().is_some_and(|engine| !engine.calls().is_empty()) {
            return;
        }
        self.record_use();
        self.lock_now();
    }

    /// The inactivity wipe, checked while NiiX keeps running as well as when it starts: a
    /// computer left with NiiX open but locked has to be erased on time too.
    fn check_inactivity(self: &Rc<Self>) {
        let shell = Rc::downgrade(self);
        glib::timeout_add_local(INACTIVITY_CHECK, move || {
            let Some(shell) = shell.upgrade() else { return glib::ControlFlow::Break };
            let app = Arc::clone(&shell.app);
            let weak = Rc::downgrade(&shell);
            glib::spawn_future_local(async move {
                let wiped = gio::spawn_blocking(move || app.wipe_if_unused()).await.unwrap_or(false);
                if let Some(shell) = weak.upgrade()
                    && wiped
                {
                    shell.notifier.withdraw_all();
                    shell.show_onboarding();
                }
            });
            glib::ControlFlow::Continue
        });
    }

    fn follow_tray(self: &Rc<Self>, heard: async_channel::Receiver<TrayEvent>) {
        let shell = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = heard.recv().await {
                let Some(shell) = shell.upgrade() else { break };
                match event {
                    TrayEvent::Ready => {
                        shell.in_tray.set(true);
                        shell.update_tray();
                    }
                    TrayEvent::Gone => shell.in_tray.set(false),
                    TrayEvent::Toggle if shell.window.is_visible() && shell.window.is_active() => {
                        shell.window.set_visible(false);
                    }
                    TrayEvent::Toggle | TrayEvent::Show => shell.present(),
                    TrayEvent::Lock => shell.lock_now(),
                    TrayEvent::Quit => shell.quit(),
                }
            }
        });
    }

    /// Offers "Lock now" in the tray while there is something to lock.
    pub fn update_tray(&self) {
        self.tray.set_lockable(self.app.has_passcode() && self.app.stage() == Stage::Open);
    }

    /// Minimised with a tray to go to: the window leaves the taskbar and stays in the tray. Only
    /// where the desktop tells a window it was minimised, which X11 does and most Wayland
    /// desktops don't; there, closing the window is the way to the background.
    fn hide_when_minimised(self: &Rc<Self>) {
        let shell = Rc::downgrade(self);
        self.window.connect_realize(move |window| {
            let Some(toplevel) = window.surface().and_downcast::<gtk::gdk::Toplevel>() else { return };
            let shell = shell.clone();
            toplevel.connect_state_notify(move |toplevel| {
                let Some(shell) = shell.upgrade() else { return };
                if toplevel.state().contains(gtk::gdk::ToplevelState::MINIMIZED)
                    && shell.in_tray.get()
                    && shell.app.prefs().close_to_tray
                    && shell.window.is_visible()
                    && !QUITTING.with(Cell::get)
                {
                    // Not from inside the notification: the surface is still changing state.
                    let weak = Rc::downgrade(&shell);
                    glib::idle_add_local_once(move || {
                        if let Some(shell) = weak.upgrade() {
                            shell.window.set_visible(false);
                        }
                    });
                }
            });
        });
    }

    /// Picks the first screen: setup, the lock screen, or straight in without a passcode.
    pub fn show_start(self: &Rc<Self>) {
        match self.app.stage() {
            Stage::New => self.show_onboarding(),
            Stage::Open => self.after_unlock(),
            Stage::Locked { passcode: true } => self.show_unlock(),
            Stage::Locked { passcode: false } => {
                self.show(&loading_page(&s("step_open")), "loading");
                let app = Arc::clone(&self.app);
                let shell = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let opened = gio::spawn_blocking(move || app.unlock(None)).await;
                    let Some(shell) = shell.upgrade() else { return };
                    match opened {
                        Ok(Ok(())) if shell.app.stage() == Stage::New => shell.show_onboarding(),
                        Ok(Ok(())) => shell.after_unlock(),
                        Ok(Err(problem)) => shell.show(&problem_page(&problem.describe_with_detail()), "problem"),
                        Err(_) => shell.show(&problem_page(&s("console_failed")), "problem"),
                    }
                });
            }
        }
    }

    /// Stops the chats screen's work before another screen replaces it.
    fn close_main(&self) {
        if let Some(main) = self.main.borrow_mut().take() {
            main.dispose();
        }
    }

    /// First start, or after a wipe.
    pub fn show_onboarding(self: &Rc<Self>) {
        self.unlock.borrow_mut().take();
        self.close_main();
        let page = onboarding_page(self);
        self.show(&page, "onboarding");
        self.update_tray();
    }

    fn show_unlock(self: &Rc<Self>) {
        self.close_main();
        let page = UnlockPage::new(self);
        page.set_ringing(self.locked_ringing.get());
        self.show(&page.widget, "unlock");
        *self.unlock.borrow_mut() = Some(page);
        self.update_tray();
    }

    fn show_link(self: &Rc<Self>) {
        self.unlock.borrow_mut().take();
        self.close_main();
        let page = link_page(self);
        self.show(&page, "link");
    }

    /// Everything after the database is open: the link screen if this computer is waiting to
    /// join an account, otherwise the chats.
    pub fn after_unlock(self: &Rc<Self>) {
        let Some(engine) = self.app.engine() else {
            self.show_start();
            return;
        };
        if engine.standing() == Standing::Waiting {
            self.show_link();
            return;
        }
        self.unlock.borrow_mut().take();
        self.close_main();
        let page = MainPage::new(self, engine);
        self.show(&page.widget(), "main");
        *self.main.borrow_mut() = Some(page);
        self.update_tray();
        // Unlocked to answer the call that rang: it is answered as it comes through.
        if self.answer_after_unlock.replace(false) || self.locked_ringing.get() {
            self.app.answer_next_call();
        }
    }

    /// Locks now, if there is a passcode to come back with.
    pub fn lock_now(self: &Rc<Self>) {
        if !self.app.has_passcode() || self.app.stage() != Stage::Open {
            return;
        }
        self.close_main();
        self.notifier.withdraw_all();
        crate::chat_page::forget_revealed();
        crate::util::clear_temp();
        let app = Arc::clone(&self.app);
        let shell = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let _ = gio::spawn_blocking(move || app.lock_now()).await;
            if let Some(shell) = shell.upgrade() {
                shell.show_unlock();
            }
        });
    }

    /// After a wipe, here or from afar.
    pub fn wiped(self: &Rc<Self>) {
        self.notifier.withdraw_all();
        self.close_main();
        crate::chat_page::forget_revealed();
        crate::util::clear_temp();
        self.show_onboarding();
    }

    /// Quits: notifications go, and NiiX stops.
    pub fn quit(self: &Rc<Self>) {
        self.notifier.withdraw_all();
        self.stop_ringing();
        self.close_main();
        crate::util::clear_temp();
        if let Some(application) = self.window.application().and_downcast::<adw::Application>() {
            quit(&application);
        }
    }

    fn show(self: &Rc<Self>, widget: &impl IsA<gtk::Widget>, name: &str) {
        if let Some(old) = self.stack.child_by_name(name) {
            self.stack.remove(&old);
        }
        self.stack.add_named(widget, Some(name));
        self.stack.set_visible_child_name(name);
        let generation = self.shown.get().wrapping_add(1);
        self.shown.set(generation);
        // Screens that aren't shown any more are dropped, so nothing they hold stays in memory.
        let shell = Rc::downgrade(self);
        glib::timeout_add_local_once(STACK_CLEANUP, move || {
            let Some(shell) = shell.upgrade() else { return };
            if shell.shown.get() != generation {
                return;
            }
            let visible = shell.stack.visible_child();
            let mut child = shell.stack.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                if Some(&current) != visible.as_ref() {
                    shell.stack.remove(&current);
                }
            }
        });
    }
}

/// A window that only says what went wrong starting up.
pub fn fatal(application: &adw::Application, problem: &str) {
    let window =
        adw::ApplicationWindow::builder().application(application).title(s("app_name")).default_width(520).build();
    window.set_content(Some(&problem_page(problem)));
    window.present();
}

fn problem_page(problem: &str) -> gtk::Widget {
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.set_content(Some(&ui::status_page("dialog-warning-symbolic", &s("app_name"), problem)));
    view.upcast()
}

/// A spinner and one line, while something slow happens before any screen can show.
fn loading_page(message: &str) -> gtk::Widget {
    let column = vbox(18);
    column.set_valign(gtk::Align::Center);
    column.set_halign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_spinning(true);
    spinner.set_size_request(48, 48);
    column.append(&spinner);
    let label = gtk::Label::new(Some(message));
    label.add_css_class("dim-label");
    column.append(&label);
    column.upcast()
}

fn brand_header(subtitle: &str) -> gtk::Box {
    let column = vbox(6);
    column.set_halign(gtk::Align::Center);
    let brand = gtk::Label::new(Some("NiiX"));
    brand.add_css_class("niix-brand");
    column.append(&brand);
    let line = wrapping_label(subtitle, &["niix-subtitle"]);
    line.set_justify(gtk::Justification::Center);
    line.set_xalign(0.5);
    column.append(&line);
    column
}

fn scrolling_clamp(content: &impl IsA<gtk::Widget>, width: i32) -> gtk::Widget {
    let clamp = adw::Clamp::builder().maximum_size(width).child(content).build();
    margins(&clamp, 24, 18);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&clamp)
        .vexpand(true)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.set_content(Some(&scroller));
    view.upcast()
}

/// First start: a new account here, or this computer joining the account on the phone. The
/// passcode and duress passcode work as on the phone, and are this device's own either way.
fn onboarding_page(shell: &Rc<Shell>) -> gtk::Widget {
    let content = vbox(18);
    content.append(&brand_header(&s("onboarding_subtitle")));
    let username = adw::EntryRow::builder().title(s("hint_username")).build();
    if let Some(text) = username.delegate().and_downcast::<gtk::Text>() {
        text.set_max_length(30);
    }
    let passcode = adw::PasswordEntryRow::builder().title(s("hint_passcode_digits")).build();
    let confirm = adw::PasswordEntryRow::builder().title(s("hint_passcode_confirm")).build();
    let duress = adw::PasswordEntryRow::builder().title(s("hint_duress_optional")).build();
    let group = adw::PreferencesGroup::new();
    group.add(&username);
    group.add(&passcode);
    group.add(&confirm);
    group.add(&duress);
    content.append(&group);
    content.append(&wrapping_label(&s("onboarding_hint"), &["dim-label", "caption"]));
    let create = gtk::Button::with_label(&s("onboarding_create"));
    create.add_css_class("suggested-action");
    create.add_css_class("pill");
    let link = gtk::Button::with_label(&s("desktop_link_to_phone"));
    link.add_css_class("pill");
    let buttons = vbox(10);
    buttons.set_halign(gtk::Align::Center);
    buttons.append(&create);
    buttons.append(&link);
    content.append(&buttons);
    content.append(&wrapping_label(&s("desktop_link_explain"), &["dim-label", "caption"]));
    let console = vbox(2);
    console.add_css_class("console");
    content.append(&console);

    let busy = Rc::new(Cell::new(false));
    let fields: Vec<gtk::Widget> =
        vec![username.clone().upcast(), passcode.clone().upcast(), confirm.clone().upcast(), duress.clone().upcast()];
    let set_busy = {
        let (create, link, fields, busy) = (create.clone(), link.clone(), fields.clone(), Rc::clone(&busy));
        Rc::new(move |value: bool| {
            busy.set(value);
            create.set_sensitive(!value);
            link.set_sensitive(!value);
            create.set_label(&s(if value { "onboarding_creating" } else { "onboarding_create" }));
            for field in &fields {
                field.set_sensitive(!value);
            }
        })
    };
    let submit = {
        let shell = Rc::downgrade(shell);
        let (username, passcode, confirm, duress, console) =
            (username.clone(), passcode.clone(), confirm.clone(), duress.clone(), console.clone());
        let busy = Rc::clone(&busy);
        Rc::new(move |linking: bool| {
            if busy.get() {
                return;
            }
            let name = username.text().trim().to_owned();
            let pass = passcode.text().to_string();
            let again = confirm.text().to_string();
            let duress_code = duress.text().to_string();
            let length = pass.chars().count();
            if length > 0 && length < MIN_PASSCODE_LENGTH {
                toast(&sf("lock_too_short", &[&MIN_PASSCODE_LENGTH]));
                return;
            }
            if pass != again {
                toast(&s("lock_mismatch"));
                return;
            }
            if !duress_code.is_empty() && pass.is_empty() {
                toast(&s("duress_needs_passcode"));
                return;
            }
            if !duress_code.is_empty() && (duress_code.chars().count() < MIN_PASSCODE_LENGTH || duress_code == pass) {
                toast(&s("duress_invalid"));
                return;
            }
            set_busy(true);
            ui::clear(&console);
            let Some(shell) = shell.upgrade() else { return };
            let (passcode, confirm, duress, console, set_busy) =
                (passcode.clone(), confirm.clone(), duress.clone(), console.clone(), Rc::clone(&set_busy));
            glib::spawn_future_local(async move {
                let ok = create_account(&shell, &console, name, pass, duress_code, linking).await;
                for field in [&passcode, &confirm, &duress] {
                    field.set_text("");
                }
                if ok {
                    shell.after_unlock();
                } else {
                    toast(&s("onboarding_failed"));
                    set_busy(false);
                }
            });
        })
    };
    let go = Rc::clone(&submit);
    create.connect_clicked(move |_| go(false));
    let go = Rc::clone(&submit);
    link.connect_clicked(move |_| go(true));
    passcode.connect_entry_activated(glib::clone!(
        #[weak]
        confirm,
        move |_| {
            confirm.grab_focus();
        }
    ));
    let go = Rc::clone(&submit);
    confirm.connect_entry_activated(move |_| go(false));
    scrolling_clamp(&content, 480)
}

/// Sets the account up, one line of the console per step, each saying why if it failed.
async fn create_account(
    shell: &Rc<Shell>,
    console: &gtk::Box,
    name: String,
    pass: String,
    duress: String,
    linking: bool,
) -> bool {
    let shown_name = if name.is_empty() { s("default_username") } else { name };
    let passcode = (!pass.is_empty()).then_some(pass);
    let app = Arc::clone(&shell.app);
    let label = if passcode.is_none() { "step_setup_device" } else { "step_setup_passcode" };
    let account_name = shown_name.clone();
    let created = step(console, label, move || {
        if linking { app.create_linked(passcode.as_deref()) } else { app.create(&account_name, passcode.as_deref()) }
    })
    .await;
    if !created {
        return false;
    }
    if !duress.is_empty() {
        let app = Arc::clone(&shell.app);
        let decoy = shown_name;
        let stored = step(console, "step_duress", move || app.set_duress(Some((&duress, &decoy)))).await;
        if !stored {
            // An account the user believes has a duress passcode, but doesn't, is worse than
            // none: start again.
            let app = Arc::clone(&shell.app);
            let _ = gio::spawn_blocking(move || app.wipe()).await;
            return false;
        }
    }
    let ready = gtk::Label::new(Some(&s("step_ready")));
    ready.set_xalign(0.0);
    console.append(&ready);
    true
}

/// One step of setting up: a line, done off the UI thread, then marked done or failed.
async fn step(console: &gtk::Box, label: &str, work: impl FnOnce() -> Result<(), AppError> + Send + 'static) -> bool {
    let line = gtk::Label::new(Some(&format!("{} …", s(label))));
    line.set_xalign(0.0);
    line.set_wrap(true);
    console.append(&line);
    let outcome = gio::spawn_blocking(work).await;
    match outcome {
        Ok(Ok(())) => {
            line.set_label(&format!("{}  {}", s(label), s("console_ok")));
            true
        }
        Ok(Err(problem)) => {
            line.set_label(&format!("{}  {}: {}", s(label), s("console_failed"), problem.describe_with_detail()));
            false
        }
        Err(_) => {
            line.set_label(&format!("{}  {}", s(label), s("console_failed")));
            false
        }
    }
}

/// The lock screen. Failed attempts slow down as on the phone.
pub struct UnlockPage {
    widget: gtk::Widget,
    entry: gtk::PasswordEntry,
    button: gtk::Button,
    status: gtk::Label,
    ring_box: gtk::Box,
    busy: Cell<bool>,
    countdown: Cell<u64>,
}

impl UnlockPage {
    fn new(shell: &Rc<Shell>) -> Rc<Self> {
        let content = vbox(18);
        content.set_valign(gtk::Align::Center);
        content.append(&brand_header(&s("passcode_prompt")));
        let entry =
            gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(s("passcode_placeholder")).build();
        content.append(&entry);
        let button = gtk::Button::with_label(&s("desktop_unlock"));
        button.add_css_class("suggested-action");
        button.add_css_class("pill");
        button.set_halign(gtk::Align::Center);
        content.append(&button);
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        status.set_wrap(true);
        content.append(&status);
        let ring_box = vbox(8);
        ring_box.add_css_class("call-panel");
        let ring_text = wrapping_label(&s("desktop_call_locked"), &[]);
        ring_text.set_justify(gtk::Justification::Center);
        ring_text.set_xalign(0.5);
        ring_box.append(&ring_text);
        let decline = gtk::Button::with_label(&s("call_decline"));
        decline.add_css_class("destructive-action");
        decline.set_halign(gtk::Align::Center);
        let app = Arc::clone(&shell.app);
        decline.connect_clicked(move |_| app.decline_locked_call());
        ring_box.append(&decline);
        ring_box.set_visible(false);
        content.append(&ring_box);
        let widget = scrolling_clamp(&content, 360);
        let page =
            Rc::new(Self { widget, entry, button, status, ring_box, busy: Cell::new(false), countdown: Cell::new(0) });
        let weak_shell = Rc::downgrade(shell);
        let weak = Rc::downgrade(&page);
        let submit = move || {
            if let (Some(page), Some(shell)) = (weak.upgrade(), weak_shell.upgrade()) {
                page.submit(&shell);
            }
        };
        let go = submit.clone();
        page.entry.connect_activate(move |_| go());
        page.button.connect_clicked(move |_| submit());
        let entry = page.entry.clone();
        glib::timeout_add_local_once(Duration::from_millis(100), move || {
            entry.grab_focus();
        });
        page.start_throttle_countdown(shell);
        page
    }

    /// A call is ringing behind the lock: say so, and offer to decline. Unlocking answers it.
    pub fn set_ringing(&self, ringing: bool) {
        self.ring_box.set_visible(ringing);
    }

    fn submit(self: &Rc<Self>, shell: &Rc<Shell>) {
        if self.busy.get() || !self.button.is_sensitive() {
            return;
        }
        let text = self.entry.text().to_string();
        // Unlocking while it rings is answering: the call is picked up once it can be read.
        if shell.locked_ringing.get() {
            shell.answer_after_unlock.set(true);
        }
        if text.chars().count() < MIN_UNLOCK_LENGTH {
            self.status.set_label(&s("passcode_too_short"));
            return;
        }
        self.busy.set(true);
        self.button.set_sensitive(false);
        self.entry.set_sensitive(false);
        self.status.set_label(&s("step_unlock"));
        self.entry.set_text("");
        let app = Arc::clone(&shell.app);
        let page = Rc::downgrade(self);
        let weak_shell = Rc::downgrade(shell);
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || app.unlock(Some(&text))).await;
            let (Some(page), Some(shell)) = (page.upgrade(), weak_shell.upgrade()) else { return };
            match outcome {
                Ok(Ok(())) if shell.app.stage() == Stage::New => shell.show_onboarding(),
                Ok(Ok(())) => shell.after_unlock(),
                Ok(Err(AppError::WrongPasscode)) => {
                    page.status.set_label(&s("console_incorrect"));
                    page.reset();
                    page.start_throttle_countdown(&shell);
                }
                Ok(Err(AppError::Wait(_))) => {
                    page.reset();
                    page.start_throttle_countdown(&shell);
                }
                Ok(Err(problem)) => {
                    page.status.set_label(&problem.describe());
                    page.reset();
                }
                Err(_) => {
                    page.status.set_label(&s("console_failed"));
                    page.reset();
                }
            }
        });
    }

    fn reset(&self) {
        self.busy.set(false);
        self.button.set_sensitive(true);
        self.entry.set_sensitive(true);
        self.entry.grab_focus();
    }

    fn start_throttle_countdown(self: &Rc<Self>, shell: &Rc<Shell>) {
        let generation = self.countdown.get().wrapping_add(1);
        self.countdown.set(generation);
        let page = Rc::downgrade(self);
        let app = Arc::clone(&shell.app);
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(page) = page.upgrade() else { return glib::ControlFlow::Break };
            if page.countdown.get() != generation {
                return glib::ControlFlow::Break;
            }
            let remaining = app.passcode_wait();
            if remaining == 0 {
                if !page.busy.get() {
                    page.button.set_sensitive(true);
                    page.entry.set_sensitive(true);
                }
                return glib::ControlFlow::Break;
            }
            page.button.set_sensitive(false);
            page.status.set_label(&sf("passcode_throttled", &[&wait_text(remaining)]));
            glib::ControlFlow::Continue
        });
    }
}

/// A wait in seconds, or in minutes once it's a minute or more.
fn wait_text(seconds: u64) -> String {
    if seconds < 60 { sf("duration_seconds", &[&seconds]) } else { sf("duration_minutes", &[&seconds.div_ceil(60)]) }
}

/// Joining the phone's account: a QR code for the phone to scan in Settings › Linked devices.
/// The code needs this computer's onion address reachable, so it appears once Tor is up.
fn link_page(shell: &Rc<Shell>) -> gtk::Widget {
    let content = vbox(18);
    content.append(&brand_header(&s("link_title")));
    content.append(&wrapping_label(&s("link_instructions"), &[]));
    let qr_slot = hbox(0);
    qr_slot.set_halign(gtk::Align::Center);
    qr_slot.add_css_class("qr-frame");
    qr_slot.set_visible(false);
    content.append(&qr_slot);
    let status = wrapping_label(&s("link_waiting_network"), &["dim-label"]);
    content.append(&status);
    let later = gtk::Button::with_label(&s("desktop_link_later"));
    later.add_css_class("pill");
    later.set_halign(gtk::Align::Center);
    content.append(&later);
    let widget = scrolling_clamp(&content, 480);

    let done = Rc::new(Cell::new(false));
    let weak = Rc::downgrade(shell);
    let finished = Rc::clone(&done);
    later.connect_clicked(move |_| {
        let Some(shell) = weak.upgrade() else { return };
        let Some(engine) = shell.app.engine() else { return };
        finished.set(true);
        // Backing out means using this computer on its own: it becomes an account of its own.
        let name = s("default_username");
        let weak = Rc::downgrade(&shell);
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || engine.stop_waiting(&name)).await;
            let Some(shell) = weak.upgrade() else { return };
            if let Ok(Err(problem)) = outcome {
                toast(&problem.describe());
            }
            shell.after_unlock();
        });
    });
    let weak = Rc::downgrade(shell);
    let shown = Cell::new(false);
    glib::timeout_add_local(Duration::from_secs(1), move || {
        let Some(shell) = weak.upgrade() else { return glib::ControlFlow::Break };
        if done.get() {
            return glib::ControlFlow::Break;
        }
        let Some(engine) = shell.app.engine() else { return glib::ControlFlow::Break };
        if engine.standing() != Standing::Waiting {
            toast(&s("link_done"));
            shell.after_unlock();
            return glib::ControlFlow::Break;
        }
        if !shown.get()
            && shell.app.tor_progress().is_some_and(|p| p.ready)
            && let Ok(Some(code)) = engine.link_code()
            && let Some(qr) = crate::qr_view::qr_widget(&code.to_string(), 300)
        {
            qr_slot.append(&qr);
            qr_slot.set_visible(true);
            status.set_label(&s("link_waiting_scan"));
            shown.set(true);
        }
        glib::ControlFlow::Continue
    });
    widget
}
