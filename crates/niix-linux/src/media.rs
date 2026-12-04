//! Playing a received video or audio file, and showing a received picture, inside NiiX and from
//! memory, so its plain copy never reaches the disk.

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use niix_app::NiixEngine;
use niix_app::core::engine::MAX_ATTACHMENT_BYTES;
use niix_app::core::store::Id;
use niix_app::i18n::tr;
use niix_app::messages::Describe;

use crate::ui::toast;

/// True for the kinds of file played here.
pub fn playable(mime: &str) -> bool {
    mime.starts_with("video/") || mime.starts_with("audio/")
}

/// True for the pictures shown here. SVG is left out: it is a document, not a picture.
pub fn viewable(mime: &str) -> bool {
    mime.starts_with("image/") && mime != "image/svg+xml"
}

/// Decrypts the file of `message` into memory and plays it in a window over `parent`.
pub fn play(parent: &impl IsA<gtk::Widget>, engine: &NiixEngine, message: Id, name: &str) {
    let engine = engine.clone();
    let parent: gtk::Widget = parent.clone().upcast();
    let name = name.to_owned();
    glib::spawn_future_local(async move {
        let opened = gio::spawn_blocking(move || engine.attachment_bytes(message, MAX_ATTACHMENT_BYTES)).await;
        match opened {
            Ok(Ok(bytes)) => show(&parent, &name, bytes),
            Ok(Err(problem)) => toast(&problem.describe()),
            Err(_) => toast(&tr("The file could not be opened.")),
        }
    });
}

fn show(parent: &gtk::Widget, name: &str, bytes: Vec<u8>) {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
    let media = gtk::MediaFile::for_input_stream(&stream);
    let video = gtk::Video::builder().autoplay(true).vexpand(true).hexpand(true).build();
    video.set_media_stream(Some(&media));
    media.connect_error_notify(|media| {
        if media.error().is_some() {
            toast(&tr("This file can't be played here. Save it to open it in another app."));
        }
    });
    let content = adw::ToolbarView::new();
    content.add_top_bar(&adw::HeaderBar::new());
    content.set_content(Some(&video));
    let dialog = adw::Dialog::builder().title(name).content_width(720).content_height(520).child(&content).build();
    dialog.connect_closed(move |_| {
        // Lets go of the decrypted file at once.
        media.pause();
        media.clear();
        video.set_media_stream(None::<&gtk::MediaStream>);
    });
    dialog.present(Some(parent));
}

/// Shows a picture big, in a window of its own; Escape closes it.
pub fn view_picture(parent: Option<&gtk::Window>, texture: &gdk::Texture) {
    let picture = gtk::Picture::for_paintable(texture);
    picture.set_content_fit(gtk::ContentFit::Contain);
    let header = adw::HeaderBar::new();
    let root = adw::ToolbarView::new();
    root.add_top_bar(&header);
    root.set_content(Some(&picture));
    let window = adw::Window::builder()
        .title(crate::res::s("attachment_label"))
        .content(&root)
        .default_width(texture.width().clamp(320, 1600))
        .default_height(texture.height().clamp(240, 1000))
        .modal(true)
        .build();
    window.set_transient_for(parent);
    let keys = gtk::EventControllerKey::new();
    let closing = window.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            closing.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys);
    window.present();
}
