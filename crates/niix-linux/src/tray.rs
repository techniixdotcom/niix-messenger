use crate::res::s;
use gtk::{gdk_pixbuf, gio, glib};
use ksni::TrayMethods;

const ICON_SVG: &[u8] = include_bytes!("../../../packaging/flatpak/app.niix.NiiX.svg");
const ICON_SIZES: [i32; 4] = [22, 32, 48, 64];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Ready,
    Gone,
    Toggle,
    Show,
    Lock,
    Quit,
}

struct NiixTray {
    events: async_channel::Sender<TrayEvent>,
    icons: Vec<ksni::Icon>,
    lockable: bool,
}

// ---- NiixTray ----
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
        true
    }
}

pub struct Tray {
    runtime: tokio::runtime::Handle,
    handle: std::sync::Arc<std::sync::Mutex<Option<ksni::Handle<NiixTray>>>>,
}

// ---- Tray ----
impl Tray {
    pub fn start(runtime: &tokio::runtime::Handle, events: async_channel::Sender<TrayEvent>) -> Self {
        let icons = icons();
        let handle = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = std::sync::Arc::clone(&handle);
        runtime.spawn(async move {
            let ready = events.clone();
            let tray = NiixTray { events, icons, lockable: false };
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
