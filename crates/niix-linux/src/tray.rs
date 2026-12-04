//! The tray icon, for desktops that have a tray (StatusNotifierItem: KDE, most others, and
//! GNOME with the AppIndicator extension).
//!
//! With it, closing the window can leave NiiX running: still reachable, still notifying. Where
//! there is no tray, closing quits as before, so NiiX is never left running with no way back to
//! it.

use crate::res::s;
use gtk::{gdk_pixbuf, gio, glib};
use ksni::TrayMethods;

/// The app's icon, drawn into the tray when the desktop can't find it by name (a build run
/// from the source tree rather than installed).
const ICON_SVG: &[u8] = include_bytes!("../../../packaging/flatpak/app.niix.NiiX.svg");
/// The sizes the icon is drawn at; the tray picks the closest.
const ICON_SIZES: [i32; 4] = [22, 32, 48, 64];

/// What the tray tells the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// The tray is showing: closing the window can leave NiiX in it.
    Ready,
    /// The tray went away (the desktop's tray stopped): the window must not stay hidden.
    Gone,
    /// The icon was clicked: show the window, or hide it if it is showing.
    Toggle,
    /// "Open NiiX" in its menu.
    Show,
    /// "Lock" in its menu.
    Lock,
    /// "Quit" in its menu.
    Quit,
}

struct NiixTray {
    events: async_channel::Sender<TrayEvent>,
    icons: Vec<ksni::Icon>,
    lockable: bool,
}

impl NiixTray {
    fn tell(&self, event: TrayEvent) {
        let _ = self.events.force_send(event);
    }
}

impl ksni::Tray for NiixTray {
    fn id(&self) -> String {
        crate::APP_ID.to_owned()
    }

    fn title(&self) -> String {
        s("app_name")
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Communications
    }

    fn icon_name(&self) -> String {
        crate::APP_ID.to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: s("app_name"), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.tell(TrayEvent::Toggle);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let mut items: Vec<ksni::MenuItem<Self>> = vec![
            ksni::menu::StandardItem {
                label: s("desktop_open"),
                activate: Box::new(|tray: &mut Self| tray.tell(TrayEvent::Show)),
                ..Default::default()
            }
            .into(),
        ];
        // Only while there is something to lock: a passcode, and NiiX open.
        if self.lockable {
            items.push(
                ksni::menu::StandardItem {
                    label: s("desktop_lock_now"),
                    activate: Box::new(|tray: &mut Self| tray.tell(TrayEvent::Lock)),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(ksni::MenuItem::Separator);
        items.push(
            ksni::menu::StandardItem {
                label: s("desktop_quit"),
                activate: Box::new(|tray: &mut Self| tray.tell(TrayEvent::Quit)),
                ..Default::default()
            }
            .into(),
        );
        items
    }

    fn watcher_online(&self) {
        self.tell(TrayEvent::Ready);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.tell(TrayEvent::Gone);
        // Keep the service, so the icon comes back if the desktop's tray does.
        true
    }
}

/// The running tray icon.
pub struct Tray {
    runtime: tokio::runtime::Handle,
    handle: std::sync::Arc<std::sync::Mutex<Option<ksni::Handle<NiixTray>>>>,
}

impl Tray {
    /// Puts the icon in the tray, if the desktop has one. Events arrive on `events`, starting
    /// with [`TrayEvent::Ready`] once it shows; with no tray, nothing arrives.
    pub fn start(runtime: &tokio::runtime::Handle, events: async_channel::Sender<TrayEvent>) -> Self {
        let icons = icons();
        let handle = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = std::sync::Arc::clone(&handle);
        runtime.spawn(async move {
            let ready = events.clone();
            let tray = NiixTray { events, icons, lockable: false };
            // Inside the Flatpak sandbox the app may not own the name the specification asks
            // for; trays accept the item without it.
            match tray.disable_dbus_name(crate::updates::in_flatpak()).spawn().await {
                Ok(spawned) => {
                    *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(spawned);
                    let _ = ready.send(TrayEvent::Ready).await;
                }
                Err(problem) => glib::g_info!("niix", "no tray: {problem}"),
            }
        });
        Self { runtime: runtime.clone(), handle }
    }

    /// Offers "Lock now" in the menu, or stops offering it.
    pub fn set_lockable(&self, lockable: bool) {
        let handle = self.handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(handle) = handle {
            self.runtime.spawn(async move {
                handle.update(|tray| tray.lockable = lockable).await;
            });
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let handle = self.handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(handle) = handle {
            self.runtime.spawn(async move { handle.shutdown().await });
        }
    }
}

/// The icon at each size, as the tray wants it: ARGB, big-endian. Empty if it can't be drawn
/// (no SVG support), in which case the tray goes by the icon's name alone.
fn icons() -> Vec<ksni::Icon> {
    let bytes = glib::Bytes::from_static(ICON_SVG);
    ICON_SIZES
        .iter()
        .filter_map(|&size| {
            let stream = gio::MemoryInputStream::from_bytes(&bytes);
            let pixbuf =
                gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, size, size, true, gio::Cancellable::NONE).ok()?;
            argb(&pixbuf)
        })
        .collect()
}

fn argb(pixbuf: &gdk_pixbuf::Pixbuf) -> Option<ksni::Icon> {
    let width = usize::try_from(pixbuf.width()).ok()?;
    let height = usize::try_from(pixbuf.height()).ok()?;
    let stride = usize::try_from(pixbuf.rowstride()).ok()?;
    let channels = usize::try_from(pixbuf.n_channels()).ok()?;
    if pixbuf.bits_per_sample() != 8 || !(channels == 3 || channels == 4) {
        return None;
    }
    let pixels = pixbuf.read_pixel_bytes();
    let mut data = Vec::with_capacity(width.checked_mul(height)?.checked_mul(4)?);
    for y in 0..height {
        let row = y.checked_mul(stride)?;
        for x in 0..width {
            let at = row.checked_add(x.checked_mul(channels)?)?;
            let pixel = pixels.get(at..at.checked_add(channels)?)?;
            let alpha = if channels == 4 { *pixel.get(3)? } else { 0xFF };
            data.extend_from_slice(&[alpha, *pixel.first()?, *pixel.get(1)?, *pixel.get(2)?]);
        }
    }
    Some(ksni::Icon { width: pixbuf.width(), height: pixbuf.height(), data })
}
