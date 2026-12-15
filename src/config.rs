use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const APP_DIR_NAME: &str = "quick-zh-en";
const CONFIG_FILE_NAME: &str = "config.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnlineProvider {
    #[default]
    BuiltinFree,
    Mymemory,
    Deepl,
    GoogleCloud,
    Gemini,
    OpenaiCompat,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkey: String,
    pub auto_start: bool,
    pub auto_paste: bool,
    pub online_enabled: bool,
    pub sort_by_frequency: bool,
    pub idle_unload_secs: u64,
    pub online_provider: OnlineProvider,
    pub online_api_key: String,
    pub online_api_base_url: String,
    pub online_api_model: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".to_string(),
            auto_start: true,
            auto_paste: true,
            online_enabled: true,
            sort_by_frequency: true,
            idle_unload_secs: 180,
            online_provider: OnlineProvider::BuiltinFree,
            online_api_key: String::new(),
            online_api_base_url: String::new(),
            online_api_model: String::new(),
        }
    }
}

impl Config {
    /// Returns `%APPDATA%\quick-zh-en\config.json` (or fallback under `%USERPROFILE%` if unset).
    pub fn config_path() -> Result<PathBuf, String> {
        config_path_from_env(
            std::env::var_os("APPDATA"),
            std::env::var_os("USERPROFILE"),
        )
    }

    /// Loads configuration from disk. Returns `(Config, is_first_run)`.
    /// If the config file does not exist yet, returns `(Config::default(), true)`.
    pub fn load() -> (Config, bool) {
        match Self::config_path() {
            Ok(path) => Self::load_from_path(&path),
            Err(_) => (Config::default(), true),
        }
    }

    /// Saves configuration to `%APPDATA%\quick-zh-en\config.json`, creating parent directories.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path()?;
        self.save_to_path(&path)
    }

    fn load_from_path(path: &Path) -> (Config, bool) {
        if !path.exists() {
            return (Config::default(), true);
        }
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Config>(&raw) {
                Ok(cfg) => (cfg, false),
                Err(_) => (Config::default(), false),
            },
            Err(_) => (Config::default(), false),
        }
    }

    fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config directory: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(path, json).map_err(|e| format!("Failed to write config file: {e}"))
    }
}

fn config_path_from_env(
    appdata: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    if let Some(dir) = appdata.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join(APP_DIR_NAME).join(CONFIG_FILE_NAME));
    }
    if let Some(profile) = userprofile.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(profile)
            .join("AppData")
            .join("Roaming")
            .join(APP_DIR_NAME)
            .join(CONFIG_FILE_NAME));
    }
    Err("Neither APPDATA nor USERPROFILE environment variable is set".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values_match_spec() {
        let cfg = Config::default();
        assert_eq!(cfg.hotkey, "Alt+Space");
        assert!(cfg.auto_start);
        assert!(cfg.auto_paste);
        assert!(cfg.online_enabled);
        assert!(cfg.sort_by_frequency);
        assert_eq!(cfg.idle_unload_secs, 180);
        assert_eq!(cfg.online_provider, OnlineProvider::BuiltinFree);
        assert!(cfg.online_api_key.is_empty());
        assert!(cfg.online_api_base_url.is_empty());
        assert!(cfg.online_api_model.is_empty());
    }

    #[test]
    fn partial_json_fills_missing_fields_with_defaults() {
        let parsed: Config = serde_json::from_str(r#"{"hotkey":"Ctrl+Alt+T"}"#).unwrap();
        assert_eq!(parsed.hotkey, "Ctrl+Alt+T");
        assert!(parsed.auto_start);
        assert!(parsed.auto_paste);
        assert!(parsed.online_enabled);
        assert!(parsed.sort_by_frequency);
        assert_eq!(parsed.idle_unload_secs, 180);
        assert_eq!(parsed.online_provider, OnlineProvider::BuiltinFree);
        assert!(parsed.online_api_key.is_empty());
        assert!(parsed.online_api_base_url.is_empty());
        assert!(parsed.online_api_model.is_empty());
    }

    #[test]
    fn legacy_v26_1215_4_config_deserializes_with_builtin_free() {
        let legacy_json = r#"{
            "hotkey": "Alt+Q",
            "auto_start": false,
            "auto_paste": true,
            "online_enabled": true,
            "sort_by_frequency": true,
            "idle_unload_secs": 300
        }"#;
        let parsed: Config = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.hotkey, "Alt+Q");
        assert!(!parsed.auto_start);
        assert_eq!(parsed.idle_unload_secs, 300);
        assert_eq!(parsed.online_provider, OnlineProvider::BuiltinFree);
        assert!(parsed.online_api_key.is_empty());
        assert!(parsed.online_api_base_url.is_empty());
        assert!(parsed.online_api_model.is_empty());
    }

    #[test]
    fn gemini_provider_serializes_and_deserializes_cleanly() {
        let cfg = Config {
            online_provider: OnlineProvider::Gemini,
            online_api_key: "AIza-test".to_string(),
            online_api_model: "gemini-3-flash-preview".to_string(),
            ..Config::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains(r#""online_provider":"gemini""#));
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "quick-zh-en-cfg-test-{}",
            std::process::id()
        ));
        let path = dir.join("config.json");
        let _ = fs::remove_dir_all(&dir);

        let (initial, first_run) = Config::load_from_path(&path);
        assert!(first_run);
        assert_eq!(initial, Config::default());

        let custom = Config {
            hotkey: "Ctrl+Shift+Space".to_string(),
            auto_start: false,
            auto_paste: false,
            online_enabled: false,
            sort_by_frequency: false,
            idle_unload_secs: 300,
            online_provider: OnlineProvider::OpenaiCompat,
            online_api_key: "sk-test-123".to_string(),
            online_api_base_url: "https://api.openai.com/v1".to_string(),
            online_api_model: "gpt-4o-mini".to_string(),
        };
        custom.save_to_path(&path).unwrap();

        let (loaded, second_run) = Config::load_from_path(&path);
        assert!(!second_run);
        assert_eq!(loaded, custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_appdata_path_cleanly() {
        let path = config_path_from_env(
            Some(std::ffi::OsString::from(r"C:\Users\Alice\AppData\Roaming")),
            None,
        )
        .unwrap();
        assert_eq!(
            path,
            PathBuf::from(r"C:\Users\Alice\AppData\Roaming\quick-zh-en\config.json")
        );
    }
}
