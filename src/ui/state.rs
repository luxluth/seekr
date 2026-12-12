use crate::{conf, plugin, search};
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;

/// Mutable state of the search window, shared between UI callbacks.
#[derive(Default)]
pub struct UiState {
    pub active_macro: Option<String>,
    pub matched_plugin_command: Option<String>,
    pub selected_index: Option<usize>,
    pub debounce_source: Option<glib::SourceId>,
    pub apps_is_strong: bool,
    pub files_is_strong: bool,
}

impl UiState {
    pub fn in_macro_mode(&self) -> bool {
        self.active_macro.is_some()
    }

    /// Files are shown above apps only when files matched strongly and apps did not.
    pub fn files_first(&self) -> bool {
        self.files_is_strong && !self.apps_is_strong
    }
}

/// Shared, cheaply clonable handles used by UI callbacks.
#[derive(Clone)]
pub struct AppCtx {
    pub config: Rc<RefCell<conf::Config>>,
    pub plugins: Rc<RefCell<Vec<plugin::Plugin>>>,
    /// Sorted `@macro` names, used for completion.
    pub suggestions: Rc<RefCell<Vec<String>>>,
    pub state: Rc<RefCell<UiState>>,
    pub tomanager: Sender<search::SearchEvent>,
    pub to_plugins: Sender<plugin::MessageToPlugins>,
}
