use mlua::HookTriggers;
use mlua::prelude::*;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use tracing::{debug, error, info, warn};

thread_local! {
    static CURRENT_SEQ: std::cell::RefCell<u64> = const { std::cell::RefCell::new(0) };
}

fn check_validity(latest_seq: &AtomicU64) -> LuaResult<LuaVmState> {
    let seq = CURRENT_SEQ.with(|s| *s.borrow());
    let latest = latest_seq.load(Ordering::Relaxed);
    if seq > 0 && seq < latest {
        return Err(LuaError::runtime("interrupted"));
    }
    Ok(LuaVmState::Continue)
}

#[derive(Debug, Clone)]
pub enum Trigger {
    Any,
    Command(String),
    Contains(String),
}

#[derive(Debug, Clone)]
pub struct Plugin {
    pub __api_version: i64,
    pub name: String,
    pub description: Option<String>,
    pub title: Option<String>,
    pub triggers: Vec<Trigger>,
    pub has_input: bool,
    pub has_enter: bool,
}

impl Plugin {
    fn from_table(table: &LuaTable) -> Result<Self, LuaError> {
        if table.raw_get::<LuaString>("name").is_ok()
            && table.raw_get::<LuaInteger>("api_version").is_ok()
        {
            let name = table.raw_get::<LuaString>("name")?.to_string_lossy();
            let mut plug = Plugin {
                __api_version: table.raw_get::<LuaInteger>("api_version")?,
                name,
                description: None,
                title: None,
                triggers: vec![],
                has_input: table.raw_get::<LuaFunction>("onInput").is_ok(),
                has_enter: table.raw_get::<LuaFunction>("onEnter").is_ok(),
            };

            if let Ok(desc) = table.raw_get::<LuaString>("description") {
                plug.description = Some(desc.to_string_lossy());
            }

            if let Ok(title) = table.raw_get::<LuaString>("title") {
                plug.title = Some(title.to_string_lossy());
            }

            if let Ok(triggers) = table.raw_get::<LuaTable>("triggers") {
                for pair in triggers.pairs::<LuaValue, LuaValue>() {
                    let (_, value) = pair?;
                    if let LuaValue::String(s) = value {
                        let s = s.to_string_lossy();
                        if s == "any" {
                            plug.triggers.push(Trigger::Any);
                        } else if let Some(cmd) = s.strip_prefix("command=") {
                            plug.triggers.push(Trigger::Command(cmd.to_string()));
                        } else if let Some(cnt) = s.strip_prefix("contains=") {
                            plug.triggers.push(Trigger::Contains(cnt.to_string()));
                        }
                    }
                }
            }

            if plug.triggers.is_empty() {
                plug.triggers
                    .push(Trigger::Command(format!("/{}", plug.name)));
            }

            Ok(plug)
        } else {
            Err(LuaError::external("This is not a valid seekr plugin"))
        }
    }

    pub fn matches(&self, term: &str) -> bool {
        for trigger in &self.triggers {
            match trigger {
                Trigger::Any => return true,
                Trigger::Command(cmd) if term.starts_with(cmd) => return true,
                Trigger::Contains(cnt) if term.contains(cnt) => return true,
                _ => {}
            }
        }
        false
    }

    pub fn is_explicitly_triggered(&self, term: &str) -> bool {
        self.triggers.iter().any(|trigger| match trigger {
            Trigger::Command(cmd) => term.starts_with(cmd),
            _ => false,
        })
    }

    pub fn command_triggers(&self) -> Vec<&str> {
        self.triggers
            .iter()
            .filter_map(|trigger| match trigger {
                Trigger::Command(cmd) => Some(cmd.as_str()),
                _ => None,
            })
            .collect()
    }
}

struct SeekrGlobal {
    config_dir: String,
    tx_ui: async_channel::Sender<PluginUiEvent>,
    latest_seq: Arc<AtomicU64>,
}

impl LuaUserData for SeekrGlobal {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("config_dir", |_, this| Ok(this.config_dir.clone()));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("env", |_lua, _this, key: String| {
            Ok(std::env::var(key).unwrap_or_default())
        });

        methods.add_method("log", |_lua, _this, data: (String, String)| {
            debug!("{} :: {}", data.0, data.1);
            Ok(())
        });

        methods.add_method("clear_results", |_lua, this, plugin_name: String| {
            check_validity(&this.latest_seq)?;
            let seq = CURRENT_SEQ.with(|s| *s.borrow());
            let _ = this
                .tx_ui
                .send_blocking(PluginUiEvent::Clear { plugin_name, seq });
            Ok(())
        });

