//! Choosing the square of a picture that becomes a profile or group picture.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk_pixbuf::InterpType;
use gtk::{gdk, glib};
use niix_app::i18n::tr;

/// The longest side of the picture while choosing, in pixels.
const PREVIEW_SIDE: i32 = 720;
/// The smallest square, as a share of the picture's shorter side.
const SMALLEST: f64 = 0.2;
/// The area the picture is shown in.
const AREA: i32 = 360;

/// Where the square is, in the picture's own pixels: its middle and its side.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Square {
    x: f64,
    y: f64,
    side: f64,
}

impl Square {
    /// The largest square in the middle of a picture `width` by `height`.
    fn middle(width: f64, height: f64) -> Self {
        Self { x: width / 2.0, y: height / 2.0, side: width.min(height) }
    }

    /// Keeps the square inside a picture `width` by `height`, and no smaller than [`SMALLEST`].
    fn kept_in(self, width: f64, height: f64) -> Self {
        let largest = width.min(height);
        let side = self.side.clamp(largest * SMALLEST, largest);
        let half = side / 2.0;
        Self { x: self.x.clamp(half, width - half), y: self.y.clamp(half, height - half), side }
    }

    /// The square as whole pixels: left, top and side, all inside the picture.
    fn pixels(self, width: i32, height: i32) -> (i32, i32, i32) {
        let side = (self.side.round() as i32).clamp(1, width.min(height).max(1));
        let left = ((self.x - self.side / 2.0).round() as i32).clamp(0, width.saturating_sub(side));
        let top = ((self.y - self.side / 2.0).round() as i32).clamp(0, height.saturating_sub(side));
        (left, top, side)
    }
}

/// How the picture sits in an area `area_width` by `area_height`: its scale and offset.
fn fit(width: f64, height: f64, area_width: f64, area_height: f64) -> (f64, f64, f64) {
    let scale = (area_width / width).min(area_height / height);
    (scale, (area_width - width * scale) / 2.0, (area_height - height * scale) / 2.0)
}

/// Shows the picture at `path` with a square to move and resize, and passes the chosen square,
/// encoded to send, to `done`. False if the picture can't be read.
pub fn adjust(parent: Option<&impl IsA<gtk::Widget>>, path: &Path, done: impl Fn(Vec<u8>) + 'static) -> bool {
    let Some(full) = crate::util::load_picture(path) else { return false };
    let (width, height) = (f64::from(full.width()), f64::from(full.height()));
    let preview_scale = (f64::from(PREVIEW_SIDE) / width.max(height)).min(1.0);
    let preview = full
        .scale_simple(
            ((width * preview_scale).round() as i32).max(1),
            ((height * preview_scale).round() as i32).max(1),
            InterpType::Bilinear,
        )
        .unwrap_or_else(|| full.clone());
    let square = Rc::new(Cell::new(Square::middle(width, height)));

    let area = gtk::DrawingArea::builder().content_width(AREA).content_height(AREA).hexpand(true).build();
    area.set_cursor_from_name(Some("move"));
    area.set_draw_func(glib::clone!(
        #[strong]
        square,
        #[strong]
        preview,
        move |_, cr, area_width, area_height| {
            let (scale, left, top) = fit(width, height, f64::from(area_width), f64::from(area_height));
            let snapshot_scale = scale / preview_scale;
            cr.save().ok();
            cr.translate(left, top);
            cr.scale(snapshot_scale, snapshot_scale);
            gdk::prelude::GdkCairoContextExt::set_source_pixbuf(cr, &preview, 0.0, 0.0);
            cr.paint().ok();
            cr.restore().ok();
            let chosen = square.get();
            let (cx, cy, r) = (left + chosen.x * scale, top + chosen.y * scale, chosen.side * scale / 2.0);
            // Shades what is left out; the circle is what contacts see.
            cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
            cr.rectangle(left, top, width * scale, height * scale);
            cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
            cr.fill().ok();
            cr.set_line_width(2.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
            cr.stroke().ok();
        }
    ));

    let drag = gtk::GestureDrag::new();
    let start = Rc::new(Cell::new(square.get()));
    drag.connect_drag_begin(glib::clone!(
        #[strong]
        square,
        #[strong]
        start,
        move |_, _, _| start.set(square.get())
    ));
    drag.connect_drag_update(glib::clone!(
        #[strong]
        square,
        #[strong]
        start,
        #[weak]
        area,
        move |_, dx, dy| {
            let (scale, _, _) = fit(width, height, f64::from(area.width()), f64::from(area.height()));
            if scale <= 0.0 {
                return;
            }
            let from = start.get();
            square.set(Square { x: from.x + dx / scale, y: from.y + dy / scale, ..from }.kept_in(width, height));
            area.queue_draw();
        }
    ));
    area.add_controller(drag);

    let largest = width.min(height);
    let zoom = gtk::Scale::with_range(gtk::Orientation::Horizontal, SMALLEST, 1.0, 0.01);
    zoom.set_value(1.0);
    zoom.set_inverted(true);
    zoom.set_draw_value(false);
    zoom.set_tooltip_text(Some(&tr("Zoom")));
    zoom.connect_value_changed(glib::clone!(
        #[strong]
        square,
        #[weak]
        area,
        move |zoom| {
            let now = square.get();
            square.set(Square { side: largest * zoom.value(), ..now }.kept_in(width, height));
            area.queue_draw();
        }
    ));
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll.connect_scroll(glib::clone!(
        #[weak]
        zoom,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, _, dy| {
            zoom.set_value(zoom.value() + dy * 0.05);
            glib::Propagation::Stop
        }
    ));
    area.add_controller(scroll);

    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
    column.append(&area);
    column.append(&zoom);
    let dialog = adw::AlertDialog::new(
        Some(&tr("Choose the part to show")),
        Some(&tr("Drag to move it. Scroll or use the slider to zoom.")),
    );
    dialog.set_extra_child(Some(&column));
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("use", &tr("Use"));
    dialog.set_close_response("cancel");
    dialog.set_default_response(Some("use"));
    dialog.set_response_appearance("use", adw::ResponseAppearance::Suggested);
    dialog.connect_response(Some("use"), move |_, _| {
        let (left, top, side) = square.get().pixels(full.width(), full.height());
        if let Some(image) = crate::util::square_from(&full, left, top, side) {
            done(image);
        }
    });
    dialog.present(parent);
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn square_stays_inside() {
        let middle = Square::middle(400.0, 200.0);
        assert_eq!(middle, Square { x: 200.0, y: 100.0, side: 200.0 });
        let moved = Square { x: -50.0, y: 900.0, side: 100.0 }.kept_in(400.0, 200.0);
        assert_eq!(moved, Square { x: 50.0, y: 150.0, side: 100.0 });
        let tiny = Square { x: 200.0, y: 100.0, side: 1.0 }.kept_in(400.0, 200.0);
        assert_eq!(tiny.side, 40.0);
        assert_eq!(moved.pixels(400, 200), (0, 100, 100));
        assert_eq!(middle.pixels(400, 200), (100, 0, 200));
    }
}
