//! Built-in result sections: calculator, rink, applications and files.

use crate::ui::entry_button::EntryButton;
use crate::ui::file_button::FileButton;
use crate::ui::state::{AppCtx, UiState};
use crate::{app, icons, indexer, search};
use gtk::prelude::*;
use rust_i18n::t;
use std::cell::RefCell;

/// The scrollable results area and the sections it holds.
#[derive(Clone)]
pub struct Results {
    pub window: gtk::ApplicationWindow,
    pub scroll_container: gtk::ScrolledWindow,
    pub result_box: gtk::Box,
    files_box: gtk::Box,
}

impl Results {
    pub fn new(window: &gtk::ApplicationWindow) -> Self {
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

        let files_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .name("filesBox")
            .css_name("filesBox")
            .build();

        scroll_container.set_child(Some(&result_box));
        scroll_container.set_visible(false);

        Self {
            window: window.clone(),
            scroll_container,
            result_box,
            files_box,
        }
    }

    /// Removes every section except the command pills, which the search bar owns.
    pub fn clear(&self, state: &RefCell<UiState>) {
        {
            let mut st = state.borrow_mut();
            st.selected_index = None;
            st.apps_is_strong = false;
            st.files_is_strong = false;
        }

        let mut child = self.result_box.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            if c.widget_name().as_str() != "commandsBox" {
                self.result_box.remove(&c);
            }
            child = next;
        }
        self.result_box.set_css_classes(&[]);
        if self.result_box.first_child().is_none() {
            self.scroll_container.set_visible(false);
        }
        self.window.queue_resize();
    }

    pub fn show_math(&self, res: f64, state: &RefCell<UiState>) {
        self.scroll_container.set_visible(true);
        let math_box = gtk::Box::builder()
            .name("mathResult")
            .css_name("mathResult")
            .hexpand(true)
            .orientation(gtk::Orientation::Vertical)
            .build();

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

        math_box.append(&eval_header());
        math_box.append(&answer_box);

        self.result_box.append(&math_box);
        self.reorder(state);
        self.window.queue_resize();
    }

    pub fn show_rink(&self, unit: search::UnitEval, state: &RefCell<UiState>) {
        self.scroll_container.set_visible(true);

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
        container.append(&eval_header());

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

        self.result_box.append(&card);
        self.reorder(state);
        self.window.queue_resize();
    }

    pub fn add_entries(&self, entries: Vec<app::AppEntry>, is_strong: bool, ctx: &AppCtx) {
        ctx.state.borrow_mut().apps_is_strong = is_strong;
        let entries_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .name("entriesBox")
            .build();
        if !entries.is_empty() {
            self.scroll_container.set_visible(true);
            entries_box.append(&section_title(&t!("apps")));
        }

        let cfg = ctx.config.borrow();
        for entry in entries {
            let button = EntryButton(&cfg, entry, &ctx.tomanager);
            entries_box.append(&button);
        }

        self.result_box.append(&entries_box);
        self.reorder(&ctx.state);
        self.window.queue_resize();
    }

    /// `entry` is the search field: files are only shown for a plain (non-macro) query.
    pub fn add_files(
        &self,
        files: Vec<indexer::FileData>,
        is_strong: bool,
        ctx: &AppCtx,
        entry: &gtk::Text,
    ) {
        ctx.state.borrow_mut().files_is_strong = is_strong;
        while let Some(child) = self.files_box.first_child() {
            self.files_box.remove(&child);
        }

        let has_files_box = find_child_by_name(&self.result_box, "filesBox").is_some();

        if !ctx.state.borrow().in_macro_mode()
            && !entry.text().is_empty()
            && !entry.text().to_string().starts_with("@")
        {
            if !files.is_empty() {
                self.scroll_container.set_visible(true);
                self.files_box.append(&section_title(&t!("files")));
            }

            let cfg = ctx.config.borrow();
            for file in files {
                let button = FileButton(&cfg, file, &ctx.tomanager);
                self.files_box.append(&button);
            }

            if !has_files_box {
                self.result_box.append(&self.files_box);
            }
            self.reorder(&ctx.state);
        }
        self.window.queue_resize();
    }

    /// Order: calculator, rink, commands, then apps/files (files first if they matched better).
    fn reorder(&self, state: &RefCell<UiState>) {
        let files_first = state.borrow().files_first();
        let result_box = &self.result_box;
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
}

/// Header shared by the calculator and rink cards.
fn eval_header() -> gtk::Box {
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
        .label(t!("expr_eval").to_string())
        .build();
    let head_icon = gtk::Image::builder()
        .pixel_size(12)
        .gicon(&icons::get_icon("plus-symbolic"))
        .build();
    head_icon.set_css_classes(&["eval_icon"]);

    head_box.append(&head_icon);
    head_box.append(&title);
    head_box
}

fn section_title(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .hexpand(true)
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_name("title")
        .label(text)
        .build()
}

pub fn find_child_by_name(parent: &gtk::Box, name: &str) -> Option<gtk::Widget> {
    let mut child = parent.first_child();
    while let Some(c) = child {
        if c.widget_name().as_str() == name {
            return Some(c);
        }
        child = c.next_sibling();
    }
    None
}

/// Every button directly inside a section, in display order (used for keyboard navigation).
pub fn collect_result_buttons(result_box: &gtk::Box) -> Vec<gtk::Button> {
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
