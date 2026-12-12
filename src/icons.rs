use std::io::Read;

use crate::resources;
use gtk::{
    gdk_pixbuf::Pixbuf,
    gio::{self, Icon},
};

pub fn load_image_resource(content: &[u8], size: (i32, i32)) -> Option<Icon> {
    let cursor = gtk::gio::MemoryInputStream::from_bytes(&gtk::glib::Bytes::from(content));
    Pixbuf::from_stream_at_scale(
        &cursor,
        size.0,
        size.1,
        true,
        None::<&gtk::gio::Cancellable>,
    )
    .ok()
    .map(Icon::from)
}

pub fn get_icon(name_or_path: &str) -> Icon {
    let mut res = resources::ICON_MAP.get().write().unwrap();
    if let Some(e) = res.get(name_or_path) {
        return e;
    }

    let icon = if std::path::Path::new(name_or_path).exists() {
        std::fs::File::open(std::path::Path::new(name_or_path))
            .ok()
            .and_then(|mut f| {
                let mut buf = vec![];
                f.read_to_end(&mut buf).ok()?;
                load_image_resource(&buf, (96, 96))
            })
            .unwrap_or_else(|| Icon::from(gio::ThemedIcon::from_names(&["application-x-executable"])))
    } else {
        Icon::from(gio::ThemedIcon::from_names(&[name_or_path]))
    };

    res.insert(name_or_path.to_string(), icon.clone());
    icon
}
