//! Hidden test mode, so capture can be checked without the window:
//!
//!   app_audio_recorder.exe --record-pid <pid> [--seconds 8] --out <file.wav|file.mp3>
//!   app_audio_recorder.exe --list-apps <report.txt>
//!
//! The result is written to `<out>.txt` (the exe has no console).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::encoder::Format;
use crate::recorder::{Controller, Outcome, Phase, Plan};

fn value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

pub fn maybe_run(args: &[String]) -> Option<i32> {
    if let Some(report) = value(args, "--list-apps") {
        return Some(list_apps(PathBuf::from(report)));
    }
    let pid: u32 = value(args, "--record-pid")?.parse().ok()?;
    let seconds: u64 = value(args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(8);
    let out = PathBuf::from(value(args, "--out")?);
    let mic = args.iter().any(|a| a == "--mic");
    let format = if out.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3")) {
        Format::Mp3 { kbps: 192 }
    } else {
        Format::Wav
    };
    let plan = Plan {
        apps: vec![("Test".to_owned(), pid)],
        mic,
        format,
        folder: out.parent().map(|p| p.to_path_buf()).unwrap_or_default(),
        label: "Test".to_owned(),
        auto_stop: Some(seconds),
        limit: None,
        skip_silence: false,
        path: Some(out.clone()),
    };
    let controller = Arc::new(Controller::default());
    controller.start(plan);
    std::thread::sleep(Duration::from_millis(300));
    let started = std::time::Instant::now();
    while controller.live.phase() != Phase::Idle && started.elapsed() < Duration::from_secs(seconds + 30) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let outcomes = controller.take_outcomes();
    let text = match outcomes.first() {
        Some(Outcome::Saved { path, seconds, bytes, why, silent }) => {
            format!("saved {} seconds={seconds} bytes={bytes} why={why:?} silent={silent}", path.display())
        }
        Some(Outcome::Failed(f)) => format!("failed {f:?}"),
        None => "no outcome".to_owned(),
    };
    let _ = std::fs::write(out.with_extension("txt"), &text);
    Some(0)
}

fn list_apps(report: PathBuf) -> i32 {
    let ctx = eframe::egui::Context::default();
    let monitor = crate::apps::Monitor::start(ctx);
    std::thread::sleep(Duration::from_millis(1500));
    let mut text = String::new();
    for a in monitor.apps() {
        text.push_str(&format!("{} pid={} level={:.3} playing={} icon={}\n", a.name, a.pid, a.level, a.playing, a.icon.is_some()));
    }
    let _ = std::fs::write(report, text);
    0
}
