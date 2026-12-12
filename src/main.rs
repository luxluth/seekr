use conf::MacroDef;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow};
#[cfg(feature = "gtk-layer-shell")]
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use notify_debouncer_mini::{
    DebounceEventResult, DebouncedEventBatch, new_debouncer, notify::RecursiveMode,
};
use rust_i18n::t;
use search::SearchManager;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;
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

#[derive(Default)]
struct UiState {
    active_macro: Option<String>,
    matched_plugin_command: Option<String>,
    selected_index: Option<usize>,
    debounce_source: Option<glib::SourceId>,
    apps_is_strong: bool,
    files_is_strong: bool,
}

impl UiState {
    fn in_macro_mode(&self) -> bool {
        self.active_macro.is_some()
    }
}

fn plugin_commands(plugins: &[plugin::Plugin]) -> Vec<(String, String)> {
    let mut cmds = Vec::new();
    for p in plugins {
        let desc = p.description.clone().unwrap_or_default();
        for cmd in p.command_triggers() {
            cmds.push((cmd.to_string(), desc.clone()));
        }
    }
    cmds.sort_by(|a, b| a.0.cmp(&b.0));
    cmds
}

fn find_child_by_name(parent: &gtk::Box, name: &str) -> Option<gtk::Widget> {
    let mut child = parent.first_child();
    while let Some(c) = child {
        if c.widget_name().as_str() == name {
            return Some(c);
        }
        child = c.next_sibling();
    }
    None
}

fn reorder_sections(result_box: &gtk::Box, files_first: bool) {
    let math = find_child_by_name(result_box, "mathResult");
    let rink = find_child_by_name(result_box, "rinkResult");
    let cmds = find_child_by_name(result_box, "commandsBox");
    let entries = find_child_by_name(result_box, "entriesBox");
    let files = find_child_by_name(result_box, "filesBox");

    let mut anchor: Option<gtk::Widget> = None;
    for top in [math, rink, cmds].into_iter().flatten() {
        result_box.reorder_child_after(&top, anchor.as_ref());
        anchor = Some(top);
    }

    let ordered = if files_first {
        [files, entries]
    } else {
        [entries, files]
    };

    for section in ordered.into_iter().flatten() {
        result_box.reorder_child_after(&section, anchor.as_ref());
        anchor = Some(section);
    }
}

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
    ui_state: &Rc<RefCell<UiState>>,
    macro_hint: &gtk::Label,
    entry: &gtk::Text,
    completion_label: &gtk::Label,
    input_container: &gtk::Box,
) -> bool {
    let Some(r#macro) = config.macros.get(macro_name) else {
        return false;
    };
    ui_state.borrow_mut().active_macro = Some(macro_name.to_string());
    macro_hint.set_text(&r#macro.0.display_name);
    macro_hint.set_visible(true);
    entry.set_text("");
    completion_label.set_text("");
    macro_hint.set_css_classes(&[macro_name]);
    input_container.set_css_classes(&["macro_mode"]);
    true
}

fn exit_macro_mode(
    ui_state: &Rc<RefCell<UiState>>,
    macro_hint: &gtk::Label,
    input_container: &gtk::Box,
) {
    ui_state.borrow_mut().active_macro = None;
    macro_hint.set_visible(false);
    macro_hint.set_text("");
    macro_hint.set_css_classes(&[]);
    input_container.set_css_classes(&[]);
}

#[derive(Debug, Clone, Copy)]
enum ReloadEvent {
    Css,
    Config,
}

fn macro_suggestions(config: &conf::Config) -> Vec<String> {
    let mut suggestions: Vec<String> = config.macros.keys().map(|m| format!("@{m}")).collect();
    suggestions.sort();
    suggestions
}

fn spawn_config_watcher(
    config_dir: std::path::PathBuf,
    to_plugins: Sender<plugin::MessageToPlugins>,
    tx_reload: async_channel::Sender<ReloadEvent>,
) {
    std::thread::spawn(move || {
        let mut debouncer = match new_debouncer(
            Duration::from_millis(500),
            move |res: DebounceEventResult| {
                if let Ok(DebouncedEventBatch::Events(events)) = res {
                    let mut css_changed = false;
                    let mut conf_changed = false;
                    let mut plugins_changed = false;

                    for ev in events {
                        let path = &ev.path;
                        if path.extension().is_some_and(|e| e == "lua") {
                            plugins_changed = true;
                        } else if path.file_name().is_some_and(|f| f == "style.css") {
                            css_changed = true;
                        } else if path.file_name().is_some_and(|f| f == "default.conf") {
                            conf_changed = true;
                        }
                    }

                    if plugins_changed {
                        let _ = to_plugins.send(plugin::MessageToPlugins::Reload);
                    }
                    if conf_changed {
                        let _ = tx_reload.send_blocking(ReloadEvent::Config);
                    } else if css_changed {
                        let _ = tx_reload.send_blocking(ReloadEvent::Css);
                    }
                }
            },
        ) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("Failed to start config hot-reload watcher: {:?}", e);
                return;
            }
        };

        if let Err(e) = debouncer.watcher().watch(&config_dir, RecursiveMode::Recursive) {
            tracing::warn!("Failed to watch config dir {:?}: {:?}", config_dir, e);
            return;
        }

        // Keep debouncer alive for the lifetime of the app
        loop {
            std::thread::park();
        }
    });
}

