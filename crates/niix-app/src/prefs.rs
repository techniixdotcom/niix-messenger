//! How the app looks and behaves on this device: the theme, the language, whether closing the
//! window keeps NiiX running in the tray, and whether it stays connected while locked.
//!
//! These are kept in a small plain file beside the vault, not in the encrypted database,
//! because the lock screen needs them before anything is unlocked. Nothing in it is private.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The file the preferences are kept in, in the data directory.
pub const PREFS_FILE: &str = "prefs";
/// The most of the file that is read. It is a few dozen bytes.
const MAX_PREFS_BYTES: u64 = 4096;

/// The six looks. The first four are dark, each with its own colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Black, with NiiX's pink.
    #[default]
    Pink,
    /// Black, with green.
    Green,
    /// Black, with orange.
    Orange,
    /// Black, with royal blue.
    RoyalBlue,
    /// White, with pink.
    Light,
    /// Dark grey rather than black, with pink.
    Dark,
}

impl Theme {
    /// Every theme, in the order they are offered.
    pub const ALL: [Self; 6] = [Self::Pink, Self::Green, Self::Orange, Self::RoyalBlue, Self::Light, Self::Dark];

    /// The name it is stored under. Never changes.
    pub fn key(self) -> &'static str {
        match self {
            Self::Pink => "pink",
            Self::Green => "green",
            Self::Orange => "orange",
            Self::RoyalBlue => "royal-blue",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The theme stored as `key`.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }

    /// Its colours.
    pub fn palette(self) -> Palette {
        const BLACK: Palette = Palette {
            dark: true,
            accent: 0xE0005E,
            on_accent: 0xFFFFFF,
            accent_text: 0xFF4D94,
            background: 0x000000,
            surface: 0x0B0B10,
            card: 0x121218,
            raised: 0x1A1A22,
            text: 0xF2F2F5,
            muted: 0xA0A0AE,
            danger: 0xFF453A,
        };
        match self {
            Self::Pink => BLACK,
            Self::Green => Palette { accent: 0x00875A, accent_text: 0x3DDC97, ..BLACK },
            Self::Orange => Palette { accent: 0xC24E00, accent_text: 0xFF9F45, ..BLACK },
            Self::RoyalBlue => Palette { accent: 0x2E5BE0, accent_text: 0x7FA2FF, ..BLACK },
            Self::Light => Palette {
                dark: false,
                accent: 0xC8005A,
                on_accent: 0xFFFFFF,
                accent_text: 0xB80052,
                background: 0xFFFFFF,
                surface: 0xF4F4F7,
                card: 0xEEEEF2,
                raised: 0xFFFFFF,
                text: 0x16161A,
                muted: 0x5C5C68,
                danger: 0xD70015,
            },
            Self::Dark => Palette {
                accent_text: 0xFF6BA6,
                background: 0x1C1C1F,
                surface: 0x232327,
                card: 0x2A2A2F,
                raised: 0x323238,
                muted: 0xAEAEB8,
                ..BLACK
            },
        }
    }
}

/// A theme's colours, each as `0xRRGGBB`. Both apps draw from these, so they look the same.
///
/// Every text colour reads at a contrast of at least 4.5 to 1 against the colours it is drawn
/// on (the accessibility guidelines' level for body text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Light text on dark backgrounds, or the reverse.
    pub dark: bool,
    /// Buttons, badges, the selection: filled with this.
    pub accent: u32,
    /// Text and icons on [`Palette::accent`].
    pub on_accent: u32,
    /// The accent as text on the background: links, names in groups.
    pub accent_text: u32,
    /// Behind everything.
    pub background: u32,
    /// Header bars and the side panel.
    pub surface: u32,
    /// Message bubbles, the box messages are typed in, cards.
    pub card: u32,
    /// Menus and popups, above the rest.
    pub raised: u32,
    /// Text.
    pub text: u32,
    /// Quieter text: times, previews.
    pub muted: u32,
    /// Warnings and destructive buttons.
    pub danger: u32,
}

