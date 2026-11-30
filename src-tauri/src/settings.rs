//! User settings, persisted as JSON in the app config directory.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AccessMode {
    #[default]
    Open,
    OnscreenCode,
    Password,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Resolution {
    #[serde(rename = "720p")]
    P720,
    #[default]
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "2160p")]
    P2160,
}

impl Resolution {
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Resolution::P720 => (1280, 720),
            Resolution::P1080 => (1920, 1080),
            Resolution::P1440 => (2560, 1440),
            Resolution::P2160 => (3840, 2160),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub receiver_name: String,
    pub access_mode: AccessMode,
    pub password: String,
    pub resolution: Resolution,
    pub max_fps: u32,
    pub fullscreen_on_connect: bool,
    pub play_audio: bool,
    /// Output device ID; `None` = Windows default device.
    pub audio_device: Option<String>,
    pub auto_update: bool,
    pub autostart: bool,
}

pub const MAX_NAME_BYTES: usize = 48;

pub fn default_receiver_name() -> String {
    match std::env::var("COMPUTERNAME") {
        Ok(host) if !host.trim().is_empty() => format!("TeazPlay ({})", host.trim()),
        _ => "TeazPlay".to_string(),
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            receiver_name: default_receiver_name(),
            access_mode: AccessMode::Open,
            password: String::new(),
            resolution: Resolution::P1080,
            max_fps: 60,
            fullscreen_on_connect: false,
            play_audio: true,
            audio_device: None,
            auto_update: true,
            autostart: false,
        }
    }
}

impl Settings {
    /// Normalizes and validates user input.
    pub fn validate(&mut self) -> Result<(), String> {
        self.receiver_name = self
            .receiver_name
            .chars()
            .filter(|c| !c.is_control() && *c != '.')
            .collect::<String>()
            .trim()
            .to_string();
        if self.receiver_name.is_empty() {
            return Err("Please enter a receiver name.".into());
        }
        if self.receiver_name.len() > MAX_NAME_BYTES {
            return Err(format!(
                "The receiver name is too long (max. {MAX_NAME_BYTES} characters)."
            ));
        }
        if self.access_mode == AccessMode::Password && self.password.trim().is_empty() {
            return Err("Please enter a password or choose another access mode.".into());
        }
        if self.max_fps != 30 && self.max_fps != 60 {
            self.max_fps = 60;
        }
        Ok(())
    }

    /// Whether a change from `old` requires re-advertising / restarting the receiver.
    pub fn receiver_changed(&self, old: &Settings) -> bool {
        self.receiver_name != old.receiver_name
            || self.access_mode != old.access_mode
            || (self.access_mode == AccessMode::Password && self.password != old.password)
            || self.resolution != old.resolution
            || self.max_fps != old.max_fps
    }
}

pub struct SettingsStore {
    path: PathBuf,
    inner: RwLock<Settings>,
}

impl SettingsStore {
    pub fn file_path(dir: &Path) -> PathBuf {
        dir.join("settings.json")
    }

    pub fn load(dir: &Path) -> Self {
        let path = Self::file_path(dir);
        let settings = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| match serde_json::from_str::<Settings>(&s) {
                Ok(v) => Some(v),
                Err(e) => {
                    log::warn!("ignoring invalid settings file: {e}");
                    None
                }
            })
            .map(|mut s| {
                if s.validate().is_err() {
                    log::warn!("settings failed validation, using defaults where needed");
                    if s.receiver_name.is_empty() {
                        s.receiver_name = default_receiver_name();
                    }
                    if s.access_mode == AccessMode::Password && s.password.is_empty() {
                        s.access_mode = AccessMode::Open;
                    }
                }
                s
            })
            .unwrap_or_default();
        Self {
            path,
            inner: RwLock::new(settings),
        }
    }

    pub fn get(&self) -> Settings {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, settings: Settings) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(&settings)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("teazplay-test-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_fields_use_defaults() {
        let s: Settings = serde_json::from_str(r#"{"receiverName":"Living Room"}"#).unwrap();
        assert_eq!(s.receiver_name, "Living Room");
        assert!(s.auto_update);
        assert!(s.play_audio);
        assert_eq!(s.resolution, Resolution::P1080);
        assert_eq!(s.max_fps, 60);
    }

    #[test]
    fn serializes_with_camel_case() {
        let json = serde_json::to_value(Settings {
            access_mode: AccessMode::OnscreenCode,
            resolution: Resolution::P720,
            ..Settings::default()
        })
        .unwrap();
        assert_eq!(json["accessMode"], "onscreenCode");
        assert_eq!(json["resolution"], "720p");
        assert_eq!(json["autoUpdate"], true);
    }

    #[test]
    fn validation() {
        let mut s = Settings {
            receiver_name: "  My.TV\n ".into(),
            ..Settings::default()
        };
        s.validate().unwrap();
        assert_eq!(s.receiver_name, "MyTV");

        s.receiver_name = "x".repeat(60);
        assert!(s.validate().is_err());

        s.receiver_name = "ok".into();
        s.access_mode = AccessMode::Password;
        assert!(s.validate().is_err());
        s.password = "pw".into();
        assert!(s.validate().is_ok());
    }

    #[test]
    fn receiver_change_detection() {
        let a = Settings::default();
        let mut b = a.clone();
        b.auto_update = false;
        b.autostart = true;
        b.fullscreen_on_connect = true;
        assert!(!b.receiver_changed(&a));
        b.receiver_name = "Other".into();
        assert!(b.receiver_changed(&a));
    }

    #[test]
    fn store_roundtrip() {
        let dir = temp_dir();
        let store = SettingsStore::load(&dir);
        assert_eq!(store.get(), Settings::default());
        let mut s = store.get();
        s.receiver_name = "Office".into();
        store.set(s.clone()).unwrap();
        assert_eq!(SettingsStore::load(&dir).get(), s);
        std::fs::remove_dir_all(dir).ok();
    }
}
