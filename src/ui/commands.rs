//! Plugin command pills shown while typing a `/command`.

use crate::plugin;
use crate::ui::results::{Results, find_child_by_name};
use crate::ui::search_bar::SearchBar;
use crate::ui::state::AppCtx;
use gtk::prelude::*;

const COMMANDS_BOX: &str = "commandsBox";

/// `(command, description)` for every `command=` trigger, sorted by command.
pub fn plugin_commands(plugins: &[plugin::Plugin]) -> Vec<(String, String)> {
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

pub fn remove(result_box: &gtk::Box) {
    if let Some(existing_cmds) = find_child_by_name(result_box, COMMANDS_BOX) {
        result_box.remove(&existing_cmds);
    }
}

/// Shows the commands starting with `term` as pills and completes the first one.
pub fn show(term: &str, bar: &SearchBar, ctx: &AppCtx, results: &Results) {
    let cmds: Vec<(String, String)> = plugin_commands(&ctx.plugins.borrow())
        .into_iter()
        .filter(|(cmd, _)| cmd.starts_with(term))
        .collect();

    if let Some((first_cmd, _)) = cmds.first() {
        ctx.state.borrow_mut().matched_plugin_command = Some(first_cmd.clone());
        bar.completion_label.set_text(first_cmd);
    }

    if cmds.is_empty() {
        return;
    }

    results.scroll_container.set_visible(true);
    let commands_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .name(COMMANDS_BOX)
        .css_name(COMMANDS_BOX)
        .build();

    let pills_flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .homogeneous(false)
        .build();

    // Description of the exact match, or of the only match once something was typed.
    let exact_match_desc = cmds
        .iter()
        .find(|(cmd, _)| cmd == term)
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

    for (idx, (cmd, desc)) in cmds.into_iter().enumerate() {
        let btn = gtk::Button::builder()
            .can_focus(true)
            .css_name("commandPill")
            .label(&cmd)
            .build();
        if idx == 0 {
            btn.add_css_class("active");
        }

        let focus_ctrl = gtk::EventControllerFocus::new();
        let on_focus = description_setter(&commands_box, &desc_label, &desc);
        focus_ctrl.connect_enter(move |_| on_focus());
        btn.add_controller(focus_ctrl);

        let motion_ctrl = gtk::EventControllerMotion::new();
        let on_hover = description_setter(&commands_box, &desc_label, &desc);
        motion_ctrl.connect_enter(move |_, _, _| on_hover());
        btn.add_controller(motion_ctrl);

        let entry = bar.entry.clone();
        let completion_label = bar.completion_label.clone();
        btn.connect_clicked(move |_| {
            entry.set_text(&format!("{cmd} "));
            entry.grab_focus_without_selecting();
            entry.set_position(-1);
            completion_label.set_text("");
        });
        pills_flow.insert(&btn, -1);
    }

    commands_box.append(&pills_flow);
    set_description(&commands_box, &desc_label, &exact_match_desc);
    results.result_box.append(&commands_box);
}

/// Shows `text` under the pills, or hides the description when `text` is empty.
fn set_description(parent: &gtk::Box, label: &gtk::Label, text: &str) {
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
}

fn description_setter(parent: &gtk::Box, label: &gtk::Label, text: &str) -> impl Fn() + 'static {
    let parent = parent.clone();
    let label = label.clone();
    let text = text.to_string();
    move || set_description(&parent, &label, &text)
}
