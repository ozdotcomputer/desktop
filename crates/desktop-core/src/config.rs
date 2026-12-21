//! The app's settings file, `config.json` in the platform config dir. It holds
//! no secrets: the device token is in the keychain.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable naming another config dir, for development.
pub const CONFIG_DIR_ENV: &str = "OZ_DESKTOP_CONFIG_DIR";

/// Everything the app remembers between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The gateway this app signs in at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    /// Set once this computer is paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<PairedDevice>,
}

/// The runtime this computer is paired with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    /// Where the device wire lives.
    pub device_base_url: String,
    pub runtime_id: String,
    /// The device's identity on the runtime.
    pub hostname: String,
    /// The name the member gave this computer.
    pub name: String,
    /// The runtime's id for this device. Learned from the first heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// Reads and writes one config file.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> ConfigStore {
        ConfigStore { path: path.into() }
    }

    /// `config.json` under the platform config dir: `~/.config/oz-desktop` on
    /// Linux, `~/Library/Application Support/computer.oz.oz-desktop` on macOS.
    /// [`CONFIG_DIR_ENV`] replaces the dir, for development.
    pub fn default_location() -> Option<ConfigStore> {
        if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|d| !d.is_empty()) {
            return Some(ConfigStore::new(PathBuf::from(dir).join("config.json")));
        }
        directories::ProjectDirs::from("computer", "oz", "oz-desktop")
            .map(|dirs| ConfigStore::new(dirs.config_dir().join("config.json")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved config, or the default when there is no file yet.
    pub fn load(&self) -> io::Result<Config> {
        match std::fs::read(&self.path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes the whole config. A crash mid-write leaves the old file whole.
    pub fn save(&self, config: &Config) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let raw = serde_json::to_vec_pretty(config).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// Loads, changes and saves in one step.
    pub fn update(&self, change: impl FnOnce(&mut Config)) -> io::Result<Config> {
        let mut config = self.load()?;
        change(&mut config);
        self.save(&config)?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> ConfigStore {
        let dir =
            std::env::temp_dir().join(format!("oz-desktop-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        ConfigStore::new(dir.join("nested").join("config.json"))
    }

    #[test]
    fn missing_file_is_default_and_round_trips() {
        let store = temp_store("round-trip");
        assert_eq!(store.load().unwrap(), Config::default());
        let config = Config {
            server_url: Some("https://gateway.example.test".into()),
            device: Some(PairedDevice {
                device_base_url: "https://runtime.example.test".into(),
                runtime_id: "runtime-test-1".into(),
                hostname: "test-host".into(),
                name: "Test laptop".into(),
                device_id: None,
            }),
        };
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap(), config);
        let cleared = store.update(|c| c.device = None).unwrap();
        assert_eq!(cleared.device, None);
        assert_eq!(store.load().unwrap().device, None);
    }
}
