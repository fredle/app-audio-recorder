//! Small persisted preferences in %LOCALAPPDATA%\AppAudioRecorder\settings.json.
//! Fields always carry `#[serde(default)]` so older settings files keep
//! loading.

use serde::{Deserialize, Serialize};

use crate::i18n::Lang;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    /// Check for updates in the background and install them silently.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// Unix seconds of the last background update check, to throttle to once
    /// a day.
    #[serde(default)]
    pub last_update_check: u64,
    /// `None` follows Windows' display language.
    #[serde(default)]
    pub language: Option<Lang>,
    /// Where recordings are saved; empty means the default Music folder.
    #[serde(default)]
    pub folder: String,
    #[serde(default = "default_true")]
    pub mp3: bool,
    #[serde(default = "default_kbps")]
    pub kbps: u32,
    #[serde(default)]
    pub mic: bool,
    /// Minutes after which a recording stops by itself; 0 is never.
    #[serde(default)]
    pub auto_stop_minutes: u32,
    #[serde(default)]
    pub skip_silence: bool,
    /// The key of the global shortcut, used with Ctrl and Alt: a letter or
    /// F1 to F12.
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    /// Apps ticked in the list, by program name, so they stay ticked when the
    /// app restarts.
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub license_key: String,
}

fn default_true() -> bool {
    true
}

fn default_kbps() -> u32 {
    192
}

fn default_hotkey() -> String {
    "R".to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_update: true,
            last_update_check: 0,
            language: None,
            folder: String::new(),
            mp3: true,
            kbps: 192,
            mic: false,
            auto_stop_minutes: 0,
            skip_silence: false,
            hotkey: default_hotkey(),
            selected: Vec::new(),
            license_key: String::new(),
        }
    }
}

impl Settings {
    pub fn output_folder(&self) -> std::path::PathBuf {
        if self.folder.trim().is_empty() {
            crate::files::default_folder()
        } else {
            std::path::PathBuf::from(&self.folder)
        }
    }
}

pub fn data_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into()))
        .join("AppAudioRecorder")
}

fn settings_path() -> std::path::PathBuf {
    data_dir().join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(settings: &Settings) {
    let _ = std::fs::create_dir_all(data_dir());
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(settings_path(), json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_files_load_with_defaults() {
        let s: Settings = serde_json::from_str(r#"{"auto_update":false}"#).unwrap();
        assert!(!s.auto_update);
        assert!(s.mp3);
        assert_eq!(s.kbps, 192);
        assert_eq!(s.hotkey, "R");
    }

    #[test]
    fn language_round_trips() {
        let mut s = Settings::default();
        s.language = Some(Lang::ZhHant);
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.language, Some(Lang::ZhHant));
    }

    #[test]
    fn empty_folder_means_the_music_folder() {
        let mut s = Settings::default();
        assert!(s.output_folder().ends_with("App Audio Recorder"));
        s.folder = "D:\\Rec".into();
        assert_eq!(s.output_folder(), std::path::PathBuf::from("D:\\Rec"));
    }
}