        methods.add_method(
            "show_image_grid",
            |_lua, this, data: (String, Vec<String>, Option<String>)| {
                check_validity(&this.latest_seq)?;
                let seq = CURRENT_SEQ.with(|s| *s.borrow());
                let _ = this.tx_ui.send_blocking(PluginUiEvent::ShowImageGrid {
                    plugin_name: data.0,
                    images: data.1,
                    subtitle: data.2,
                    seq,
                });
                Ok(())
            },
        );

        methods.add_method(
            "show_info_box",
            |_lua, this, data: (String, String, String)| {
                check_validity(&this.latest_seq)?;
                let seq = CURRENT_SEQ.with(|s| *s.borrow());
                let _ = this.tx_ui.send_blocking(PluginUiEvent::ShowInfoBox {
                    plugin_name: data.0,
                    title: data.1,
                    body: data.2,
                    seq,
                });
                Ok(())
            },
        );

        methods.add_method("show_console", |_lua, this, data: (String, String)| {
            check_validity(&this.latest_seq)?;
            let seq = CURRENT_SEQ.with(|s| *s.borrow());
            let _ = this.tx_ui.send_blocking(PluginUiEvent::ShowConsole {
                plugin_name: data.0,
                command: data.1,
                seq,
            });
            Ok(())
        });

        methods.add_method("glob", |_lua, this, pattern: String| {
            check_validity(&this.latest_seq)?;
            if let Ok(result) = glob::glob(&pattern) {
                let paths: Vec<String> = result
                    .flatten()
                    .map(|p| format!("{}", p.display()))
                    .collect();
                Ok(paths)
            } else {
                Ok(vec![])
            }
        });

        methods.add_method("exec", |_lua, this, cmd: String| {
            check_validity(&this.latest_seq)?;
            let _ = std::process::Command::new("sh").arg("-c").arg(cmd).spawn();
            Ok(())
        });

        methods.add_method("read", |_lua, this, cmd: String| {
            check_validity(&this.latest_seq)?;
            if let Ok(output) = std::process::Command::new("sh").arg("-c").arg(cmd).output() {
                if let Ok(stdout) = String::from_utf8(output.stdout) {
                    return Ok(stdout);
                }
            }
            Ok(String::new())
        });

        methods.add_method("json_to_lua", |lua, this, json_str: String| {
            check_validity(&this.latest_seq)?;
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&json_str) {
                return Ok(json_to_lua_value(lua, &value).unwrap_or(LuaValue::Nil));
            }
            Ok(LuaValue::Nil)
        });

        methods.add_method("close", |_lua, this, (): ()| {
            let _ = this.tx_ui.send_blocking(PluginUiEvent::Close);
            Ok(())
        });
    }
}

