use gtk::Application;
use gtk::glib;
use gtk::prelude::*;
use rust_i18n::t;
use search::SearchManager;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use tokio::runtime::Runtime;
use tracing::info;
use ui::results::Results;
use ui::search_bar::{SearchBar, macro_suggestions};
use ui::state::{AppCtx, UiState};
use ui::style::load_css;

mod app;
mod conf;
// mod core;
mod icons;
mod indexer;
mod locale;
mod plugin;
mod reload;
mod resources;
mod search;
mod ui;

rust_i18n::i18n!("locales", fallback = "en");

/// Builds the UI and connects it to search, plugins and hot-reload.
#[allow(clippy::too_many_arguments)]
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

    let window = ui::window::build(app, &config);

    let (manager, (tomanager, frommanager)) = SearchManager::new(config.clone());
    manager.manage();

    let ctx = AppCtx {
        suggestions: Rc::new(RefCell::new(macro_suggestions(&config))),
        config: Rc::new(RefCell::new(config)),
        plugins: Rc::new(RefCell::new(plugins)),
        state: Rc::new(RefCell::new(UiState::default())),
        tomanager,
        to_plugins,
    };

    let bar = SearchBar::new(&ctx.config.borrow().general.search_placeholder);
    ui::window::install_actions(&window, &ctx.tomanager, &bar.entry);

    let results = Results::new(&window);
    bar.connect(&ctx, &results);

    let shell = ui::window::build_shell(&bar, &results);
    ui::keyboard::install_result_navigation(&shell, &results, &ctx.state, &bar.entry);
    window.set_child(Some(&shell));

    let (tx_reload, rx_reload) = async_channel::unbounded();
    reload::spawn_config_watcher(
        ctx.config.borrow().config_dir.clone(),
        ctx.to_plugins.clone(),
        tx_reload,
    );

    ui::handler::setup(
        rx_ui,
        ctx.to_plugins.clone(),
        ctx.plugins.clone(),
        results.result_box.clone(),
        results.scroll_container.clone(),
        window.clone(),
    );

    reload::spawn_reload_handler(
        rx_reload,
        ctx.clone(),
        config_file_path,
        css_provider,
        bar.entry.clone(),
        settings,
    );

    if !silent {
        window.present();
    }

    glib::spawn_future_local(async move {
        while let Ok(ev) = frommanager.recv().await {
            match ev {
                search::ManagerEvent::DisplayEntries { entries, is_strong } => {
                    results.add_entries(entries, is_strong, &ctx)
                }
                search::ManagerEvent::Mathematic(res) => results.show_math(res, &ctx.state),
                search::ManagerEvent::UnitConversion(unit) => results.show_rink(unit, &ctx.state),
                search::ManagerEvent::Clear => results.clear(&ctx.state),
                search::ManagerEvent::Close => {
                    window.close();
                }
                search::ManagerEvent::LocalsearchData { files, is_strong } => {
                    results.add_files(files, is_strong, &ctx, &bar.entry)
                }
            }
        }
    });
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
