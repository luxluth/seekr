//! Hot-reload of `default.conf`, `style.css` and plugins.

use crate::ui::search_bar::macro_suggestions;
use crate::ui::state::AppCtx;
use crate::ui::style::load_css;
use crate::{conf, plugin};
use gtk::glib;
use notify_debouncer_mini::{
    DebounceEventResult, DebouncedEventBatch, new_debouncer, notify::RecursiveMode,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;
use tracing::info;

#[derive(Debug, Clone, Copy)]
pub enum ReloadEvent {
    Css,
    Config,
}

/// Watches the config directory. Lua changes reload plugins directly; config and
/// CSS changes are forwarded to the UI thread through `tx_reload`.
pub fn spawn_config_watcher(
    config_dir: PathBuf,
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
                    // A config reload also reloads the CSS.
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

        if let Err(e) = debouncer
            .watcher()
            .watch(&config_dir, RecursiveMode::Recursive)
        {
            tracing::warn!("Failed to watch config dir {:?}: {:?}", config_dir, e);
            return;
        }

        // Keep debouncer alive for the lifetime of the app
        loop {
            std::thread::park();
        }
    });
}

/// Applies reload events on the UI thread.
pub fn spawn_reload_handler(
    rx_reload: async_channel::Receiver<ReloadEvent>,
    ctx: AppCtx,
    config_file_path: PathBuf,
    css_provider: Rc<RefCell<Option<gtk::CssProvider>>>,
    entry: gtk::Text,
    settings: gtk::Settings,
) {
    glib::spawn_future_local(async move {
        while let Ok(ev) = rx_reload.recv().await {
            match ev {
                ReloadEvent::Css => {
                    let css_path = ctx.config.borrow().config_dir.join("style.css");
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
                    *ctx.suggestions.borrow_mut() = macro_suggestions(&new_conf);
                    let prev = css_provider.borrow_mut().take();
                    *css_provider.borrow_mut() = Some(load_css(new_conf.css.clone(), prev));
                    *ctx.config.borrow_mut() = new_conf;
                    info!("Reloaded default.conf");
                }
            }
        }
    });
}
