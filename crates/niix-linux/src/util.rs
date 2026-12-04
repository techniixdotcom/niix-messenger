//! Small helpers shared by the windows.

use std::path::PathBuf;

use gtk::glib;
use niix_app::i18n::{tr, trf, trn};

/// Where NiiX keeps its data: `$NIIX_DATA_DIR` if set (for testing), otherwise the user data
/// directory, which inside a Flatpak is the app's own.
pub fn data_dir() -> PathBuf {
    std::env::var_os("NIIX_DATA_DIR").map_or_else(|| glib::user_data_dir().join("niix"), PathBuf::from)
}

/// A time of day for today's messages, a date for older ones, in the user's locale.
pub fn friendly_time(millis: i64) -> String {
    if millis <= 0 {
        return String::new();
    }
    let Ok(then) = glib::DateTime::from_unix_local(millis.div_euclid(1000)) else {
        return String::new();
    };
    let today = glib::DateTime::now_local().ok();
    let same_day = today.is_some_and(|now| now.year() == then.year() && now.day_of_year() == then.day_of_year());
    then.format(if same_day { "%H:%M" } else { "%e %b" }).map(|s| s.trim().to_owned()).unwrap_or_default()
}

/// A file size as people say it.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1000 {
        return trn("{count} byte", "{count} bytes", bytes, &[]);
    }
    // Precision doesn't matter for a size shown to one decimal.
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0usize;
    while value >= 1000.0 && unit < UNITS.len().saturating_sub(1) {
        value /= 1000.0;
        unit = unit.saturating_add(1);
    }
    let name = UNITS.get(unit).copied().unwrap_or("GB");
    format!("{value:.1} {name}")
}

/// A round picture of someone: their profile picture, or their initials.
pub fn avatar(size: i32, name: &str, picture: Option<&[u8]>) -> adw::Avatar {
    let avatar = adw::Avatar::new(size, Some(name), true);
    if let Some(texture) = picture.and_then(|p| gtk::gdk::Texture::from_bytes(&glib::Bytes::from(p)).ok()) {
        avatar.set_custom_image(Some(&texture));
    }
    avatar
}

/// A time with seconds, for diagnostics: "14:03:22".
pub fn clock_time(millis: i64) -> String {
    glib::DateTime::from_unix_local(millis.div_euclid(1000))
        .ok()
        .and_then(|t| t.format("%H:%M:%S").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// A line about a change to a group, as the chat shows it. `by` is who made the change, or
/// `None` for this device.
pub fn notice_text(notice: &niix_app::core::store::Notice, by: Option<&str>) -> String {
    use niix_app::core::store::NoticeKind;
    let text = notice.text.as_str();
    // Sentences differ in many languages when "you" did it, so each has its own.
    match (notice.kind, by) {
        (NoticeKind::Created, None) => trf("You made the group “{group}”", &[("group", text)]),
        (NoticeKind::Created, Some(who)) => trf("{name} made the group “{group}”", &[("name", who), ("group", text)]),
        (NoticeKind::Renamed, None) => trf("You renamed the group to “{group}”", &[("group", text)]),
        (NoticeKind::Renamed, Some(who)) => {
            trf("{name} renamed the group to “{group}”", &[("name", who), ("group", text)])
        }
        (NoticeKind::Added, None) => trf("You added {people}", &[("people", text)]),
        (NoticeKind::Added, Some(who)) => trf("{name} added {people}", &[("name", who), ("people", text)]),
        (NoticeKind::Removed, None) => trf("You removed {people}", &[("people", text)]),
        (NoticeKind::Removed, Some(who)) => trf("{name} removed {people}", &[("name", who), ("people", text)]),
        (NoticeKind::Left, None) => tr("You left the group"),
        (NoticeKind::Left, Some(who)) => trf("{name} left the group", &[("name", who)]),
        (NoticeKind::AddedYou, by) => trf("{name} added you back", &[("name", by.unwrap_or_default())]),
        (NoticeKind::RemovedYou, by) => trf("{name} removed you from the group", &[("name", by.unwrap_or_default())]),
        (NoticeKind::CallOutgoing, _) => match call_length(text) {
            Some(length) => trf("Outgoing call · {length}", &[("length", &length)]),
            None => tr("Outgoing call, not answered"),
        },
        (NoticeKind::CallIncoming, _) => match call_length(text) {
            Some(length) => trf("Incoming call · {length}", &[("length", &length)]),
            None => tr("Incoming call"),
        },
        (NoticeKind::CallMissed, _) => tr("Missed call"),
        (NoticeKind::CallDeclined, _) => tr("Declined call"),
        (NoticeKind::AdminChanged, None) => trf("You made {name} the admin", &[("name", text)]),
        (NoticeKind::AdminChanged, Some(who)) if text.is_empty() => trf("{name} made you the admin", &[("name", who)]),
        (NoticeKind::AdminChanged, Some(who)) => {
            trf("{name} made {admin} the admin", &[("name", who), ("admin", text)])
        }
    }
}

/// The side of a profile picture, in pixels.
const PICTURE_SIDE: i32 = 256;

/// Reads a picture the right way up. `None` if it can't be read or is unreasonably large, so a
/// huge image can't exhaust memory.
pub fn load_picture(path: &std::path::Path) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    use gtk::gdk_pixbuf::Pixbuf;
    let (_, width, height) = Pixbuf::file_info(path)?;
    if width <= 0 || height <= 0 || width.saturating_mul(height) > 100_000_000 {
        return None;
    }
    Pixbuf::from_file(path).ok()?.apply_embedded_orientation()
}

/// Cuts the square at `x`, `y` with sides of `side` pixels from `full`, scales it to 256
/// pixels, and encodes it as a JPEG small enough to send.
pub fn square_from(full: &gtk::gdk_pixbuf::Pixbuf, x: i32, y: i32, side: i32) -> Option<Vec<u8>> {
    use gtk::gdk_pixbuf::InterpType;
    if side <= 0 || x < 0 || y < 0 || x.checked_add(side)? > full.width() || y.checked_add(side)? > full.height() {
        return None;
    }
    let square = full.new_subpixbuf(x, y, side, side);
    let small = square.scale_simple(PICTURE_SIDE, PICTURE_SIDE, InterpType::Bilinear)?;
    for quality in ["85", "70", "55", "40"] {
        let bytes = small.save_to_bufferv("jpeg", &[("quality", quality)]).ok()?;
        if bytes.len() <= niix_app::core::store::MAX_PICTURE_BYTES {
            return Some(bytes);
        }
    }
    None
}

/// A call's length from the seconds a notice keeps, as minutes and seconds.
fn call_length(seconds: &str) -> Option<String> {
    let seconds: u64 = seconds.parse().ok()?;
    Some(crate::voice::clock(seconds.saturating_mul(1000)))
}

/// The private folder decrypted copies of attachments are put in while they're open.
pub fn temp_dir() -> PathBuf {
    data_dir().join("open")
}

/// Deletes the decrypted copies left from earlier: on start, on lock and on quit.
pub fn clear_temp() {
    let _ = std::fs::remove_dir_all(temp_dir());
}

/// A new, empty file only this user can read, named `prefix` + random + `.extension`.
pub fn temp_file(prefix: &str, extension: &str) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = temp_dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
    for _ in 0..8 {
        let mut random = [0u8; 12];
        getrandom::fill(&mut random).ok()?;
        let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!("{prefix}{name}.{extension}"));
        let created = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path);
        if created.is_ok() {
            return Some(path);
        }
    }
    None
}
