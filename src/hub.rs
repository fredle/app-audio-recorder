//! What the window, the tray menu and the global hotkey share: the current
//! choices (so the hotkey can start a recording without the window), the
//! recorder, and the list of finished recordings.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::apps::AppEntry;
use crate::encoder::Format;
use crate::recorder::{Controller, Failure, Outcome, Phase, Plan};

/// The choices a recording starts from.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Programs ticked in the list.
    pub keys: Vec<String>,
    pub mic: bool,
    pub format: Format,
    pub folder: PathBuf,
    pub label: String,
    pub auto_stop: Option<u64>,
    pub limit: Option<u64>,
    pub skip_silence: bool,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            mic: false,
            format: Format::Wav,
            folder: PathBuf::new(),
            label: "Mixed apps".to_owned(),
            auto_stop: None,
            limit: None,
            skip_silence: false,
        }
    }
}

/// Turns the choices into a plan using the apps that are listed right now.
/// `None` when nothing can be recorded.
pub fn resolve(spec: &Spec, listed: &[AppEntry]) -> Option<Plan> {
    let apps: Vec<(String, u32)> = spec
        .keys
        .iter()
        .filter_map(|key| listed.iter().find(|a| &a.key == key))
        .map(|a| (a.name.clone(), a.pid))
        .collect();
    if apps.is_empty() && !spec.mic {
        return None;
    }
    Some(Plan {
        apps,
        mic: spec.mic,
        format: spec.format,
        folder: spec.folder.clone(),
        label: spec.label.clone(),
        auto_stop: spec.auto_stop,
        limit: spec.limit,
        skip_silence: spec.skip_silence,
        path: None,
    })
}

/// A finished recording, as listed in the window.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub path: PathBuf,
    pub seconds: u64,
    pub bytes: u64,
}

pub struct Hub {
    pub controller: Arc<Controller>,
    pub apps: Arc<Mutex<crate::apps::Shared>>,
    pub spec: Mutex<Spec>,
    /// Used to wake the window when something happens off its thread.
    pub ctx: eframe::egui::Context,
}

impl Hub {
    pub fn new(apps: Arc<Mutex<crate::apps::Shared>>, ctx: eframe::egui::Context) -> Arc<Hub> {
        Arc::new(Hub {
            controller: Arc::new(Controller::default()),
            apps,
            spec: Mutex::new(Spec::default()),
            ctx,
        })
    }

    pub fn wake(&self) {
        self.ctx.request_repaint();
    }

    pub fn start(&self) {
        let listed = self.apps.lock().map(|s| s.apps.clone()).unwrap_or_default();
        let spec = self.spec.lock().unwrap().clone();
        match resolve(&spec, &listed) {
            Some(plan) => self.controller.start(plan),
            None => self.controller.report(Outcome::Failed(Failure::AppGone)),
        }
        self.wake();
    }

    /// Hotkey and tray: start when idle, otherwise stop.
    pub fn toggle(&self) {
        match self.controller.live.phase() {
            Phase::Idle => self.start(),
            Phase::Starting => {}
            Phase::Recording | Phase::Paused => self.controller.stop(),
        }
        self.wake();
    }
}

fn history_path() -> PathBuf {
    crate::settings::data_dir().join("recordings.json")
}

pub fn load_history() -> Vec<Recording> {
    let list: Vec<Recording> = std::fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    prune(list)
}

pub fn save_history(list: &[Recording]) {
    let _ = std::fs::create_dir_all(crate::settings::data_dir());
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(history_path(), json);
    }
}

/// Drops entries whose file is gone.
pub fn prune(list: Vec<Recording>) -> Vec<Recording> {
    list.into_iter().filter(|r| r.path.exists()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(key: &str, pid: u32) -> AppEntry {
        AppEntry { key: key.into(), name: key.to_uppercase(), pid, level: 0.0, playing: true, icon: None }
    }

    #[test]
    fn ticked_apps_that_are_listed_are_recorded() {
        let spec = Spec { keys: vec!["a.exe".into(), "gone.exe".into(), "b.exe".into()], ..Default::default() };
        let plan = resolve(&spec, &[app("b.exe", 2), app("a.exe", 1), app("c.exe", 3)]).unwrap();
        assert_eq!(plan.apps, vec![("A.EXE".to_owned(), 1), ("B.EXE".to_owned(), 2)]);
    }

    #[test]
    fn nothing_to_record_gives_no_plan() {
        let spec = Spec { keys: vec!["gone.exe".into()], ..Default::default() };
        assert!(resolve(&spec, &[app("a.exe", 1)]).is_none());
        let with_mic = Spec { mic: true, ..spec };
        assert!(resolve(&with_mic, &[]).is_some());
    }

    #[test]
    fn history_drops_missing_files() {
        let list = vec![Recording { path: PathBuf::from("Z:\\definitely\\not\\here.mp3"), seconds: 1, bytes: 1 }];
        assert!(prune(list).is_empty());
    }
}
