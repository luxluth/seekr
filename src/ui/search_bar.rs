//! The search input: entry, `@macro` mode, completion hint, and the handlers that
//! turn typing into search / plugin requests.

use crate::ui::results::{Results, collect_result_buttons};
use crate::ui::state::{AppCtx, UiState};
use crate::ui::{commands, keyboard};
use crate::{conf, plugin, search};
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::time::Duration;

/// How long typing must pause before a query is sent to search and plugins.
const DEBOUNCE: Duration = Duration::from_millis(75);

#[derive(Clone)]
pub struct SearchBar {
    pub entry: gtk::Text,
    pub input_container: gtk::Box,
    pub input_overlays: gtk::Overlay,
    pub completion_label: gtk::Label,
    pub macro_hint: gtk::Label,
}

/// Sorted `@name` list of configured macros.
pub fn macro_suggestions(config: &conf::Config) -> Vec<String> {
    let mut suggestions: Vec<String> = config.macros.keys().map(|m| format!("@{m}")).collect();
    suggestions.sort();
    suggestions
}

impl SearchBar {
    pub fn new(placeholder: &str) -> Self {
        let entry = gtk::Text::builder()
            .hexpand(true)
            .css_name("input")
            .activates_default(true)
            .placeholder_text(placeholder)
            .build();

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

        input_container.append(&macro_hint);
        input_container.append(&entry);

        Self {
            entry,
            input_container,
            input_overlays,
            completion_label,
            macro_hint,
        }
    }

    /// Wires Enter, typing, backspace and completion keys.
    pub fn connect(&self, ctx: &AppCtx, results: &Results) {
        self.connect_activate(ctx, results);
        self.connect_changed(ctx, results);
        keyboard::install_completion_keys(self, ctx);

        let bar = self.clone();
        let state = ctx.state.clone();
        self.entry.connect_backspace(move |e| {
            if e.text().is_empty() && state.borrow().in_macro_mode() {
                bar.exit_macro_mode(&state);
            }
        });
    }

