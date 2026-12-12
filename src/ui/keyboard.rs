//! Keyboard handling: Escape to hide, completion keys, result navigation.

use crate::ui::results::{Results, collect_result_buttons};
use crate::ui::search_bar::SearchBar;
use crate::ui::state::{AppCtx, UiState};
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Escape hides the window (it is `hide_on_close`).
pub fn install_escape_to_close(window: &gtk::ApplicationWindow) {
    let controller = gtk::EventControllerKey::new();
    controller.connect_key_pressed(glib::clone!(
        #[strong]
        window,
        move |_, key, _, _| {
            if gtk::gdk::Key::Escape == key {
                window.close();
            }
            glib::Propagation::Proceed
        }
    ));
    window.add_controller(controller);
}

/// Tab, or Right with the cursor at the end, accepts the `/command` or `@macro` completion.
pub fn install_completion_keys(bar: &SearchBar, ctx: &AppCtx) {
    let controller = gtk::EventControllerKey::new();
    let bar_ref = bar.clone();
    let ctx = ctx.clone();
    controller.connect_key_pressed(move |_, key, _, _| {
        let entry = &bar_ref.entry;
        let wants_completion = match key {
            gtk::gdk::Key::Tab => true,
            gtk::gdk::Key::Right => entry.position() as usize >= entry.text().chars().count(),
            _ => false,
        };
        if wants_completion
            && !ctx.state.borrow().in_macro_mode()
            && bar_ref.accept_completion(&ctx)
        {
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    bar.entry.add_controller(controller);
}

/// Up/Down move the selection across result buttons; Up past the first returns to the entry.
pub fn install_result_navigation(
    shell: &gtk::Box,
    results: &Results,
    state: &Rc<RefCell<UiState>>,
    entry: &gtk::Text,
) {
    let controller = gtk::EventControllerKey::new();
    let results = results.clone();
    let state = state.clone();
    let entry = entry.clone();
    controller.connect_key_pressed(move |_, key, _, _| {
        let step: fn(Option<usize>, usize) -> Option<usize> = match key {
            gtk::gdk::Key::Down => |current, len| match current {
                Some(i) => Some((i + 1).min(len - 1)),
                None => Some(0),
            },
            gtk::gdk::Key::Up => |current, _| match current {
                Some(0) | None => None,
                Some(i) => Some(i - 1),
            },
            _ => return glib::Propagation::Proceed,
        };

        let buttons = collect_result_buttons(&results.result_box);
        if !buttons.is_empty() {
            let selected = step(state.borrow().selected_index, buttons.len());
            state.borrow_mut().selected_index = selected;
            apply_selection(&buttons, selected, &results.scroll_container, &entry);
        }
        glib::Propagation::Stop
    });
    shell.add_controller(controller);
}

/// Highlights and focuses the selected button and scrolls it into view.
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