fn json_to_lua_value(lua: &Lua, value: &serde_json::Value) -> Result<LuaValue, LuaError> {
    match value {
        serde_json::Value::Null => Ok(LuaValue::Nil),
        serde_json::Value::Bool(b) => Ok(LuaValue::Boolean(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(LuaValue::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Ok(LuaValue::Number(f))
            } else {
                Ok(LuaValue::Nil)
            }
        }
        serde_json::Value::String(s) => Ok(LuaValue::String(lua.create_string(s)?)),
        serde_json::Value::Array(arr) => {
            let table = lua.create_table()?;
            for (i, v) in arr.iter().enumerate() {
                table.set(i + 1, json_to_lua_value(lua, v)?)?;
            }
            Ok(LuaValue::Table(table))
        }
        serde_json::Value::Object(obj) => {
            let table = lua.create_table()?;
            for (k, v) in obj {
                table.set(k.as_str(), json_to_lua_value(lua, v)?)?;
            }
            Ok(LuaValue::Table(table))
        }
    }
}

enum PluginWorkerMsg {
    Input { term: String, seq: u64 },
    Enter { term: String, seq: u64 },
    Activate { payload: String },
    Shutdown,
}

struct PluginHandle {
    info: Plugin,
    tx: Sender<PluginWorkerMsg>,
    latest_seq: Arc<AtomicU64>,
}

fn spawn_plugin_worker(
    filepath: PathBuf,
    config_dir: String,
    tx_ui: async_channel::Sender<PluginUiEvent>,
) -> Result<PluginHandle, String> {
    let mut f = std::fs::File::open(&filepath).map_err(|e| format!("{e}"))?;
    let mut file_content = String::new();
    f.read_to_string(&mut file_content)
        .map_err(|e| format!("{e}"))?;

    let (init_tx, init_rx) = mpsc::channel::<Result<Plugin, String>>();
    let (worker_tx, worker_rx) = mpsc::channel::<PluginWorkerMsg>();
    let latest_seq = Arc::new(AtomicU64::new(0));
    let worker_seq = latest_seq.clone();

    std::thread::spawn(move || {
        let lua = Lua::new();
        let hook_seq = worker_seq.clone();
        let _ = lua.set_hook(HookTriggers::EVERY_LINE, move |_lua, _debug| {
            check_validity(&hook_seq)
        });

        let _ = lua.globals().set(
            "seekr",
            SeekrGlobal {
                config_dir,
                tx_ui: tx_ui.clone(),
                latest_seq: worker_seq.clone(),
            },
        );

        let table = match lua.load(&file_content).eval::<LuaTable>() {
            Ok(t) => t,
            Err(e) => {
                let _ = init_tx.send(Err(format!("{e:?}")));
                return;
            }
        };

        let info = match Plugin::from_table(&table) {
            Ok(p) => p,
            Err(e) => {
                let _ = init_tx.send(Err(format!("{e:?}")));
                return;
            }
        };

        let on_input = table.raw_get::<LuaFunction>("onInput").ok();
        let on_enter = table.raw_get::<LuaFunction>("onEnter").ok();
        let on_activate = table.raw_get::<LuaFunction>("onActivate").ok();
        let on_startup = table.raw_get::<LuaFunction>("onStartup").ok();
        let on_exit = table.raw_get::<LuaFunction>("onExit").ok();

        let plugin_name = info.name.clone();
        let _ = init_tx.send(Ok(info));

        if let Some(startup) = on_startup {
            let _ = startup.call::<()>(());
        }

        while let Ok(mut msg) = worker_rx.recv() {
            // Coalesce queued Input messages so fast typing skips stale queries.
            if matches!(msg, PluginWorkerMsg::Input { .. }) {
                while let Ok(next) = worker_rx.try_recv() {
                    match next {
                        PluginWorkerMsg::Input { .. } => msg = next,
                        other => {
                            msg = other;
                            break;
                        }
                    }
                }
            }

            match msg {
                PluginWorkerMsg::Input { term, seq } => {
                    if seq < worker_seq.load(Ordering::Relaxed) {
                        continue;
                    }
                    if let Some(ref func) = on_input {
                        CURRENT_SEQ.with(|s| *s.borrow_mut() = seq);
                        let _ = tx_ui.send_blocking(PluginUiEvent::Processing {
                            plugin_name: plugin_name.clone(),
                            state: true,
                            seq,
                        });
                        let _ = func.call::<()>(term);
                        let _ = tx_ui.send_blocking(PluginUiEvent::Processing {
                            plugin_name: plugin_name.clone(),
                            state: false,
                            seq,
                        });
                    }
                }
                PluginWorkerMsg::Enter { term, seq } => {
                    if let Some(ref func) = on_enter {
                        CURRENT_SEQ.with(|s| *s.borrow_mut() = seq);
                        let _ = tx_ui.send_blocking(PluginUiEvent::Processing {
                            plugin_name: plugin_name.clone(),
                            state: true,
                            seq,
                        });
                        let _ = func.call::<()>(term);
                        let _ = tx_ui.send_blocking(PluginUiEvent::Processing {
                            plugin_name: plugin_name.clone(),
                            state: false,
                            seq,
                        });
                    }
                }
                PluginWorkerMsg::Activate { payload } => {
                    if let Some(ref func) = on_activate {
                        CURRENT_SEQ.with(|s| *s.borrow_mut() = 0);
                        let _ = func.call::<()>(payload);
                    }
                }
                PluginWorkerMsg::Shutdown => {
                    if let Some(exit) = on_exit {
                        let _ = exit.call::<()>(());
                    }
                    break;
                }
            }
        }
    });

    match init_rx.recv() {
        Ok(Ok(info)) => Ok(PluginHandle {
            info,
            tx: worker_tx,
            latest_seq,
        }),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(format!("Plugin worker init failed: {e}")),
    }
}

#[derive(Debug, Clone)]
pub enum MessageToPlugins {
    Term(String),
    Enter(String),
    Activate {
        plugin_name: String,
        payload: String,
    },
    Reload,
}

#[derive(Debug, Clone)]
pub enum PluginUiEvent {
    NewSearch(u64),
    Processing {
        plugin_name: String,
        state: bool,
        seq: u64,
    },
    ShowImageGrid {
        plugin_name: String,
        images: Vec<String>,
        subtitle: Option<String>,
        seq: u64,
    },
    ShowInfoBox {
        plugin_name: String,
        title: String,
        body: String,
        seq: u64,
    },
    ShowConsole {
        plugin_name: String,
        command: String,
        seq: u64,
    },
    Clear {
        plugin_name: String,
        seq: u64,
    },
    PluginsReloaded(Vec<Plugin>),
    Close,
}

pub struct PluginLoader {
    plugins: HashMap<String, PluginHandle>,
    config_dir: String,
    rx: Receiver<MessageToPlugins>,
    pub sx: Sender<MessageToPlugins>,
    pub tx_ui: async_channel::Sender<PluginUiEvent>,
    current_seq: u64,
}

impl PluginLoader {
    pub fn new(config_dir: &std::path::Path, tx_ui: async_channel::Sender<PluginUiEvent>) -> Self {
        let config_dir = config_dir.to_string_lossy().to_string();
        let (sx, rx) = mpsc::channel::<MessageToPlugins>();

        PluginLoader {
            plugins: HashMap::new(),
            config_dir,
            rx,
            sx,
            tx_ui,
            current_seq: 0,
        }
    }

    pub fn get_plugins(&self) -> Vec<Plugin> {
        self.plugins.values().map(|h| h.info.clone()).collect()
    }

    pub fn start(mut self) {
        while let Ok(msg) = self.rx.recv() {
            match msg {
                MessageToPlugins::Term(term) => {
                    self.current_seq += 1;
                    let _ = self
                        .tx_ui
                        .send_blocking(PluginUiEvent::NewSearch(self.current_seq));

                    for handle in self.plugins.values() {
                        if handle.info.has_input && handle.info.matches(&term) {
                            handle.latest_seq.store(self.current_seq, Ordering::Relaxed);
                            let _ = handle.tx.send(PluginWorkerMsg::Input {
                                term: term.clone(),
                                seq: self.current_seq,
                            });
                        }
                    }
                }
                MessageToPlugins::Enter(term) => {
                    self.current_seq += 1;
                    let _ = self
                        .tx_ui
                        .send_blocking(PluginUiEvent::NewSearch(self.current_seq));

                    for handle in self.plugins.values() {
                        if handle.info.has_enter && handle.info.matches(&term) {
                            handle.latest_seq.store(self.current_seq, Ordering::Relaxed);
                            let _ = handle.tx.send(PluginWorkerMsg::Enter {
                                term: term.clone(),
                                seq: self.current_seq,
                            });
                        }
                    }
                }
                MessageToPlugins::Activate {
                    plugin_name,
                    payload,
                } => {
                    if let Some(handle) = self.plugins.get(&plugin_name) {
                        let _ = handle.tx.send(PluginWorkerMsg::Activate { payload });
                    }
                }
                MessageToPlugins::Reload => {
                    self.reload();
                }
            }
        }
    }

    fn reload(&mut self) {
        info!("Reloading plugins...");
        for (_, handle) in self.plugins.drain() {
            let _ = handle.tx.send(PluginWorkerMsg::Shutdown);
        }
        self.lookup();
        let _ = self
            .tx_ui
            .send_blocking(PluginUiEvent::PluginsReloaded(self.get_plugins()));
    }

    fn load(&mut self, filepath: PathBuf) {
        if filepath.extension().is_some_and(|ext| ext == "lua") {
            match spawn_plugin_worker(filepath.clone(), self.config_dir.clone(), self.tx_ui.clone())
            {
                Ok(handle) => {
                    let name = handle.info.name.clone();
                    if self.plugins.contains_key(&name) {
                        warn!(
                            "A plugin named ({}) has already been loaded from ({})",
                            name,
                            filepath.display()
                        );
                        let _ = handle.tx.send(PluginWorkerMsg::Shutdown);
                    } else {
                        self.plugins.insert(name, handle);
                    }
                }
                Err(e) => {
                    error!("Failed to load plugin {}: {}", filepath.display(), e);
                }
            }
        }
    }

    pub fn lookup(&mut self) {
        let config_dir = std::path::Path::new(&self.config_dir);
        let start = std::time::Instant::now();
        let plugins_dir = config_dir.join("plugins");
        if plugins_dir.exists() && plugins_dir.is_dir() {
            if let Ok(files_path) = std::fs::read_dir(plugins_dir) {
                for entry in files_path.flatten() {
                    let p = entry.path();
                    if p.is_file() {
                        self.load(p);
                    }
                }
            }
        }

        let elapsed = start.elapsed();
        debug!("{} plugin(s) loaded in {elapsed:?}", self.plugins.len());
    }
}
