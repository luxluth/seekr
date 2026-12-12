use conf::MacroDef;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow};
#[cfg(feature = "gtk-layer-shell")]
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use rust_i18n::t;
use search::SearchManager;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use tokio::runtime::Runtime;
use tracing::info;
use ui::entry_button::EntryButton;
use ui::file_button::FileButton;

mod app;
mod conf;
mod icons;
mod indexer;
mod locale;
mod plugin;
mod resources;
mod search;
mod ui;

rust_i18n::i18n!("locales", fallback = "en");

static IN_MACRO_MODE: AtomicBool = AtomicBool::new(false);

fn collect_result_buttons(result_box: &gtk::Box) -> Vec<gtk::Button> {
    let mut buttons = Vec::new();
    let mut section = result_box.first_child();
    while let Some(sec) = section {
        let mut child = sec.first_child();
        while let Some(c) = child {
            if let Ok(btn) = c.clone().downcast::<gtk::Button>() {
                buttons.push(btn);
            }
            child = c.next_sibling();
        }
        section = sec.next_sibling();
    }
    buttons
}

fn apply_selection(
    buttons: &[gtk::Button],
    selected: Option<usize>,
    scroll_container: &gtk::ScrolledWindow,
    entry: &gtk::Text,
) {
    for (idx, btn) in buttons.iter().enumerate() {
        if selected == Some(idx) {
            btn.add_css_class("focused");
        } else {
            btn.remove_css_class("focused");
        }
    }

    if let Some(idx) = selected {
        if let Some(btn) = buttons.get(idx) {
            btn.grab_focus();
            if let Some(bounds) = btn.compute_bounds(scroll_container) {
                let adj = scroll_container.vadjustment();
                let top = bounds.y() as f64 + adj.value();
                let bottom = top + bounds.height() as f64;
                if top < adj.value() {
                    adj.set_value(top);
                } else if bottom > adj.value() + adj.page_size() {
                    adj.set_value(bottom - adj.page_size());
                }
            }
        }
    } else {
        entry.grab_focus_without_selecting();
    }
}