    pub fn enter_macro_mode(
        &self,
        macro_name: &str,
        config: &conf::Config,
        state: &RefCell<UiState>,
    ) -> bool {
        let Some(r#macro) = config.macros.get(macro_name) else {
            return false;
        };
        state.borrow_mut().active_macro = Some(macro_name.to_string());
        self.macro_hint.set_text(&r#macro.0.display_name);
        self.macro_hint.set_visible(true);
        self.entry.set_text("");
        self.completion_label.set_text("");
        self.macro_hint.set_css_classes(&[macro_name]);
        self.input_container.set_css_classes(&["macro_mode"]);
        true
    }

    pub fn exit_macro_mode(&self, state: &RefCell<UiState>) {
        state.borrow_mut().active_macro = None;
        self.macro_hint.set_visible(false);
        self.macro_hint.set_text("");
        self.macro_hint.set_css_classes(&[]);
        self.input_container.set_css_classes(&[]);
    }

    /// Accepts the shown completion: a plugin `/command`, or a `@macro`.
    /// Returns whether something was completed.
    pub fn accept_completion(&self, ctx: &AppCtx) -> bool {
        let matched_cmd = ctx.state.borrow().matched_plugin_command.clone();
        if let Some(cmd) = matched_cmd {
            self.entry.set_text(&format!("{cmd} "));
            self.entry.set_position(-1);
            self.completion_label.set_text("");
            return true;
        }
        if !self.completion_label.text().is_empty() {
            let macro_name = self.completion_label.text().to_string();
            let cfg = ctx.config.borrow();
            return self.enter_macro_mode(&macro_name, &cfg, &ctx.state);
        }
        false
    }

    /// Enter: run the active macro, hand an explicit `/command` to its plugin,
    /// or activate the selected (or first) result.
    fn connect_activate(&self, ctx: &AppCtx, results: &Results) {
        let bar = self.clone();
        let ctx = ctx.clone();
        let result_box = results.result_box.clone();
        self.entry.connect_activate(move |e| {
            let entry_text = e.text().to_string();
            let active_macro = ctx.state.borrow().active_macro.clone();
            if let Some(macro_key) = active_macro {
                let cfg = ctx.config.borrow();
                if let Some(def) = cfg.macros.get(&macro_key) {
                    let _ = def.command(&entry_text, &cfg.config_dir).spawn();

                    e.set_text("");
                    bar.exit_macro_mode(&ctx.state);

                    let _ = ctx.tomanager.send(search::SearchEvent::RequestClose);
                }
            } else if ctx
                .plugins
                .borrow()
                .iter()
                .any(|p| p.is_explicitly_triggered(&entry_text))
            {
                let _ = ctx
                    .to_plugins
                    .send(plugin::MessageToPlugins::Enter(entry_text));
            } else {
                let buttons = collect_result_buttons(&result_box);
                if !buttons.is_empty() {
                    let idx = ctx
                        .state
                        .borrow()
                        .selected_index
                        .unwrap_or(0)
                        .min(buttons.len() - 1);
                    buttons[idx].emit_clicked();
                } else {
                    let _ = ctx
                        .to_plugins
                        .send(plugin::MessageToPlugins::Enter(entry_text));
                }
            }
        });
    }

    fn connect_changed(&self, ctx: &AppCtx, results: &Results) {
        let bar = self.clone();
        let ctx = ctx.clone();
        let results = results.clone();
        self.entry.connect_changed(move |e| {
            let term = e.text().to_string();
            let suggestions_guard = ctx.suggestions.borrow();
            let state = &ctx.state;

            // Typing "@macro " switches into macro mode.
            if !term.is_empty() {
                e.set_css_classes(&["has_input"]);
                if !state.borrow().in_macro_mode() {
                    if let Some((t, _)) = term.split_once(' ') {
                        if let Ok(match_idx) = suggestions_guard.binary_search(&t.to_string()) {
                            let macro_name = suggestions_guard[match_idx].clone().replace('@', "");
                            let cfg = ctx.config.borrow();
                            bar.enter_macro_mode(&macro_name, &cfg, state);
                        } else {
                            bar.exit_macro_mode(state);
                        }
                    } else {
                        bar.exit_macro_mode(state);
                    }
                }
            } else if !state.borrow().in_macro_mode() {
                bar.exit_macro_mode(state);
                e.set_css_classes(&[]);
            }

            if state.borrow().in_macro_mode() {
                return;
            }

            if let Some(source_id) = state.borrow_mut().debounce_source.take() {
                source_id.remove();
            }

            if term.is_empty() {
                let _ = ctx.tomanager.send(search::SearchEvent::Term(String::new()));
                let _ = ctx
                    .to_plugins
                    .send(plugin::MessageToPlugins::Term(String::new()));
            } else {
                let source_id = glib::timeout_add_local_once(
                    DEBOUNCE,
                    glib::clone!(
                        #[strong]
                        ctx,
                        #[strong]
                        term,
                        move || send_query(&ctx, term)
                    ),
                );
                state.borrow_mut().debounce_source = Some(source_id);
            }

            bar.completion_label.set_text("");
            state.borrow_mut().matched_plugin_command = None;

            commands::remove(&results.result_box);

            if term.starts_with('/') && !term.contains(' ') {
                commands::show(&term, &bar, &ctx, &results);
            } else if !term.is_empty()
                && let Some(suggest) = suggestions_guard.iter().find(|s| s.starts_with(&term))
            {
                bar.completion_label.set_text(&suggest.replace('@', ""));
            }
        });
    }
}

/// Sends a debounced query. An explicitly triggered plugin command gets the
/// query alone: built-in search is cleared.
fn send_query(ctx: &AppCtx, term: String) {
    ctx.state.borrow_mut().debounce_source = None;
    let exclusive_match = ctx
        .plugins
        .borrow()
        .iter()
        .any(|p| p.is_explicitly_triggered(&term));

    let search_term = if exclusive_match {
        String::new()
    } else {
        term.clone()
    };
    let _ = ctx.tomanager.send(search::SearchEvent::Term(search_term));
    let _ = ctx.to_plugins.send(plugin::MessageToPlugins::Term(term));
}
