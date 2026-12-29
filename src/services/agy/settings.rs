//! Persistent Antigravity CLI settings (`~/.gemini/antigravity-cli/settings.json`) and
//! Zeod-side AGY launch options. Preserves unknown JSON keys on write.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::services::atomic_file;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgySettings {
    pub(crate) path: PathBuf,
    pub(crate) project_settings_exists: bool,
    pub(crate) sandbox_enabled: bool,
    pub(crate) default_mode: String,
    pub(crate) allow_rules: Vec<String>,
    pub(crate) ask_rules: Vec<String>,
    pub(crate) deny_rules: Vec<String>,
    pub(crate) additional_dirs: Vec<PathBuf>,
    pub(crate) skip_permissions: bool,
}

impl Default for AgySettings {
    fn default() -> Self {
        Self {
            path: cli_settings_path(),
            project_settings_exists: false,
            sandbox_enabled: true,
            default_mode: "auto".into(),
            allow_rules: Vec::new(),
            ask_rules: Vec::new(),
            deny_rules: Vec::new(),
            additional_dirs: Vec::new(),
            skip_permissions: false,
        }
    }
}

pub(crate) fn cli_settings_path() -> PathBuf {
    home_dir()
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json")
}

fn home_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn load(workspace: &Path) -> Result<AgySettings, String> {
    load_from(&cli_settings_path(), workspace)
}

pub(crate) fn load_from(path: &Path, workspace: &Path) -> Result<AgySettings, String> {
    let project_settings_exists = workspace.join(".gemini").join("settings.json").is_file();
    let mut settings = AgySettings {
        path: path.to_path_buf(),
        project_settings_exists,
        ..AgySettings::default()
    };

    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(settings),
        Err(e) => return Err(format!("Could not read Antigravity settings: {e}")),
    };

    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "Antigravity settings.json contains invalid JSON.".to_owned())?;
    let Some(root) = value.as_object() else {
        return Ok(settings);
    };

    if let Some(sandbox) = root.get("sandbox") {
        if let Some(enabled) = sandbox.as_bool() {
            settings.sandbox_enabled = enabled;
        } else if let Some(enabled) = sandbox.get("enabled").and_then(Value::as_bool) {
            settings.sandbox_enabled = enabled;
        }
    }

    if let Some(mode) = root
        .get("defaultMode")
        .or_else(|| root.get("mode"))
        .and_then(Value::as_str)
    {
        settings.default_mode = mode.to_owned();
    }

    if let Some(perms) = root.get("permissions").and_then(Value::as_object) {
        settings.allow_rules = read_string_list(perms.get("allow"));
        settings.ask_rules = read_string_list(perms.get("ask"));
        settings.deny_rules = read_string_list(perms.get("deny"));
    }

    if let Some(dirs) = root
        .get("additionalDirectories")
        .or_else(|| root.get("additional_directories"))
    {
        settings.additional_dirs = read_string_list(Some(dirs))
            .into_iter()
            .map(PathBuf::from)
            .collect();
    }

    Ok(settings)
}

pub(crate) fn save(settings: &AgySettings) -> Result<(), String> {
    save_to(&settings.path, settings)
}

pub(crate) fn save_to(path: &Path, settings: &AgySettings) -> Result<(), String> {
    let mut root: Map<String, Value> = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("Could not read existing settings.json: {e}")),
    };

    // Preserve any existing sandbox sub-fields if sandbox is already an object.
    match root.get_mut("sandbox") {
        Some(Value::Object(obj)) => {
            obj.insert("enabled".into(), Value::Bool(settings.sandbox_enabled));
        }
        _ => {
            let mut obj = Map::new();
            obj.insert("enabled".into(), Value::Bool(settings.sandbox_enabled));
            root.insert("sandbox".into(), Value::Object(obj));
        }
    }

    let perms = root
        .entry("permissions")
        .or_insert_with(|| Value::Object(Map::new()));
    if !perms.is_object() {
        *perms = Value::Object(Map::new());
    }
    if let Some(map) = perms.as_object_mut() {
        write_string_list(map, "allow", &settings.allow_rules);
        write_string_list(map, "ask", &settings.ask_rules);
        write_string_list(map, "deny", &settings.deny_rules);
    }

    if settings.additional_dirs.is_empty() {
        root.remove("additionalDirectories");
    } else {
        root.insert(
            "additionalDirectories".into(),
            Value::Array(
                settings
                    .additional_dirs
                    .iter()
                    .map(|p| Value::String(p.to_string_lossy().into_owned()))
                    .collect(),
            ),
        );
    }

    let bytes = serde_json::to_vec_pretty(&Value::Object(root))
        .map_err(|e| format!("Could not serialize settings: {e}"))?;
    atomic_file::write(path, &bytes)
        .map_err(|e| format!("Could not save Antigravity settings: {e}"))
}

fn read_string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn write_string_list(map: &mut Map<String, Value>, key: &str, items: &[String]) {
    if items.is_empty() {
        map.remove(key);
    } else {
        map.insert(
            key.into(),
            Value::Array(items.iter().cloned().map(Value::String).collect()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    #[test]
    fn settings_roundtrip_preserves_unknown_keys() {
        let dir = TestDir::new("agy-settings");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{
                "theme": "warm-dark",
                "sandbox": { "enabled": false, "network": { "allowLocalBinding": true } },
                "permissions": { "deny": ["command(rm -rf *)"] }
            }"#,
        )
        .unwrap();

        let mut loaded = load_from(&path, &dir.0).unwrap();
        assert!(!loaded.sandbox_enabled);
        assert_eq!(loaded.deny_rules, vec!["command(rm -rf *)"]);

        loaded.sandbox_enabled = true;
        loaded.allow_rules.push("command(cargo test)".into());
        save_to(&path, &loaded).unwrap();

        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["theme"], "warm-dark");
        assert_eq!(raw["sandbox"]["enabled"], true);
        assert_eq!(raw["sandbox"]["network"]["allowLocalBinding"], true);
        assert_eq!(raw["permissions"]["allow"][0], "command(cargo test)");
        assert_eq!(raw["permissions"]["deny"][0], "command(rm -rf *)");
    }
}
