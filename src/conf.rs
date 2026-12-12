use rust_i18n::t;
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
};
use tracing::{debug, warn};

#[cfg(debug_assertions)]
pub const APP_ID: &str = "dev.luxluth.seekr_debug";
#[cfg(not(debug_assertions))]
pub const APP_ID: &str = "dev.luxluth.seekr";
pub const DEFAULT_CONFIG: &str = include_str!("./default.conf");

pub const DEFAULT_CSS: &str = include_str!("./style.css");
pub const LUA_STUB: &str = include_str!("../plugins/seekr.lua");

#[derive(Clone, Debug)]
pub struct MacroDef(pub MacroName, pub String);

impl MacroDef {
    /// Builds the `sh -c` command for this macro. `{ENTRY}` and `{CONFIG_DIR}` are
    /// passed through environment variables so the user's input is never
    /// interpreted by the shell.
    pub fn command(&self, entry_text: &str, config_dir: &std::path::Path) -> std::process::Command {
        let command = &self.1;
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c");
        if command.trim() == "{ENTRY}" {
            cmd.arg(entry_text);
        } else {
            let shell_cmd = command
                .replace("\"{ENTRY}\"", "\"$SEEKR_ENTRY\"")
                .replace("'{ENTRY}'", "\"$SEEKR_ENTRY\"")
                .replace("{ENTRY}", "\"$SEEKR_ENTRY\"")
                .replace("\"{CONFIG_DIR}\"", "\"$SEEKR_CONFIG_DIR\"")
                .replace("'{CONFIG_DIR}'", "\"$SEEKR_CONFIG_DIR\"")
                .replace("{CONFIG_DIR}", "\"$SEEKR_CONFIG_DIR\"");
            cmd.arg(shell_cmd).env("SEEKR_ENTRY", entry_text);
        }
        cmd.env("SEEKR_CONFIG_DIR", config_dir.to_string_lossy().as_ref());
        cmd
    }
}

#[derive(Clone, Debug)]
pub struct MacroName {
    pub invoke_name: String,
    pub display_name: String,
}

