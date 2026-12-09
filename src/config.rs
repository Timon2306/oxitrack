//! User-supplied Telegram API keys (`api_id` and `api_hash`) and app settings.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const KEYS_FILE: &str = "config.json";
const SETTINGS_FILE: &str = "settings.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeys {
    pub api_id: i32,
    pub api_hash: String,
}

impl ApiKeys {
    pub fn parse(api_id: i32, api_hash: &str) -> Option<Self> {
        let api_hash = api_hash.trim().to_ascii_lowercase();
        let hash_ok = api_hash.len() == 32 && api_hash.bytes().all(|b| b.is_ascii_hexdigit());
        (api_id > 0 && hash_ok).then_some(Self { api_id, api_hash })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ConfigFile {
    #[serde(flatten)]
    keys: Option<ApiKeys>,
}

fn keys_path(dir: &Path) -> PathBuf {
    dir.join(KEYS_FILE)
}

pub fn load_keys(dir: &Path) -> Option<ApiKeys> {
    let raw = fs::read(keys_path(dir)).ok()?;
    let file: ConfigFile = serde_json::from_slice(&raw).ok()?;
    file.keys
        .and_then(|keys| ApiKeys::parse(keys.api_id, &keys.api_hash))
}

pub fn save_keys(dir: &Path, keys: &ApiKeys) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let file = ConfigFile {
        keys: Some(keys.clone()),
    };
    let raw = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    let path = keys_path(dir);
    fs::write(&path, raw)?;
    restrict_to_owner(&path)
}

pub fn clear_keys(dir: &Path) -> io::Result<()> {
    match fs::remove_file(keys_path(dir)) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default = "default_true")]
    pub notifications: bool,
    #[serde(default = "default_true")]
    pub notify_sound: bool,
    #[serde(default)]
    pub minimize_to_tray: bool,
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
}

fn default_true() -> bool {
    true
}

fn default_poll_secs() -> u64 {
    45
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: String::new(),
            autostart: false,
            notifications: true,
            notify_sound: true,
            minimize_to_tray: true,
            poll_interval_secs: default_poll_secs(),
        }
    }
}

impl AppSettings {
    pub fn load(dir: &Path) -> Self {
        let Ok(raw) = fs::read(dir.join(SETTINGS_FILE)) else {
            return Self::default();
        };
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        let _ = fs::create_dir_all(dir);
        if let Ok(raw) = serde_json::to_vec_pretty(self) {
            let _ = fs::write(dir.join(SETTINGS_FILE), raw);
        }
    }
}

#[cfg(unix)]
pub(crate) fn restrict_to_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub(crate) fn restrict_to_owner(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_validates_shape() {
        let hash = "0123456789abcdef0123456789ABCDEF";
        let keys = ApiKeys::parse(12345, &format!("  {hash} ")).expect("valid keys");
        assert_eq!(keys.api_hash, hash.to_ascii_lowercase());
        assert!(ApiKeys::parse(0, hash).is_none());
        assert!(ApiKeys::parse(1, "abc").is_none());
    }
}
