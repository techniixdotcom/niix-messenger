//! The app's themes, the same six as on the phone and with the same colours, and its typeface,
//! JetBrains Mono. The choice is kept in a file of its own, outside the encrypted database,
//! because the lock screen needs it before anything is unlocked, and it survives a wipe: a duress
//! wipe that turned the app pink again would show that something had happened.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use gtk::gdk;

use crate::res::s;

/// One of the six themes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NiixTheme {
    /// How it is saved.
    pub key: &'static str,
    /// Its name's text.
    pub label: &'static str,
    /// True for the one light theme.
    pub is_light: bool,
    bg: &'static str,
    surface: &'static str,
    surface_variant: &'static str,
    raised: &'static str,
    on_surface: &'static str,
    muted: &'static str,
    faint: &'static str,
    /// Its colour.
    pub primary: &'static str,
    on_primary: &'static str,
    accent_light: &'static str,
    tint: f64,
    edge: f64,
    danger: &'static str,
}

/// The themes, in the order the settings show them.
pub const THEMES: [NiixTheme; 6] = [
    PINK,
    theme("green", "theme_green", false, "#00F782", "#000000", "#5CFFAE", 0.16, 0.35),
    theme("orange", "theme_orange", false, "#FF8A00", "#000000", "#FFAD4D", 0.16, 0.35),
    theme("royal_blue", "theme_royal_blue", false, "#4169E1", "#FFFFFF", "#7B97EE", 0.20, 0.50),
    NiixTheme {
        key: "light",
        label: "theme_light",
        is_light: true,
        bg: "#FFFFFF",
        surface: "#F4F4F6",
        surface_variant: "#FAFAFB",
        raised: "#E9E9EE",
        on_surface: "#0B0B10",
        muted: "#55555F",
        faint: "#6B6B75",
        primary: "#000000",
        on_primary: "#FFFFFF",
        accent_light: "#33333B",
        tint: 0.08,
        edge: 0.25,
        danger: "#D70015",
    },
    theme("dark", "theme_dark", false, "#FFFFFF", "#000000", "#D6D6DE", 0.14, 0.35),
];

/// The theme NiiX starts with.
const PINK: NiixTheme = theme("pink", "theme_pink", false, "#FF0A6C", "#FFFFFF", "#FF4D94", 0.16, 0.35);

/// A dark theme in one colour.
#[allow(clippy::too_many_arguments)]
const fn theme(
    key: &'static str,
    label: &'static str,
    is_light: bool,
    primary: &'static str,
    on_primary: &'static str,
    accent_light: &'static str,
    tint: f64,
    edge: f64,
) -> NiixTheme {
    NiixTheme {
        key,
        label,
        is_light,
        bg: "#000000",
        surface: "#121218",
        surface_variant: "#0B0B10",
        raised: "#1A1A22",
        on_surface: "#F2F2F5",
        muted: "#A0A0AE",
        faint: "#7A7A88",
        primary,
        on_primary,
        accent_light,
        tint,
        edge,
        danger: "#FF453A",
    }
}

impl NiixTheme {
    /// The CSS class of this theme's swatch in Settings.
    pub fn swatch_class(&self) -> String {
        format!("theme-swatch-{}", self.key.replace('_', "-"))
    }

    /// What it is called.
    pub fn name(&self) -> String {
        s(self.label)
    }
}

const THEME_FILE: &str = "theme";

thread_local! {
    static CURRENT: Cell<NiixTheme> = const { Cell::new(PINK) };
    static FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static PROVIDERS: RefCell<Vec<gtk::CssProvider>> = const { RefCell::new(Vec::new()) };
}

/// The theme in use.
pub fn current() -> NiixTheme {
    CURRENT.with(Cell::get)
}