/// The preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// The look.
    pub theme: Theme,
    /// On a desktop: closing the window leaves NiiX running in the tray, reachable and
    /// notifying, rather than quitting. Only used where there is a tray.
    pub close_to_tray: bool,
    /// The language chosen in the settings, one of [`crate::i18n::LANGUAGES`]; `None` follows
    /// the system's.
    pub language: Option<&'static str>,
    /// While locked, stay off the network: nothing arrives until the app is unlocked, and
    /// nothing that could receive is kept on the device outside the encrypted database.
    pub disconnect_when_locked: bool,
    /// While locked, calls from contacts allowed to call still ring.
    pub ring_when_locked: bool,
    /// With a passcode, lock by itself: on a phone a minute after leaving the app; on a desktop
    /// when the window is closed to the tray, or after five minutes without use.
    pub auto_lock: bool,
    /// Erase everything if NiiX hasn't been open for this many hours; 0 for never.
    pub wipe_after_hours: u32,
    /// The wipe button erases at once, without asking first.
    pub wipe_without_asking: bool,
    /// Pictures in chats are blurred until tapped or clicked.
    pub blur_previews: bool,
    /// On a phone, screenshots and screen recordings of NiiX are blocked. Allowed by default.
    pub block_screenshots: bool,
    /// On a desktop, NiiX starts at login, hidden in the tray.
    pub start_at_login: bool,
    /// Updates are looked for and fetched over Tor; off, over an ordinary connection.
    pub update_over_tor: bool,
    /// Pre-releases are offered as updates too.
    pub prereleases: bool,
    /// On a phone, NiiX's own keyboard is used instead of the phone's.
    pub own_keyboard: bool,
}

/// The choices offered for "wipe if not used", in hours.
pub const WIPE_AFTER_CHOICES: [u32; 5] = [3, 12, 24, 72, 168];

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            close_to_tray: true,
            language: None,
            disconnect_when_locked: false,
            ring_when_locked: true,
            auto_lock: true,
            wipe_after_hours: 0,
            wipe_without_asking: false,
            blur_previews: true,
            block_screenshots: false,
            start_at_login: false,
            update_over_tor: true,
            prereleases: false,
            own_keyboard: true,
        }
    }
}

impl Prefs {
    /// Reads them from `dir`. Anything missing, unknown or unreadable is the default: a damaged
    /// file must never keep the app from starting.
    pub fn load(dir: &Path) -> Self {
        let mut prefs = Self::default();
        let Ok(text) = read_small(&dir.join(PREFS_FILE)) else { return prefs };
        for line in text.lines() {
            match line.split_once('=') {
                Some(("theme", value)) => {
                    if let Some(theme) = Theme::from_key(value.trim()) {
                        prefs.theme = theme;
                    }
                }
                Some(("language", value)) => {
                    prefs.language = crate::i18n::LANGUAGES.iter().map(|(code, _)| *code).find(|c| *c == value.trim());
                }
                Some(("close-to-tray", value)) => match value.trim() {
                    "1" => prefs.close_to_tray = true,
                    "0" => prefs.close_to_tray = false,
                    _ => {}
                },
                Some(("wipe-after-hours", value)) => {
                    prefs.wipe_after_hours =
                        value.trim().parse().ok().filter(|h| WIPE_AFTER_CHOICES.contains(h)).unwrap_or(0);
                }
                Some(("wipe-without-asking", value)) => prefs.wipe_without_asking = value.trim() == "1",
                Some(("blur-previews", value)) => prefs.blur_previews = value.trim() != "0",
                Some(("block-screenshots", value)) => prefs.block_screenshots = value.trim() != "0",
                Some(("start-at-login", value)) => prefs.start_at_login = value.trim() == "1",
                Some(("update-over-tor", value)) => prefs.update_over_tor = value.trim() != "0",
                Some(("prereleases", value)) => prefs.prereleases = value.trim() == "1",
                Some(("own-keyboard", value)) => prefs.own_keyboard = value.trim() != "0",
                Some(("auto-lock", value)) => match value.trim() {
                    "1" => prefs.auto_lock = true,
                    "0" => prefs.auto_lock = false,
                    _ => {}
                },
                Some(("ring-when-locked", value)) => match value.trim() {
                    "1" => prefs.ring_when_locked = true,
                    "0" => prefs.ring_when_locked = false,
                    _ => {}
                },
                Some(("disconnect-when-locked", value)) => match value.trim() {
                    "1" => prefs.disconnect_when_locked = true,
                    "0" => prefs.disconnect_when_locked = false,
                    _ => {}
                },
                _ => {}
            }
        }
        prefs
    }