fn enter_macro_mode(
    macro_name: &str,
    config: &conf::Config,
    macro_hint: &gtk::Label,
    entry: &gtk::Text,
    completion_label: &gtk::Label,
    input_container: &gtk::Box,
) -> bool {
    let Some(r#macro) = config.macros.get(macro_name) else {
        return false;
    };
    macro_hint.set_text(&r#macro.0.display_name);
    macro_hint.set_visible(true);
    IN_MACRO_MODE.store(true, Ordering::Relaxed);
    entry.set_text("");
    completion_label.set_text("");
    macro_hint.set_css_classes(&[macro_name]);
    input_container.set_css_classes(&["macro_mode"]);
    true
}

fn activate(
    config: conf::Config,
    app: &Application,
    silent: bool,
    to_plugins: Sender<plugin::MessageToPlugins>,
    rx_ui: async_channel::Receiver<plugin::PluginUiEvent>,
    plugins: Vec<plugin::Plugin>,
) {
    let settings = gtk::Settings::default().expect("Failed to create GTK settings.");
    settings.set_gtk_icon_theme_name(Some(&config.general.theme));

    let window = ApplicationWindow::builder()
        .application(app)
        .title("seekr")
        .css_name("window")
        .resizable(false)
        .decorated(false)
        .hide_on_close(true)
        .build();

    let key_press_controller = gtk::EventControllerKey::new();
    key_press_controller.connect_key_pressed(glib::clone!(
        #[strong]
        window,
        move |_, key, _, _| {
            if gtk::gdk::Key::Escape == key {
                window.close();
            }
            glib::Propagation::Proceed
        }
    ));
    window.add_controller(key_press_controller);

    #[cfg(feature = "gtk-layer-shell")]
    {
        if config.is_wayland
            && config.gtk_layer_shell_conf.active
            && gtk4_layer_shell::is_supported()
        {
            window.add_css_class("is_layer");

            window.init_layer_shell();
            window.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::Exclusive);
            window.set_namespace(Some("seekr"));
            window.set_layer(Layer::Top);

            let anchors = [
                (Edge::Top, config.gtk_layer_shell_conf.top >= 0),
                (Edge::Left, config.gtk_layer_shell_conf.left >= 0),
                (Edge::Bottom, false),
                (Edge::Right, false),
            ];

            if config.gtk_layer_shell_conf.top >= 0 {
                window.set_margin(Edge::Top, config.gtk_layer_shell_conf.top);
            }

            if config.gtk_layer_shell_conf.left >= 0 {
                window.set_margin(Edge::Left, config.gtk_layer_shell_conf.left);
            }

            for (anchor, state) in anchors {
                window.set_anchor(anchor, state);
            }
        }
    }

    if let Ok(xdg_current_desktop) = std::env::var("XDG_CURRENT_DESKTOP") {
        window.add_css_class(&xdg_current_desktop.to_lowercase());
    }

    window.set_default_size(600, 0);

    let (manager, (tomanager, frommanager)) = SearchManager::new(config.clone());
    manager.manage();

    let entry = gtk::Text::builder()
        .hexpand(true)
        .css_name("input")
        .activates_default(true)
        .placeholder_text(&config.general.search_placeholder)
        .build();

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
    quit_action.connect_activate(glib::clone!(move |_, _| {
        info!("Exiting...");
        std::process::exit(0);
    }));
    window.add_action(&quit_action);

    let input_container = gtk::Box::builder()
        .height_request(60)
        .hexpand(true)
        .spacing(10)
        .css_name("inputBox")
        .name("inputBox")
        .build();

    let input_overlays = gtk::Overlay::builder()
        .height_request(60)
        .hexpand(true)
        .vexpand(true)
        .build();

    let completion_box = gtk::Box::builder()
        .name("completionBox")
        .hexpand(true)
        .vexpand(false)
        .halign(gtk::Align::End)
        .margin_end(10)
        .build();

    let completion_label = gtk::Label::builder()
        .css_name("completionLabel")
        .selectable(false)
        .focusable(false)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .hexpand(false)
        .vexpand(true)
        .build();

    completion_box.append(&completion_label);

    input_overlays.add_overlay(&completion_box);
    input_overlays.add_overlay(&input_container);

    let macro_hint = gtk::Label::builder().css_name("macroHint").build();
    macro_hint.set_visible(false);

    let scroll_container = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .height_request(405)
        .max_content_height(405)
        .min_content_height(0)
        .css_name("resultBox")
        .build();

    let result_box = gtk::Box::builder()
        .hexpand(true)
        .orientation(gtk::Orientation::Vertical)
        .build();

    let selected_index: std::rc::Rc<std::cell::Cell<Option<usize>>> =
        std::rc::Rc::new(std::cell::Cell::new(None));

    entry.connect_activate(glib::clone!(
        #[strong]
        macro_hint,
        #[strong]
        config,
        #[strong]
        tomanager,
        #[strong]
        to_plugins,
        #[strong]
        plugins,
        #[strong]
        result_box,
        #[strong]
        selected_index,
        move |e| {
            let entry_text = e.text().to_string();
            if IN_MACRO_MODE.load(Ordering::Relaxed) {
                // TODO: find a better way to store current macro tag other than
                // the css class name
                if let Some(def) = config.macros.get(macro_hint.css_classes()[0].as_str()) {
                    let MacroDef(_, command) = def;
                    let shell_cmd = command
                        .replace("\"{ENTRY}\"", "\"$SEEKR_ENTRY\"")
                        .replace("'{ENTRY}'", "\"$SEEKR_ENTRY\"")
                        .replace("{ENTRY}", "\"$SEEKR_ENTRY\"")
                        .replace("\"{CONFIG_DIR}\"", "\"$SEEKR_CONFIG_DIR\"")
                        .replace("'{CONFIG_DIR}'", "\"$SEEKR_CONFIG_DIR\"")
                        .replace("{CONFIG_DIR}", "\"$SEEKR_CONFIG_DIR\"");
                    let _ = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(shell_cmd)
                        .env("SEEKR_ENTRY", &entry_text)
                        .env(
                            "SEEKR_CONFIG_DIR",
                            config.config_dir.to_string_lossy().as_ref(),
                        )
                        .spawn();

                    e.set_text("");
                    macro_hint.set_visible(false);
                    IN_MACRO_MODE.store(false, Ordering::Relaxed);

                    let _ = tomanager.send(search::SearchEvent::RequestClose);
                }
            } else if plugins.iter().any(|p| p.is_explicitly_triggered(&entry_text)) {
                let _ = to_plugins.send(plugin::MessageToPlugins::Enter(entry_text));
            } else {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let idx = selected_index.get().unwrap_or(0).min(buttons.len() - 1);
                    buttons[idx].emit_clicked();
                } else {
                    let _ = to_plugins.send(plugin::MessageToPlugins::Enter(entry_text));
                }
            }
        }
    ));

    let entry_key_controller = gtk::EventControllerKey::new();
    entry_key_controller.connect_key_pressed(glib::clone!(
        #[strong]
        config,
        #[strong]
        macro_hint,
        #[strong]
        entry,
        #[strong]
        completion_label,
        #[strong]
        input_container,
        move |_, key, _, _| {
            match key {
                gtk::gdk::Key::Tab => {
                    if !IN_MACRO_MODE.load(Ordering::Relaxed)
                        && !completion_label.text().is_empty()
                    {
                        let macro_name = completion_label.text().to_string();
                        if enter_macro_mode(
                            &macro_name,
                            &config,
                            &macro_hint,
                            &entry,
                            &completion_label,
                            &input_container,
                        ) {
                            return glib::Propagation::Stop;
                        }
                    }
                }
                gtk::gdk::Key::Right => {
                    let at_end = entry.position() as usize >= entry.text().chars().count();
                    if at_end
                        && !IN_MACRO_MODE.load(Ordering::Relaxed)
                        && !completion_label.text().is_empty()
                    {
                        let macro_name = completion_label.text().to_string();
                        if enter_macro_mode(
                            &macro_name,
                            &config,
                            &macro_hint,
                            &entry,
                            &completion_label,
                            &input_container,
                        ) {
                            return glib::Propagation::Stop;
                        }
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        }
    ));
    entry.add_controller(entry_key_controller);

    entry.connect_backspace(glib::clone!(
        #[strong]
        macro_hint,
        #[strong]
        input_container,
        move |e| if e.text().is_empty() && IN_MACRO_MODE.load(Ordering::Relaxed) {
            macro_hint.set_visible(false);
            macro_hint.set_text("");
            input_container.set_css_classes(&[]);
            IN_MACRO_MODE.store(false, Ordering::Relaxed);
        }
    ));

    let mut suggestions = config
        .macros
        .keys()
        .map(|m| format!("@{}", m.clone()))
        .collect::<Vec<String>>();
    suggestions.sort();
    let suggestions = suggestions;

    let debounce_source: std::rc::Rc<std::cell::RefCell<Option<glib::SourceId>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));

    entry.connect_changed(glib::clone!(
        #[strong]
        tomanager,
        #[strong]
        macro_hint,
        #[strong]
        input_container,
        #[strong]
        config,
        #[strong]
        to_plugins,
        #[strong]
        completion_label,
        #[strong]
        plugins,
        #[strong]
        debounce_source,
        move |e| {
            let term = e.text().to_string();
            if !term.is_empty() {
                e.set_css_classes(&["has_input"]);
                if !IN_MACRO_MODE.load(Ordering::Relaxed) {
                    if let Some((t, _)) = term.split_once(' ') {
                        if let Ok(match_idx) = suggestions.binary_search(&t.to_string()) {
                            let macro_name = suggestions[match_idx].clone().replace('@', "");
                            enter_macro_mode(
                                &macro_name,
                                &config,
                                &macro_hint,
                                e,
                                &completion_label,
                                &input_container,
                            );
                        } else {
                            macro_hint.set_visible(false);
                            IN_MACRO_MODE.store(false, Ordering::Relaxed);
                        }
                    } else {
                        macro_hint.set_visible(false);
                        IN_MACRO_MODE.store(false, Ordering::Relaxed);
                    }
                }
            } else {
                if !IN_MACRO_MODE.load(Ordering::Relaxed) {
                    macro_hint.set_visible(false);
                    e.set_css_classes(&[]);
                    IN_MACRO_MODE.store(false, Ordering::Relaxed);
                }
            }
            if !IN_MACRO_MODE.load(Ordering::Relaxed) {
                if let Some(source_id) = debounce_source.borrow_mut().take() {
                    source_id.remove();
                }

                if term.is_empty() {
                    let _ = tomanager.send(search::SearchEvent::Term(String::new()));
                    let _ = to_plugins.send(plugin::MessageToPlugins::Term(String::new()));
                } else {
                    let tomanager = tomanager.clone();
                    let to_plugins = to_plugins.clone();
                    let plugins = plugins.clone();
                    let debounce_source_ref = debounce_source.clone();
                    let term_clone = term.clone();

                    let source_id = glib::timeout_add_local_once(
                        std::time::Duration::from_millis(75),
                        move || {
                            *debounce_source_ref.borrow_mut() = None;
                            let exclusive_match =
                                plugins.iter().any(|p| p.is_explicitly_triggered(&term_clone));

                            if exclusive_match {
                                let _ = tomanager.send(search::SearchEvent::Term(String::new()));
                                let _ = to_plugins
                                    .send(plugin::MessageToPlugins::Term(term_clone));
                            } else {
                                let _ =
                                    tomanager.send(search::SearchEvent::Term(term_clone.clone()));
                                let _ = to_plugins
                                    .send(plugin::MessageToPlugins::Term(term_clone));
                            }
                        },
                    );
                    *debounce_source.borrow_mut() = Some(source_id);
                }

                completion_label.set_text("");
                if !term.is_empty() {
                    for suggest in &suggestions {
                        if suggest.starts_with(&term) {
                            completion_label.set_text(&suggest.replace('@', ""));
                            break;
                        }
                    }
                }
            }
        }
    ));

    input_container.append(&macro_hint);
    input_container.append(&entry);

    let shell = gtk::Box::builder()
        .hexpand(true)
        .vexpand(false)
        .name("shell")
        .css_name("shell")
        .orientation(gtk::Orientation::Vertical)
        .build();

    scroll_container.set_child(Some(&result_box));
    scroll_container.set_visible(false);

    shell.append(&input_overlays);
    shell.append(&scroll_container);

    let nav_controller = gtk::EventControllerKey::new();
    nav_controller.connect_key_pressed(glib::clone!(
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        #[strong]
        selected_index,
        #[strong]
        entry,
        move |_, key, _, _| match key {
            gtk::gdk::Key::Down => {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let next = match selected_index.get() {
                        Some(i) => (i + 1).min(buttons.len() - 1),
                        None => 0,
                    };
                    selected_index.set(Some(next));
                    apply_selection(&buttons, Some(next), &scroll_container, &entry);
                }
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Up => {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let prev = match selected_index.get() {
                        Some(0) | None => None,
                        Some(i) => Some(i - 1),
                    };
                    selected_index.set(prev);
                    apply_selection(&buttons, prev, &scroll_container, &entry);
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    ));
    shell.add_controller(nav_controller);

    window.set_child(Some(&shell));

    let clear_results = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        #[strong]
        window,
        #[strong]
        selected_index,
        move || {
            selected_index.set(None);
            while let Some(child) = result_box.first_child() {
                result_box.remove(&child);
            }
            result_box.set_css_classes(&[]);
            scroll_container.set_visible(false);
            window.queue_resize();
        }
    );

    let show_math = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        #[strong]
        window,
        move |res: f64| {
            scroll_container.set_visible(true);
            let math_box = gtk::Box::builder()
                .css_name("mathResult")
                .hexpand(true)
                .height_request(395)
                .orientation(gtk::Orientation::Vertical)
                .build();
            let head_box = gtk::Box::builder()
                .css_classes(["head"])
                .hexpand(true)
                .spacing(5)
                .halign(gtk::Align::Center)
                .build();
            let title = gtk::Label::builder()
                .hexpand(true)
                .halign(gtk::Align::Start)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();

            title.set_text(&t!("expr_eval").to_string());
            let head_icon = gtk::Image::builder()
                .pixel_size(12)
                .gicon(&icons::get_icon("plus-symbolic"))
                .build();
            head_icon.set_css_classes(&["eval_icon"]);

            head_box.append(&head_icon);
            head_box.append(&title);

            let answer_box = gtk::Box::builder()
                .hexpand(true)
                .vexpand(true)
                .css_classes(["answer_box"])
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();

            let answer = gtk::Label::builder()
                .css_classes(["answer"])
                .halign(gtk::Align::Center)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .selectable(true)
                .build();
            answer.set_text(&format!("{res}"));
            answer_box.append(&answer);

            math_box.append(&head_box);
            math_box.append(&answer_box);

            result_box.append(&math_box);
            window.queue_resize();
        }
    );

    let add_entries = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        tomanager,
        #[strong]
        scroll_container,
        #[strong]
        config,
        #[strong]
        window,
        move |entries: Vec<app::AppEntry>| {
            let entries_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .build();
            if !entries.is_empty() {
                scroll_container.set_visible(true);
                let title = gtk::Label::builder()
                    .hexpand(true)
                    .halign(gtk::Align::Start)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_name("title")
                    .build();

                title.set_label(&t!("apps").to_string());
                entries_box.append(&title);
            }

            for entry in entries {
                let button = EntryButton(&config, entry, &tomanager);
                entries_box.append(&button);
            }

            result_box.append(&entries_box);
            window.queue_resize();
        }
    );

    let files_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .name("filesBox")
        .css_name("filesBox")
        .build();

    let add_files = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        files_box,
        #[strong]
        tomanager,
        #[strong]
        scroll_container,
        #[strong]
        entry,
        #[strong]
        window,
        move |files: Vec<indexer::FileData>| {
            while let Some(child) = files_box.first_child() {
                files_box.remove(&child);
            }

            let mut children = result_box.first_child();
            let mut has_files_box = false;
            while let Some(ch) = children {
                if ch.widget_name().as_str() == "filesBox" {
                    has_files_box = true;
                    break;
                }
                children = ch.next_sibling();
            }

            if !IN_MACRO_MODE.load(Ordering::Relaxed)
                && !entry.text().is_empty()
                && !entry.text().to_string().starts_with("@")
            {
                if !files.is_empty() {
                    scroll_container.set_visible(true);
                    let title = gtk::Label::builder()
                        .hexpand(true)
                        .halign(gtk::Align::Start)
                        .ellipsize(gtk::pango::EllipsizeMode::End)
                        .css_name("title")
                        .build();

                    title.set_label(&t!("files").to_string());
                    files_box.append(&title);
                }

                for files in files {
                    let button = FileButton(&config, files, &tomanager);
                    files_box.append(&button);
                }

                if !has_files_box {
                    result_box.append(&files_box);
                }
            }
            window.queue_resize();
        }
    );

    ui::handler::setup(
        rx_ui,
        to_plugins.clone(),
        result_box,
        scroll_container.clone(),
        window.clone(),
    );

    if !silent {
        window.present();
    }

    {
        glib::spawn_future_local(glib::clone!(async move {
            while let Ok(ev) = frommanager.recv().await {
                match ev {
                    search::ManagerEvent::DisplayEntries(entries) => add_entries(entries),
                    search::ManagerEvent::Mathematic(res) => show_math(res),
                    search::ManagerEvent::Clear => clear_results(),
                    search::ManagerEvent::Close => {
                        window.close();
                    }
                    search::ManagerEvent::LocalsearchData(file_datas) => add_files(file_datas),
                }
            }
        }));
    }
}