fn css(t: &NiixTheme) -> String {
    let NiixTheme {
        bg,
        surface,
        surface_variant,
        raised,
        on_surface,
        muted,
        faint,
        primary,
        on_primary,
        accent_light,
        tint,
        edge,
        danger,
        ..
    } = *t;
    let half = tint / 2.0;
    let mut sheet = format!(
        "@define-color accent_color {accent_light};
@define-color accent_bg_color {primary};
@define-color accent_fg_color {on_primary};
@define-color window_bg_color {bg};
@define-color window_fg_color {on_surface};
@define-color view_bg_color {bg};
@define-color view_fg_color {on_surface};
@define-color headerbar_bg_color {surface_variant};
@define-color headerbar_fg_color {on_surface};
@define-color sidebar_bg_color {surface_variant};
@define-color sidebar_fg_color {on_surface};
@define-color card_bg_color {surface};
@define-color card_fg_color {on_surface};
@define-color dialog_bg_color {surface};
@define-color dialog_fg_color {on_surface};
@define-color popover_bg_color {raised};
@define-color popover_fg_color {on_surface};
@define-color destructive_color {danger};
window, label, entry, textview, button, row {{ font-family: \"JetBrains Mono\", monospace; }}
.niix-brand {{ font-weight: 800; font-size: 28pt; color: {primary}; }}
.niix-subtitle {{ color: {muted}; }}
.bubble {{ border-radius: 14px; padding: 8px 12px; }}
.bubble.incoming {{ background-color: {surface}; }}
.bubble.outgoing {{ background-color: alpha({primary}, {tint}); }}
.bubble.system {{ background-color: transparent; color: {muted}; }}
.bubble-meta {{ font-size: 8pt; color: {faint}; }}
.bubble-sender {{ font-size: 9pt; font-weight: 700; color: {accent_light}; }}
.bubble-quote {{ border-left: 3px solid {primary}; padding-left: 8px; color: {muted}; font-size: 9pt; }}
.hidden-message {{ color: {faint}; font-style: italic; }}
.composer {{ padding: 6px; }}
.composer textview {{ background: transparent; }}
.composer-frame {{ border-radius: 18px; background-color: {surface}; padding: 6px 10px; border: 1px solid alpha({primary}, {edge}); }}
.qr-frame {{ background-color: #FFFFFF; border-radius: 12px; padding: 12px; }}
.console {{ font-size: 9pt; color: {muted}; }}
.danger {{ color: {danger}; }}
.call-panel {{ background-color: alpha({primary}, {tint}); padding: 12px; }}
.request-row {{ background-color: alpha({primary}, {half}); }}
.unread {{ background-color: {primary}; color: {on_primary}; border-radius: 9px; padding: 0 6px; font-size: 8pt; font-weight: 700; min-width: 10px; }}
.theme-swatch {{ min-width: 22px; min-height: 22px; border-radius: 50%; border-width: 3px; border-style: solid; }}
"
    );
    for other in THEMES {
        sheet.push_str(&format!(
            ".{} {{ background-color: {}; border-color: {}; }}\n",
            other.swatch_class(),
            other.bg,
            other.primary
        ));
    }
    sheet
}

/// libadwaita 1.6 and later read colours from CSS variables, which GTK before 4.16 can't parse.
fn variables(t: &NiixTheme) -> String {
    let NiixTheme {
        bg, surface, surface_variant, raised, on_surface, primary, on_primary, accent_light, danger, ..
    } = *t;
    format!(
        ":root {{
    --accent-color: {accent_light};
    --accent-bg-color: {primary};
    --accent-fg-color: {on_primary};
    --window-bg-color: {bg};
    --window-fg-color: {on_surface};
    --view-bg-color: {bg};
    --view-fg-color: {on_surface};
    --headerbar-bg-color: {surface_variant};
    --headerbar-fg-color: {on_surface};
    --sidebar-bg-color: {surface_variant};
    --sidebar-fg-color: {on_surface};
    --card-bg-color: {surface};
    --card-fg-color: {on_surface};
    --dialog-bg-color: {surface};
    --dialog-fg-color: {on_surface};
    --popover-bg-color: {raised};
    --popover-fg-color: {on_surface};
    --destructive-color: {danger};
}}
"
    )
}

/// Once, when GTK has started: the saved theme and the icon.
pub fn apply(data_dir: &Path) {
    let file = data_dir.join(THEME_FILE);
    let saved = std::fs::read_to_string(&file).ok().map(|t| t.trim().to_owned());
    let chosen = saved.and_then(|key| THEMES.iter().find(|t| t.key == key).copied()).unwrap_or(PINK);
    CURRENT.with(|c| c.set(chosen));
    FILE.with(|f| *f.borrow_mut() = Some(file));
    gtk::Window::set_default_icon_name(crate::APP_ID);
    restyle();
}

/// Saves `theme` and restyles everything that's open, at once.
pub fn select(theme: NiixTheme) {
    if theme == current() {
        return;
    }
    CURRENT.with(|c| c.set(theme));
    FILE.with(|f| {
        if let Some(path) = f.borrow().as_ref() {
            let _ = niix_app::write_private(path, theme.key.as_bytes());
        }
    });
    restyle();
}

fn restyle() {
    let theme = current();
    adw::StyleManager::default().set_color_scheme(if theme.is_light {
        adw::ColorScheme::ForceLight
    } else {
        adw::ColorScheme::ForceDark
    });
    let Some(display) = gdk::Display::default() else { return };
    let modern = gtk::major_version() > 4 || gtk::minor_version() >= 16;
    let sheets = if modern { vec![variables(&theme), css(&theme)] } else { vec![css(&theme)] };
    let fresh: Vec<gtk::CssProvider> = sheets
        .iter()
        .map(|sheet| {
            let provider = gtk::CssProvider::new();
            provider.load_from_string(sheet);
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
            provider
        })
        .collect();
    // The new sheets go on before the old come off, so nothing is drawn unstyled in between.
    PROVIDERS.with(|p| {
        let mut providers = p.borrow_mut();
        for old in providers.drain(..) {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        providers.extend(fresh);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_makes_well_formed_css() {
        for theme in THEMES {
            for text in [css(&theme), variables(&theme)] {
                assert_eq!(text.matches('{').count(), text.matches('}').count(), "{}", theme.key);
            }
        }
        assert_eq!(THEMES.get(3).map(NiixTheme::swatch_class).as_deref(), Some("theme-swatch-royal-blue"));
    }
}