fn activate(
    config: conf::Config,
    config_file_path: std::path::PathBuf,
    app: &Application,
    silent: bool,
    to_plugins: Sender<plugin::MessageToPlugins>,
    rx_ui: async_channel::Receiver<plugin::PluginUiEvent>,
    plugins: Vec<plugin::Plugin>,
    css_provider: Rc<RefCell<Option<gtk::CssProvider>>>,
) {
    let settings = gtk::Settings::default().expect("Failed to create GTK settings.");
    settings.set_gtk_icon_theme_name(Some(&config.general.theme));

    let suggestions = Rc::new(RefCell::new(macro_suggestions(&config)));
    let config = Rc::new(RefCell::new(config));
    let plugins = Rc::new(RefCell::new(plugins));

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
        let cfg = config.borrow();
        if cfg.is_wayland
            && cfg.gtk_layer_shell_conf.active
            && gtk4_layer_shell::is_supported()
        {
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
    }

    if let Ok(xdg_current_desktop) = std::env::var("XDG_CURRENT_DESKTOP") {
        window.add_css_class(&xdg_current_desktop.to_lowercase());
    }

    window.set_default_size(600, 0);

    let (manager, (tomanager, frommanager)) = SearchManager::new(config.borrow().clone());
    manager.manage();

    let entry = gtk::Text::builder()
        .hexpand(true)
        .css_name("input")
        .activates_default(true)
        .placeholder_text(&config.borrow().general.search_placeholder)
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
        .vexpand(false)
        .propagate_natural_height(true)
        .max_content_height(405)
        .min_content_height(0)
        .css_name("resultBox")
        .build();

    let result_box = gtk::Box::builder()
        .hexpand(true)
        .orientation(gtk::Orientation::Vertical)
        .build();

    let ui_state = Rc::new(RefCell::new(UiState::default()));

    entry.connect_activate(glib::clone!(
        #[strong]
        macro_hint,
        #[strong]
        input_container,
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
        ui_state,
        move |e| {
            let entry_text = e.text().to_string();
            let active_macro = ui_state.borrow().active_macro.clone();
            if let Some(macro_key) = active_macro {
                let cfg = config.borrow();
                if let Some(def) = cfg.macros.get(&macro_key) {
                    let MacroDef(_, command) = def;
                    let mut cmd = std::process::Command::new("sh");
                    cmd.arg("-c");
                    if command.trim() == "{ENTRY}" {
                        cmd.arg(&entry_text);
                    } else {
                        let shell_cmd = command
                            .replace("\"{ENTRY}\"", "\"$SEEKR_ENTRY\"")
                            .replace("'{ENTRY}'", "\"$SEEKR_ENTRY\"")
                            .replace("{ENTRY}", "\"$SEEKR_ENTRY\"")
                            .replace("\"{CONFIG_DIR}\"", "\"$SEEKR_CONFIG_DIR\"")
                            .replace("'{CONFIG_DIR}'", "\"$SEEKR_CONFIG_DIR\"")
                            .replace("{CONFIG_DIR}", "\"$SEEKR_CONFIG_DIR\"");
                        cmd.arg(shell_cmd).env("SEEKR_ENTRY", &entry_text);
                    }
                    let _ = cmd
                        .env(
                            "SEEKR_CONFIG_DIR",
                            cfg.config_dir.to_string_lossy().as_ref(),
                        )
                        .spawn();

                    e.set_text("");
                    exit_macro_mode(&ui_state, &macro_hint, &input_container);

                    let _ = tomanager.send(search::SearchEvent::RequestClose);
                }
            } else if plugins
                .borrow()
                .iter()
                .any(|p| p.is_explicitly_triggered(&entry_text))
            {
                let _ = to_plugins.send(plugin::MessageToPlugins::Enter(entry_text));
            } else {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let idx = ui_state
                        .borrow()
                        .selected_index
                        .unwrap_or(0)
                        .min(buttons.len() - 1);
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
        ui_state,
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
                    let matched_cmd = ui_state.borrow().matched_plugin_command.clone();
                    if !ui_state.borrow().in_macro_mode() {
                        if let Some(cmd) = matched_cmd {
                            entry.set_text(&format!("{cmd} "));
                            entry.set_position(-1);
                            completion_label.set_text("");
                            return glib::Propagation::Stop;
                        }
                        if !completion_label.text().is_empty() {
                            let macro_name = completion_label.text().to_string();
                            let cfg = config.borrow();
                            if enter_macro_mode(
                                &macro_name,
                                &cfg,
                                &ui_state,
                                &macro_hint,
                                &entry,
                                &completion_label,
                                &input_container,
                            ) {
                                return glib::Propagation::Stop;
                            }
                        }
                    }
                }
                gtk::gdk::Key::Right => {
                    let at_end = entry.position() as usize >= entry.text().chars().count();
                    let matched_cmd = ui_state.borrow().matched_plugin_command.clone();
                    if at_end && !ui_state.borrow().in_macro_mode() {
                        if let Some(cmd) = matched_cmd {
                            entry.set_text(&format!("{cmd} "));
                            entry.set_position(-1);
                            completion_label.set_text("");
                            return glib::Propagation::Stop;
                        }
                        if !completion_label.text().is_empty() {
                            let macro_name = completion_label.text().to_string();
                            let cfg = config.borrow();
                            if enter_macro_mode(
                                &macro_name,
                                &cfg,
                                &ui_state,
                                &macro_hint,
                                &entry,
                                &completion_label,
                                &input_container,
                            ) {
                                return glib::Propagation::Stop;
                            }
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
        ui_state,
        #[strong]
        macro_hint,
        #[strong]
        input_container,
        move |e| if e.text().is_empty() && ui_state.borrow().in_macro_mode() {
            exit_macro_mode(&ui_state, &macro_hint, &input_container);
        }
    ));

    entry.connect_changed(glib::clone!(
        #[strong]
        tomanager,
        #[strong]
        ui_state,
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
        suggestions,
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        move |e| {
            let term = e.text().to_string();
            let suggestions_guard = suggestions.borrow();
            if !term.is_empty() {
                e.set_css_classes(&["has_input"]);
                if !ui_state.borrow().in_macro_mode() {
                    if let Some((t, _)) = term.split_once(' ') {
                        if let Ok(match_idx) = suggestions_guard.binary_search(&t.to_string()) {
                            let macro_name = suggestions_guard[match_idx].clone().replace('@', "");
                            let cfg = config.borrow();
                            enter_macro_mode(
                                &macro_name,
                                &cfg,
                                &ui_state,
                                &macro_hint,
                                e,
                                &completion_label,
                                &input_container,
                            );
                        } else {
                            exit_macro_mode(&ui_state, &macro_hint, &input_container);
                        }
                    } else {
                        exit_macro_mode(&ui_state, &macro_hint, &input_container);
                    }
                }
            } else if !ui_state.borrow().in_macro_mode() {
                exit_macro_mode(&ui_state, &macro_hint, &input_container);
                e.set_css_classes(&[]);
            }
            if !ui_state.borrow().in_macro_mode() {
                if let Some(source_id) = ui_state.borrow_mut().debounce_source.take() {
                    source_id.remove();
                }

                if term.is_empty() {
                    let _ = tomanager.send(search::SearchEvent::Term(String::new()));
                    let _ = to_plugins.send(plugin::MessageToPlugins::Term(String::new()));
                } else {
                    let tomanager = tomanager.clone();
                    let to_plugins = to_plugins.clone();
                    let plugins = plugins.clone();
                    let ui_state_ref = ui_state.clone();
                    let term_clone = term.clone();

                    let source_id = glib::timeout_add_local_once(
                        std::time::Duration::from_millis(75),
                        move || {
                            ui_state_ref.borrow_mut().debounce_source = None;
                            let exclusive_match = plugins
                                .borrow()
                                .iter()
                                .any(|p| p.is_explicitly_triggered(&term_clone));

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
                    ui_state.borrow_mut().debounce_source = Some(source_id);
                }

                completion_label.set_text("");
                ui_state.borrow_mut().matched_plugin_command = None;

                if let Some(existing_cmds) = find_child_by_name(&result_box, "commandsBox") {
                    result_box.remove(&existing_cmds);
                }

                if term.starts_with('/') && !term.contains(' ') {
                    let cmds: Vec<(String, String)> = plugin_commands(&plugins.borrow())
                        .into_iter()
                        .filter(|(cmd, _)| cmd.starts_with(&term))
                        .collect();

                    if let Some((first_cmd, _)) = cmds.first() {
                        ui_state.borrow_mut().matched_plugin_command = Some(first_cmd.clone());
                        completion_label.set_text(first_cmd);
                    }

                    if !cmds.is_empty() {
                        scroll_container.set_visible(true);
                        let commands_box = gtk::Box::builder()
                            .orientation(gtk::Orientation::Vertical)
                            .spacing(6)
                            .name("commandsBox")
                            .css_name("commandsBox")
                            .build();

                        let pills_flow = gtk::FlowBox::builder()
                            .selection_mode(gtk::SelectionMode::None)
                            .row_spacing(6)
                            .column_spacing(6)
                            .homogeneous(false)
                            .build();

                        let exact_match_desc = cmds
                            .iter()
                            .find(|(cmd, _)| cmd == &term)
                            .map(|(_, d)| d.as_str())
                            .or_else(|| {
                                if cmds.len() == 1 && term.len() > 1 {
                                    Some(cmds[0].1.as_str())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or("")
                            .to_string();
                        let desc_label = gtk::Label::builder()
                            .css_name("commandDescription")
                            .halign(gtk::Align::Start)
                            .ellipsize(gtk::pango::EllipsizeMode::End)
                            .label(&exact_match_desc)
                            .build();

                        let set_desc_in_dom = |parent: &gtk::Box, label: &gtk::Label, text: &str| {
                            if text.is_empty() {
                                if label.parent().is_some() {
                                    parent.remove(label);
                                }
                            } else {
                                label.set_text(text);
                                if label.parent().is_none() {
                                    parent.append(label);
                                }
                            }
                        };

                        for (idx, (cmd, desc)) in cmds.into_iter().enumerate() {
                            let btn = gtk::Button::builder()
                                .can_focus(true)
                                .css_name("commandPill")
                                .label(&cmd)
                                .build();
                            if idx == 0 {
                                btn.add_css_class("active");
                            }

                            let desc_for_focus = desc_label.clone();
                            let box_for_focus = commands_box.clone();
                            let desc_text = desc.clone();
                            let focus_ctrl = gtk::EventControllerFocus::new();
                            focus_ctrl.connect_enter(move |_| {
                                if desc_text.is_empty() {
                                    if desc_for_focus.parent().is_some() {
                                        box_for_focus.remove(&desc_for_focus);
                                    }
                                } else {
                                    desc_for_focus.set_text(&desc_text);
                                    if desc_for_focus.parent().is_none() {
                                        box_for_focus.append(&desc_for_focus);
                                    }
                                }
                            });
                            btn.add_controller(focus_ctrl);

                            let desc_for_hover = desc_label.clone();
                            let box_for_hover = commands_box.clone();
                            let motion_ctrl = gtk::EventControllerMotion::new();
                            motion_ctrl.connect_enter(move |_, _, _| {
                                if desc.is_empty() {
                                    if desc_for_hover.parent().is_some() {
                                        box_for_hover.remove(&desc_for_hover);
                                    }
                                } else {
                                    desc_for_hover.set_text(&desc);
                                    if desc_for_hover.parent().is_none() {
                                        box_for_hover.append(&desc_for_hover);
                                    }
                                }
                            });
                            btn.add_controller(motion_ctrl);

                            let entry_clone = e.clone();
                            let completion_clone = completion_label.clone();
                            btn.connect_clicked(move |_| {
                                entry_clone.set_text(&format!("{cmd} "));
                                entry_clone.grab_focus_without_selecting();
                                entry_clone.set_position(-1);
                                completion_clone.set_text("");
                            });
                            pills_flow.insert(&btn, -1);
                        }

                        commands_box.append(&pills_flow);
                        set_desc_in_dom(&commands_box, &desc_label, &exact_match_desc);
                        result_box.append(&commands_box);
                    }
                } else if !term.is_empty() {
                    for suggest in suggestions_guard.iter() {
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
        ui_state,
        #[strong]
        entry,
        move |_, key, _, _| match key {
            gtk::gdk::Key::Down => {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let next = match ui_state.borrow().selected_index {
                        Some(i) => (i + 1).min(buttons.len() - 1),
                        None => 0,
                    };
                    ui_state.borrow_mut().selected_index = Some(next);
                    apply_selection(&buttons, Some(next), &scroll_container, &entry);
                }
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Up => {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let prev = match ui_state.borrow().selected_index {
                        Some(0) | None => None,
                        Some(i) => Some(i - 1),
                    };
                    ui_state.borrow_mut().selected_index = prev;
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
        ui_state,
        move || {
            ui_state.borrow_mut().selected_index = None;
            {
                let mut st = ui_state.borrow_mut();
                st.apps_is_strong = false;
                st.files_is_strong = false;
            }
            let mut child = result_box.first_child();
            while let Some(c) = child {
                let next = c.next_sibling();
                if c.widget_name().as_str() != "commandsBox" {
                    result_box.remove(&c);
                }
                child = next;
            }
            result_box.set_css_classes(&[]);
            if result_box.first_child().is_none() {
                scroll_container.set_visible(false);
            }
            window.queue_resize();
        }
    );

    let show_math = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        #[strong]
        ui_state,
        #[strong]
        window,
        move |res: f64| {
            scroll_container.set_visible(true);
            let math_box = gtk::Box::builder()
                .name("mathResult")
                .css_name("mathResult")
                .hexpand(true)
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
            let files_first = {
                let st = ui_state.borrow();
                st.files_is_strong && !st.apps_is_strong
            };
            reorder_sections(&result_box, files_first);
            window.queue_resize();
        }
    );

    let show_rink = glib::clone!(
        #[strong]
        result_box,
        #[strong]
        scroll_container,
        #[strong]
        ui_state,
        #[strong]
        window,
        move |unit: search::UnitEval| {
            scroll_container.set_visible(true);

            let card = gtk::Overlay::builder()
                .name("rinkResult")
                .css_name("rinkResult")
                .hexpand(true)
                .build();

            let container = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .hexpand(true)
                .vexpand(true)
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
                .label(&t!("expr_eval").to_string())
                .build();
            let head_icon = gtk::Image::builder()
                .pixel_size(12)
                .gicon(&icons::get_icon("plus-symbolic"))
                .build();
            head_icon.set_css_classes(&["eval_icon"]);
            head_box.append(&head_icon);
            head_box.append(&title);
            container.append(&head_box);

            let answer_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .hexpand(true)
                .vexpand(true)
                .spacing(8)
                .css_classes(["answer_box"])
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();

            if let Some(exact) = unit.exact {
                let exact_label = gtk::Label::builder()
                    .css_classes(["rink_exact"])
                    .halign(gtk::Align::Center)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .selectable(true)
                    .label(&exact)
                    .build();
                answer_box.append(&exact_label);
            }

            if !unit.properties.is_empty() {
                let grid = gtk::Grid::builder()
                    .css_classes(["rink_props"])
                    .column_spacing(18)
                    .row_spacing(6)
                    .halign(gtk::Align::Center)
                    .build();
                for (row_idx, (key, val)) in unit.properties.iter().enumerate() {
                    let key_label = gtk::Label::builder()
                        .css_classes(["rink_prop_key"])
                        .halign(gtk::Align::End)
                        .valign(gtk::Align::Start)
                        .label(key)
                        .build();
                    let val_label = gtk::Label::builder()
                        .css_classes(["rink_prop_val"])
                        .halign(gtk::Align::Start)
                        .wrap(true)
                        .selectable(true)
                        .label(val)
                        .build();
                    grid.attach(&key_label, 0, row_idx as i32, 1, 1);
                    grid.attach(&val_label, 1, row_idx as i32, 1, 1);
                }
                answer_box.append(&grid);
            } else {
                let value_label = gtk::Label::builder()
                    .css_classes(["rink_value"])
                    .halign(gtk::Align::Center)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .selectable(true)
                    .label(&unit.value)
                    .build();
                answer_box.append(&value_label);
            }

            container.append(&answer_box);
            card.set_child(Some(&container));

            if let Some(dim) = unit.dimension {
                let dim_label = gtk::Label::builder()
                    .css_classes(["rink_dimension"])
                    .halign(gtk::Align::End)
                    .valign(gtk::Align::End)
                    .label(&dim)
                    .build();
                card.add_overlay(&dim_label);
            }

            result_box.append(&card);
            let files_first = {
                let st = ui_state.borrow();
                st.files_is_strong && !st.apps_is_strong
            };
            reorder_sections(&result_box, files_first);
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
        ui_state,
        #[strong]
        window,
        move |entries: Vec<app::AppEntry>, is_strong: bool| {
            ui_state.borrow_mut().apps_is_strong = is_strong;
            let entries_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .name("entriesBox")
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

            let cfg = config.borrow();
            for entry in entries {
                let button = EntryButton(&cfg, entry, &tomanager);
                entries_box.append(&button);
            }

            result_box.append(&entries_box);
            let files_first = {
                let st = ui_state.borrow();
                st.files_is_strong && !st.apps_is_strong
            };
            reorder_sections(&result_box, files_first);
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
        config,
        #[strong]
        ui_state,
        #[strong]
        window,
        move |files: Vec<indexer::FileData>, is_strong: bool| {
            ui_state.borrow_mut().files_is_strong = is_strong;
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

            if !ui_state.borrow().in_macro_mode()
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

                let cfg = config.borrow();
                for files in files {
                    let button = FileButton(&cfg, files, &tomanager);
                    files_box.append(&button);
                }

                if !has_files_box {
                    result_box.append(&files_box);
                }
                let files_first = {
                    let st = ui_state.borrow();
                    st.files_is_strong && !st.apps_is_strong
                };
                reorder_sections(&result_box, files_first);
            }
            window.queue_resize();
        }
    );

    let (tx_reload, rx_reload) = async_channel::unbounded();
    spawn_config_watcher(
        config.borrow().config_dir.clone(),
        to_plugins.clone(),
        tx_reload,
    );

    ui::handler::setup(
        rx_ui,
        to_plugins.clone(),
        plugins,
        result_box,
        scroll_container.clone(),
        window.clone(),
    );

    glib::spawn_future_local(glib::clone!(
        #[strong]
        config,
        #[strong]
        suggestions,
        #[strong]
        css_provider,
        #[strong]
        entry,
        #[strong]
        settings,
        async move {
            while let Ok(ev) = rx_reload.recv().await {
                match ev {
                    ReloadEvent::Css => {
                        let css_path = config.borrow().config_dir.join("style.css");
                        if let Ok(css) = std::fs::read_to_string(&css_path) {
                            let prev = css_provider.borrow_mut().take();
                            *css_provider.borrow_mut() = Some(load_css(css, prev));
                            info!("Reloaded style.css");
                        }
                    }
                    ReloadEvent::Config => {
                        let new_conf = conf::Config::parse(config_file_path.clone());
                        settings.set_gtk_icon_theme_name(Some(&new_conf.general.theme));
                        entry.set_placeholder_text(Some(&new_conf.general.search_placeholder));
                        *suggestions.borrow_mut() = macro_suggestions(&new_conf);
                        let prev = css_provider.borrow_mut().take();
                        *css_provider.borrow_mut() = Some(load_css(new_conf.css.clone(), prev));
                        *config.borrow_mut() = new_conf;
                        info!("Reloaded default.conf");
                    }
                }
            }
        }
    ));

    if !silent {
        window.present();
    }

    {
        glib::spawn_future_local(glib::clone!(async move {
            while let Ok(ev) = frommanager.recv().await {
                match ev {
                    search::ManagerEvent::DisplayEntries { entries, is_strong } => {
                        add_entries(entries, is_strong)
                    }
                    search::ManagerEvent::Mathematic(res) => show_math(res),
                    search::ManagerEvent::UnitConversion(unit) => show_rink(unit),
                    search::ManagerEvent::Clear => clear_results(),
                    search::ManagerEvent::Close => {
                        window.close();
                    }
                    search::ManagerEvent::LocalsearchData { files, is_strong } => {
                        add_files(files, is_strong)
                    }
                }
            }
        }));
    }
}

fn load_css(css: String, previous_provider: Option<gtk::CssProvider>) -> gtk::CssProvider {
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

        let config = conf::Config::parse(config_file_path.clone());
        let css_provider = Rc::new(RefCell::new(Some(load_css(config.css.clone(), None))));

        activate(
            config,
            config_file_path,
            app,
            is_silent,
            to_plugins,
            rx_ui,
            plugins,
            css_provider,
        );

        glib::ExitCode::SUCCESS
    });

    application.run();
}
