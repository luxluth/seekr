use crate::conf;
use crate::search;
use crate::ui::keyboard;
use crate::ui::results::Results;
use crate::ui::search_bar::SearchBar;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow};
#[cfg(feature = "gtk-layer-shell")]
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use std::sync::mpsc::Sender;
use tracing::info;

/// Builds the main window: decorations, Escape-to-hide, layer-shell placement.
pub fn build(app: &Application, config: &conf::Config) -> ApplicationWindow {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("seekr")
        .css_name("window")
        .resizable(false)
        .decorated(false)
        .hide_on_close(true)
        .build();

    keyboard::install_escape_to_close(&window);

    #[cfg(feature = "gtk-layer-shell")]
    setup_layer_shell(&window, config);
    #[cfg(not(feature = "gtk-layer-shell"))]
    let _ = config;

    if let Ok(xdg_current_desktop) = std::env::var("XDG_CURRENT_DESKTOP") {
        window.add_css_class(&xdg_current_desktop.to_lowercase());
    }

    window.set_default_size(600, 0);
    window
}

#[cfg(feature = "gtk-layer-shell")]
fn setup_layer_shell(window: &ApplicationWindow, cfg: &conf::Config) {
    if !(cfg.is_wayland && cfg.gtk_layer_shell_conf.active && gtk4_layer_shell::is_supported()) {
        return;
    }

    window.add_css_class("is_layer");

    window.init_layer_shell();
    window.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::Exclusive);
    window.set_namespace(Some("seekr"));
    window.set_layer(Layer::Top);

    let anchors = [
        (Edge::Top, cfg.gtk_layer_shell_conf.top >= 0),
        (Edge::Left, cfg.gtk_layer_shell_conf.left >= 0),
        (Edge::Bottom, false),
        (Edge::Right, false),
    ];

    if cfg.gtk_layer_shell_conf.top >= 0 {
        window.set_margin(Edge::Top, cfg.gtk_layer_shell_conf.top);
    }

    if cfg.gtk_layer_shell_conf.left >= 0 {
        window.set_margin(Edge::Left, cfg.gtk_layer_shell_conf.left);
    }

    for (anchor, state) in anchors {
        window.set_anchor(anchor, state);
    }
}

/// Registers `win.represent` (re-show from a second invocation) and `win.quit`.
pub fn install_actions(
    window: &ApplicationWindow,
    tomanager: &Sender<search::SearchEvent>,
    entry: &gtk::Text,
) {
    let represent_action = gtk::gio::SimpleAction::new("represent", None);
    represent_action.connect_activate(glib::clone!(
        #[weak]
        window,
        #[strong]
        tomanager,
        #[strong]
        entry,
        move |_, _| {
            let _ = tomanager.send(search::SearchEvent::Represent);
            window.present();
            entry.grab_focus_without_selecting();
        }
    ));
    window.add_action(&represent_action);

    let quit_action = gtk::gio::SimpleAction::new("quit", None);
    quit_action.connect_activate(|_, _| {
        info!("Exiting...");
        std::process::exit(0);
    });
    window.add_action(&quit_action);
}

/// The top-level layout: search bar above the scrollable results.
pub fn build_shell(bar: &SearchBar, results: &Results) -> gtk::Box {
    let shell = gtk::Box::builder()
        .hexpand(true)
        .vexpand(false)
        .name("shell")
        .css_name("shell")
        .orientation(gtk::Orientation::Vertical)
        .build();

    shell.append(&bar.input_overlays);
    shell.append(&results.scroll_container);
    shell
}