    /// Writes them to `dir`, replacing the old file in one step, so a crash half-way leaves the
    /// old preferences rather than none.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let mut text = format!(
            "theme={}\nclose-to-tray={}\ndisconnect-when-locked={}\nring-when-locked={}\nauto-lock={}\n\
             wipe-after-hours={}\nwipe-without-asking={}\nblur-previews={}\nblock-screenshots={}\n\
             start-at-login={}\nupdate-over-tor={}\nprereleases={}\nown-keyboard={}\n",
            self.theme.key(),
            u8::from(self.close_to_tray),
            u8::from(self.disconnect_when_locked),
            u8::from(self.ring_when_locked),
            u8::from(self.auto_lock),
            self.wipe_after_hours,
            u8::from(self.wipe_without_asking),
            u8::from(self.blur_previews),
            u8::from(self.block_screenshots),
            u8::from(self.start_at_login),
            u8::from(self.update_over_tor),
            u8::from(self.prereleases),
            u8::from(self.own_keyboard)
        );
        if let Some(language) = self.language {
            text.push_str(&format!("language={language}\n"));
        }
        let target = dir.join(PREFS_FILE);
        let temporary: PathBuf = dir.join(format!("{PREFS_FILE}.new"));
        {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&temporary, &target)
    }
}

fn read_small(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)?.take(MAX_PREFS_BYTES).read_to_string(&mut text)?;
    Ok(text)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    fn luminance(colour: u32) -> f64 {
        let channel = |shift: u32| {
            let c = f64::from((colour >> shift) & 0xFF) / 255.0;
            if c <= 0.039_28 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn every_theme_reads_well() {
        for theme in Theme::ALL {
            let p = theme.palette();
            for (what, fg, bg) in [
                ("text on background", p.text, p.background),
                ("text on card", p.text, p.card),
                ("text on raised", p.text, p.raised),
                ("muted on background", p.muted, p.background),
                ("muted on card", p.muted, p.card),
                ("accent text on background", p.accent_text, p.background),
                ("accent text on card", p.accent_text, p.card),
                ("on accent", p.on_accent, p.accent),
            ] {
                let c = contrast(fg, bg);
                assert!(c >= 4.5, "{theme:?}: {what} is only {c:.2}:1");
            }
            assert_eq!(p.dark, luminance(p.background) < 0.2, "{theme:?}");
        }
    }

    #[test]
    fn keys_round_trip_and_are_distinct() {
        for theme in Theme::ALL {
            assert_eq!(Theme::from_key(theme.key()), Some(theme));
        }
        let mut keys: Vec<_> = Theme::ALL.iter().map(|t| t.key()).collect();
        keys.dedup();
        assert_eq!(keys.len(), Theme::ALL.len());
        assert_eq!(Theme::from_key("purple"), None);
    }

    #[test]
    fn prefs_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Prefs::load(dir.path()), Prefs::default());
        let prefs = Prefs {
            theme: Theme::RoyalBlue,
            close_to_tray: false,
            language: Some("fa"),
            disconnect_when_locked: true,
            ring_when_locked: false,
            auto_lock: false,
            wipe_after_hours: 72,
            wipe_without_asking: true,
            blur_previews: false,
            block_screenshots: true,
            start_at_login: true,
            update_over_tor: false,
            prereleases: true,
            own_keyboard: false,
        };
        prefs.save(dir.path()).unwrap();
        assert_eq!(Prefs::load(dir.path()), prefs);
        assert!(!dir.path().join("prefs.new").exists());
    }

    #[test]
    fn a_damaged_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PREFS_FILE), b"theme=purple\nclose-to-tray=maybe\n\xff\xfe").unwrap();
        assert_eq!(Prefs::load(dir.path()), Prefs::default());
        std::fs::write(dir.path().join(PREFS_FILE), "nonsense\ntheme=light\nlanguage=xx\n").unwrap();
        assert_eq!(Prefs::load(dir.path()).theme, Theme::Light);
        assert_eq!(Prefs::load(dir.path()).language, None);
    }
}
