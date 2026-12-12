/// Installs `css` for the default display, replacing `previous_provider` if given.
pub fn load_css(css: String, previous_provider: Option<gtk::CssProvider>) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);

    if let Some(previous_provider) = previous_provider {
        gtk::style_context_remove_provider_for_display(
            &gtk::gdk::Display::default().expect("Could not connect to a display."),
            &previous_provider,
        );
    }

    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().expect("Could not connect to a display."),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    provider
}