impl MacroName {
    pub fn parse(macro_key: &str) -> Self {
        if macro_key.contains('|') {
            let (l, r) = macro_key.split_once('|').unwrap();
            Self {
                invoke_name: l.trim().to_string(),
                display_name: r.trim().to_string(),
            }
        } else {
            Self {
                invoke_name: macro_key.trim().to_string(),
                display_name: macro_key.trim().to_string(),
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct GeneralConf {
    pub theme: String,
    pub terminal: String,
    pub args: Vec<String>,
    pub search_placeholder: String,
    pub date_format: String,
}

#[derive(Clone, Debug)]
pub struct FileIndexerConf {
    pub exclude_directories: Vec<String>,
    pub include_directories: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LayerShellConf {
    pub active: bool,
    pub top: i32,
    pub left: i32,
}

impl Default for LayerShellConf {
    fn default() -> Self {
        Self {
            active: false,
            top: 50,
            left: -1,
        }
    }
}

impl Default for FileIndexerConf {
    fn default() -> Self {
        Self {
            exclude_directories: vec![],
            include_directories: vec![],
        }
    }
}

impl Default for GeneralConf {
    fn default() -> Self {
        GeneralConf {
            theme: "Adwaita".to_string(),
            terminal: "kitty".to_string(),
            args: vec!["-e".to_string()],
            search_placeholder: t!("search_placeholder").to_string(),
            date_format: "%d/%m/%Y %H:%M".to_string(),
        }
    }
}

pub type MacroMap = HashMap<String, MacroDef>;

#[derive(Default, Clone, Debug)]
pub struct Config {
    pub general: GeneralConf,
    pub file_indexer: FileIndexerConf,
    pub css: String,
    pub macros: MacroMap,
    pub config_dir: PathBuf,
    #[allow(dead_code)]
    pub gtk_layer_shell_conf: LayerShellConf,
    #[allow(dead_code)]
    pub is_wayland: bool,
}

#[derive(PartialEq, Eq)]
enum ParsingState {
    General,
    FileIndexer,
    Macros,
    GtkLayerShell,
    NotSet,
}

impl Config {
    pub fn get_conf(
        conf_path: &PathBuf,
    ) -> (GeneralConf, MacroMap, LayerShellConf, FileIndexerConf) {
        let mut general = GeneralConf::default();
        let mut file_indexer = FileIndexerConf::default();
        let mut macros: MacroMap = MacroMap::new();
        let mut gtk_layer_shell_conf = LayerShellConf::default();
        if let Ok(mut f) = std::fs::File::open(conf_path) {
            let mut data = String::new();
            let _ = f.read_to_string(&mut data);
            let mut state: ParsingState = ParsingState::NotSet;

            for (line, item) in ini_roundtrip::Parser::new(&data).enumerate() {
                match item {
                    ini_roundtrip::Item::Error(e) => {
                        warn!("{}:{line}: {e}", conf_path.display());
                    }
                    ini_roundtrip::Item::Section {
                        name: "general", ..
                    } => {
                        state = ParsingState::General;
                    }
                    ini_roundtrip::Item::Section {
                        name: "file-indexer",
                        ..
                    } => {
                        state = ParsingState::FileIndexer;
                    }
                    ini_roundtrip::Item::Section {
                        name: "gtk-layer-shell",
                        ..
                    } => {
                        state = ParsingState::GtkLayerShell;
                    }
                    ini_roundtrip::Item::Section { name: "macros", .. } => {
                        state = ParsingState::Macros;
                    }
                    ini_roundtrip::Item::Property {
                        key: "active", val, ..
                    } => {
                        if state == ParsingState::GtkLayerShell && val.is_some() {
                            gtk_layer_shell_conf.active = val.unwrap().trim() == "true";
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "top", val, ..
                    } => {
                        if state == ParsingState::GtkLayerShell && val.is_some() {
                            gtk_layer_shell_conf.top = val.unwrap().parse().unwrap_or(50);
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "left", val, ..
                    } => {
                        if state == ParsingState::GtkLayerShell && val.is_some() {
                            gtk_layer_shell_conf.left = val.unwrap().parse().unwrap_or(-1);
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "theme", val, ..
                    } => {
                        if state == ParsingState::General && val.is_some() {
                            general.theme = val.unwrap().trim().to_string();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "date_format",
                        val,
                        ..
                    } => {
                        if state == ParsingState::General && val.is_some() {
                            general.date_format = val.unwrap().trim().to_string();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "terminal",
                        val,
                        ..
                    } => {
                        if state == ParsingState::General && val.is_some() {
                            general.terminal = val.unwrap().trim().to_string();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "args", val, ..
                    } => {
                        if state == ParsingState::General && val.is_some() {
                            general.args = val
                                .unwrap()
                                .trim()
                                .split(' ')
                                .map(|x| x.to_string())
                                .collect();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "search_placeholder",
                        val,
                        ..
                    } => {
                        if state == ParsingState::General && val.is_some() {
                            general.search_placeholder = val.unwrap().to_string();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "exclude_directories",
                        val,
                        ..
                    } => {
                        if state == ParsingState::FileIndexer && val.is_some() {
                            file_indexer.exclude_directories = val
                                .unwrap()
                                .trim()
                                .split(',')
                                .map(|x| x.trim().to_string())
                                .collect();
                        }
                    }
                    ini_roundtrip::Item::Property {
                        key: "include_directories",
                        val,
                        ..
                    } => {
                        if state == ParsingState::FileIndexer && val.is_some() {
                            file_indexer.include_directories = val
                                .unwrap()
                                .trim()
                                .split(',')
                                .map(|x| x.trim().to_string())
                                .collect();
                        }
                    }

                    ini_roundtrip::Item::Property { key, val, .. } => {
                        if state == ParsingState::Macros && val.is_some() {
                            let macro_name = MacroName::parse(&key);
                            let invoke_name = macro_name.invoke_name.clone();
                            let r#macro = MacroDef(macro_name, val.unwrap().to_string());
                            macros.insert(invoke_name, r#macro);
                        }
                    }
                    _ => {}
                }
            }
        }
        return (general, macros, gtk_layer_shell_conf, file_indexer);
    }

    pub fn parse(path: std::path::PathBuf) -> Self {
        let mut css = DEFAULT_CSS.to_string();
        let config_dir = path.parent().unwrap().to_path_buf();
        let css_path = path.parent().unwrap().join("style.css");
        if css_path.exists() {
            if let Ok(mut f) = std::fs::File::open(&css_path) {
                css = String::new();
                let _ = f.read_to_string(&mut css);
            }
        } else {
            if let Ok(mut f) = std::fs::File::create(&css_path) {
                let _ = f.write(DEFAULT_CSS.as_bytes());
            }
        }

        let (general, macros, gtk_layer_shell_conf, file_indexer) = Self::get_conf(&path);
        debug!("{} macro(s) loaded", macros.len());

        return Self {
            general,
            file_indexer,
            css,
            macros,
            config_dir,
            gtk_layer_shell_conf,
            is_wayland: std::env::var("XDG_SESSION_TYPE")
                .unwrap_or("x11".to_string())
                .to_lowercase()
                == "wayland",
        };
    }
}

pub fn init_config_dir() -> std::path::PathBuf {
    let raw_path = std::env::var("XDG_CONFIG_HOME")
        .unwrap_or(format!("{}/.config", std::env::var("HOME").unwrap()));
    let base_dir = std::path::Path::new(&raw_path);
    let config_dir = base_dir.join("seekr/");

    if !config_dir.exists() {
        let _ = std::fs::create_dir_all(&config_dir);
    }

    let config_file = config_dir.join("default.conf");
    let seekr_file = config_dir.join("seekr.lua");

    if !config_file.exists() {
        if let Ok(mut f) = std::fs::File::create(&config_file) {
            let _ = f.write(
                DEFAULT_CONFIG
                    .replace("%PLACEHOLDER%", &t!("search_placeholder").to_string())
                    .as_bytes(),
            );
        }
    }

    if !seekr_file.exists() {
        if let Ok(mut f) = std::fs::File::create(&seekr_file) {
            let _ = f.write(LUA_STUB.as_bytes());
        }
    }

    return config_file;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_macro_name_parse() {
        let with_display = MacroName::parse("ddg | DuckDuckGo");
        assert_eq!(with_display.invoke_name, "ddg");
        assert_eq!(with_display.display_name, "DuckDuckGo");

        let plain = MacroName::parse("google");
        assert_eq!(plain.invoke_name, "google");
        assert_eq!(plain.display_name, "google");
    }

    fn macro_def(command: &str) -> MacroDef {
        MacroDef(MacroName::parse("m"), command.to_string())
    }

    fn args_and_env(cmd: &std::process::Command) -> (Vec<String>, Vec<(String, String)>) {
        let args = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let mut envs: Vec<(String, String)> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        envs.sort();
        (args, envs)
    }

    #[test]
    fn test_macro_command_escapes_entry_through_env() {
        let cmd = macro_def("xdg-open https://ddg.gg/?q={ENTRY}")
            .command("a'; rm -rf ~ #", std::path::Path::new("/cfg"));
        let (args, envs) = args_and_env(&cmd);
        assert_eq!(
            args,
            vec!["-c", "xdg-open https://ddg.gg/?q=\"$SEEKR_ENTRY\""]
        );
        assert_eq!(
            envs,
            vec![
                ("SEEKR_CONFIG_DIR".into(), "/cfg".into()),
                ("SEEKR_ENTRY".into(), "a'; rm -rf ~ #".into()),
            ]
        );
    }

    #[test]
    fn test_macro_command_normalizes_quoted_placeholders() {
        let cmd = macro_def("run '{ENTRY}' \"{CONFIG_DIR}\" {CONFIG_DIR}")
            .command("x", std::path::Path::new("/cfg"));
        let (args, _) = args_and_env(&cmd);
        assert_eq!(
            args[1],
            "run \"$SEEKR_ENTRY\" \"$SEEKR_CONFIG_DIR\" \"$SEEKR_CONFIG_DIR\""
        );
    }

    #[test]
    fn test_macro_command_bare_entry_runs_entry() {
        let cmd = macro_def(" {ENTRY} ").command("ls -la", std::path::Path::new("/cfg"));
        let (args, envs) = args_and_env(&cmd);
        assert_eq!(args, vec!["-c", "ls -la"]);
        assert_eq!(envs, vec![("SEEKR_CONFIG_DIR".into(), "/cfg".into())]);
    }

    #[test]
    fn test_config_get_conf_parses_sections() {
        let tmp = std::env::temp_dir().join("seekr_test_conf.conf");
        std::fs::write(
            &tmp,
            r#"
[general]
terminal = ghostty
args = -e --title=seekr
theme = WhiteSur

[file-indexer]
include_directories = /tmp/a, /tmp/b
exclude_directories = cache, tmp

[gtk-layer-shell]
active = true
top = 20
left = 10

[macros]
ddg|DuckDuckGo = xdg-open https://duckduckgo.com/?q={ENTRY}
"#,
        )
        .unwrap();

        let (general, macros, layer, indexer) = Config::get_conf(&tmp);
        assert_eq!(general.terminal, "ghostty");
        assert_eq!(general.args, vec!["-e", "--title=seekr"]);
        assert_eq!(general.theme, "WhiteSur");
        assert_eq!(indexer.include_directories, vec!["/tmp/a", "/tmp/b"]);
        assert_eq!(indexer.exclude_directories, vec!["cache", "tmp"]);
        assert!(layer.active);
        assert_eq!(layer.top, 20);
        assert_eq!(layer.left, 10);
        assert_eq!(macros.get("ddg").unwrap().0.display_name, "DuckDuckGo");

        let _ = std::fs::remove_file(&tmp);
    }
}
