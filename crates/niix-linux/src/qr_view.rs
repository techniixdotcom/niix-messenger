//! A QR code on screen: dark on white whatever the theme, with the margin cameras need.

use gtk::prelude::*;
use niix_app::core::qr::Qr;
use niix_app::i18n::tr;

/// Light modules around the code, as the QR standard asks.
const QUIET_ZONE: u32 = 4;

/// A square widget `side` pixels wide showing `text` as a QR code, or `None` if the text can't
/// be one.
pub fn qr_widget(text: &str, side: i32) -> Option<gtk::Widget> {
    let qr = Qr::new(text)?;
    let area = gtk::DrawingArea::builder()
        .content_width(side)
        .content_height(side)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    area.add_css_class("qr");
    area.update_property(&[gtk::accessible::Property::Label(&tr("QR code"))]);
    area.set_draw_func(move |_, cr, width, height| draw(&qr, cr, width, height));
    Some(area.upcast())
}

fn draw(qr: &Qr, cr: &gtk::cairo::Context, width: i32, height: i32) {
    let modules = qr.size.saturating_add(QUIET_ZONE.saturating_mul(2));
    let side = f64::from(width.min(height).max(0));
    // Whole pixels per module, so every module is the same crisp size.
    let unit = (side / f64::from(modules.max(1))).floor().max(1.0);
    let drawn = unit * f64::from(modules);
    let left = ((f64::from(width) - drawn) / 2.0).floor();
    let top = ((f64::from(height) - drawn) / 2.0).floor();

    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.rectangle(left, top, drawn, drawn);
    if cr.fill().is_err() {
        return;
    }
    cr.set_source_rgb(0.0, 0.0, 0.0);
    for y in 0..qr.size {
        for x in 0..qr.size {
            if qr.dark(x, y) {
                let column = f64::from(x.saturating_add(QUIET_ZONE));
                let row = f64::from(y.saturating_add(QUIET_ZONE));
                cr.rectangle(left + column * unit, top + row * unit, unit, unit);
            }
        }
    }
    let _ = cr.fill();
}

/// The longest side a picture is shrunk to before looking for a code in it.
const READ_SIDE: i32 = 1600;

/// Reads the QR code in a picture file, such as a screenshot of someone's contact code.
/// `None` if there is none, or the file isn't a picture.
pub fn read_code(path: &std::path::Path) -> Option<String> {
    use gtk::gdk_pixbuf::{InterpType, Pixbuf};
    let (_, width, height) = Pixbuf::file_info(path)?;
    if width <= 0 || height <= 0 || width.saturating_mul(height) > 100_000_000 {
        return None;
    }
    let mut picture = Pixbuf::from_file(path).ok()?.apply_embedded_orientation()?;
    let longest = picture.width().max(picture.height());
    if longest > READ_SIDE {
        let scale = f64::from(READ_SIDE) / f64::from(longest);
        // The casts cannot truncate: both results are at most READ_SIDE.
        #[allow(clippy::cast_possible_truncation)]
        let (w, h) = ((f64::from(picture.width()) * scale) as i32, (f64::from(picture.height()) * scale) as i32);
        picture = picture.scale_simple(w.max(1), h.max(1), InterpType::Bilinear)?;
    }
    let (w, h) = (usize::try_from(picture.width()).ok()?, usize::try_from(picture.height()).ok()?);
    let stride = usize::try_from(picture.rowstride()).ok()?;
    let channels = usize::try_from(picture.n_channels()).ok()?;
    let bytes = picture.read_pixel_bytes();
    let pixels: &[u8] = &bytes;
    let mut grey = vec![0u8; w.checked_mul(h)?];
    for y in 0..h {
        for x in 0..w {
            let at = y.checked_mul(stride)?.checked_add(x.checked_mul(channels)?)?;
            let rgb = pixels.get(at..at.checked_add(3)?)?;
            // At most 255 * 1000: nothing can overflow.
            let luma = u32::from(*rgb.first()?)
                .saturating_mul(299)
                .saturating_add(u32::from(*rgb.get(1)?).saturating_mul(587))
                .saturating_add(u32::from(*rgb.get(2)?).saturating_mul(114))
                .checked_div(1000)?;
            *grey.get_mut(y.checked_mul(w)?.checked_add(x)?)? = u8::try_from(luma).unwrap_or(u8::MAX);
        }
    }
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        grey.get(y.saturating_mul(w).saturating_add(x)).copied().unwrap_or(255)
    });
    prepared.detect_grids().into_iter().find_map(|grid| grid.decode().ok().map(|(_, text)| text))
}

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::panic
)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_read_back_from_a_picture_of_it() {
        let text = "niix:test-code-1234567890";
        let Some(qr) = Qr::new(text) else { panic!("no code") };
        let scale = 6u32;
        let side = (qr.size + QUIET_ZONE * 2) * scale;
        let mut pixels = vec![255u8; (side * side * 3) as usize];
        for y in 0..side {
            for x in 0..side {
                let (mx, my) = ((x / scale).checked_sub(QUIET_ZONE), (y / scale).checked_sub(QUIET_ZONE));
                if let (Some(mx), Some(my)) = (mx, my)
                    && mx < qr.size
                    && my < qr.size
                    && qr.dark(mx, my)
                {
                    let at = ((y * side + x) * 3) as usize;
                    pixels[at..at + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("niix-qr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let path = dir.join("code.png");
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_mut_slice(
            pixels,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            false,
            8,
            side as i32,
            side as i32,
            (side * 3) as i32,
        );
        pixbuf.savev(&path, "png", &[]).ok();
        assert_eq!(read_code(&path).as_deref(), Some(text));
        std::fs::remove_dir_all(&dir).ok();
    }
}