fn load_css(css: String, previous_provider: Option<gtk::CssProvider>) {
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
}

fn main() {
    rust_i18n::set_locale(&locale::get_locale());
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_thread_ids(true)
        .with_timer(tracing_subscriber::fmt::time::time())
        .init();

    let application = Application::new(
        Some(conf::APP_ID),
        gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE,
    );

    application.add_main_option(
        "silent",
        's'.try_into().unwrap(),
        gtk::glib::OptionFlags::NONE,
        gtk::glib::OptionArg::None,
        &t!("silent_opt").to_string(),
        None,
    );

    application.add_main_option(
        "stop",
        gtk::glib::Char::from(0),
        gtk::glib::OptionFlags::NONE,
        gtk::glib::OptionArg::None,
        &t!("stop_opt").to_string(),
        None,
    );

    let runtime: std::rc::Rc<std::cell::RefCell<Option<Runtime>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let hold_guard: std::rc::Rc<std::cell::RefCell<Option<gtk::gio::ApplicationHoldGuard>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));

    application.connect_command_line(move |app, cmd_line| {
        let options = cmd_line.options_dict();
        let is_stop = options.contains("stop");
        let is_silent = options.contains("silent");

        if is_stop {
            info!("Exiting...");
            *hold_guard.borrow_mut() = None;
            app.quit();
            return glib::ExitCode::SUCCESS;
        }

        if let Some(window) = app.windows().into_iter().next() {
            if !is_silent {
                if let Err(e) =
                    gtk::prelude::WidgetExt::activate_action(&window, "win.represent", None)
                {
                    tracing::error!("Failed to re-present window: {}", e);
                }
            }
            return glib::ExitCode::SUCCESS;
        }

        *hold_guard.borrow_mut() = Some(app.hold());

        let mut rt_ref = runtime.borrow_mut();
        let rt = rt_ref.get_or_insert_with(|| Runtime::new().expect("Unable to create Runtime"));
        let _enter = rt.enter();

        let config_file_path = conf::init_config_dir();
        let config_dir = config_file_path.parent().unwrap();

        let (tx_ui, rx_ui) = async_channel::unbounded();

        let mut pl = plugin::PluginLoader::new(config_dir, tx_ui);
        pl.lookup();

        let plugins = pl.get_plugins();
        let to_plugins = pl.sx.clone();

        std::thread::spawn(move || {
            pl.start();
        });

        let config = conf::Config::parse(config_file_path);
        load_css(config.css.clone(), None);

        activate(
            config,
            app,
            is_silent,
            to_plugins,
            rx_ui,
            plugins,
        );

        glib::ExitCode::SUCCESS
    });

    application.run();
}
