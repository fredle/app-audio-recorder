//! The recording session: starts the captures, mixes them at the pace of the
//! clock, writes the file and reports what happened. It runs on its own
//! thread, so the window, the tray menu and the hotkey can all start and stop
//! it, and a recording goes on while the window is hidden.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::encoder::{Format, Output, RATE};
use crate::files;
use crate::mixer;
use crate::wasapi::Source;

/// Seconds of silence from the apps after which the app suggests why.
pub const SILENT_HINT_AFTER: u64 = 6;

/// What to record. Apps are named by program; their process is looked up
/// when the recording starts.
#[derive(Clone, Debug)]
pub struct Plan {
    pub apps: Vec<(String, u32)>,
    pub mic: bool,
    pub format: Format,
    pub folder: PathBuf,
    /// File name stem hint for a mix of several sources.
    pub label: String,
    pub auto_stop: Option<u64>,
    pub limit: Option<u64>,
    pub skip_silence: bool,
    /// Exact output file (test mode); otherwise a name is made in `folder`.
    pub path: Option<PathBuf>,
}

/// Where the session is, as the window and tray show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle = 0,
    Starting = 1,
    Recording = 2,
    Paused = 3,
}

#[derive(Default)]
pub struct Live {
    phase: AtomicU8,
    elapsed_ms: AtomicU64,
    bytes: AtomicU64,
    /// Apps' loudest sample since last read, f32 bits.
    level: AtomicU32,
    mic_level: AtomicU32,
    silent: AtomicBool,
}

impl Live {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Starting,
            2 => Phase::Recording,
            3 => Phase::Paused,
            _ => Phase::Idle,
        }
    }
    fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }
    pub fn elapsed(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms.load(Ordering::Relaxed))
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    /// Loudest app sample since the last call.
    pub fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }
    pub fn take_mic_level(&self) -> f32 {
        f32::from_bits(self.mic_level.swap(0, Ordering::Relaxed))
    }
    /// True once the apps have stayed silent for a while.
    pub fn silent(&self) -> bool {
        self.silent.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// The user stopped it.
    Stopped,
    /// The recording reached the free limit.
    Limit,
    /// The auto-stop time passed.
    AutoStop,
    /// Every app that was being recorded closed.
    AppsClosed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A source or the file could not be opened; carries Windows' message.
    Start(String),
    Write(String),
    /// Nothing but silence was heard while "skip silence" was on.
    Nothing,
    /// The chosen app is not playing sound any more.
    AppGone,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Saved { path: PathBuf, seconds: u64, bytes: u64, why: Why, silent: bool },
    Failed(Failure),
}

enum Command {
    Stop,
    Pause(bool),
}

pub struct Controller {
    pub live: Arc<Live>,
    tx: Mutex<Option<Sender<Command>>>,
    outcomes: Mutex<Vec<Outcome>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            live: Arc::new(Live::default()),
            tx: Mutex::new(None),
            outcomes: Mutex::new(Vec::new()),
            thread: Mutex::new(None),
        }
    }
}

impl Controller {
    /// Starts recording unless one is running.
    pub fn start(self: &Arc<Self>, plan: Plan) {
        if self.live.phase() != Phase::Idle {
            return;
        }
        self.live.set_phase(Phase::Starting);
        self.live.elapsed_ms.store(0, Ordering::Relaxed);
        self.live.bytes.store(0, Ordering::Relaxed);
        self.live.silent.store(false, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        *self.tx.lock().unwrap() = Some(tx);
        let me = self.clone();
        let handle = std::thread::spawn(move || {
            let outcome = run(&me.live, plan, rx);
            me.outcomes.lock().unwrap().push(outcome);
            *me.tx.lock().unwrap() = None;
            me.live.set_phase(Phase::Idle);
        });
        *self.thread.lock().unwrap() = Some(handle);
    }

    pub fn stop(&self) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(Command::Stop);
        }
    }

    /// Stops and waits until the file is finished (for quitting).
    pub fn stop_and_wait(&self) {
        self.stop();
        let handle = self.thread.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(Command::Pause(paused));
        }
    }

    /// Adds a result without a session, for a start that never began.
    pub fn report(&self, outcome: Outcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }

    pub fn take_outcomes(&self) -> Vec<Outcome> {
        std::mem::take(&mut *self.outcomes.lock().unwrap())
    }
}

fn store_level(slot: &AtomicU32, value: f32) {
    if value > f32::from_bits(slot.load(Ordering::Relaxed)) {
        slot.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// The stem of the file name: the app's name for one app, else the label.
pub fn file_stem(plan: &Plan, t: files::Stamp) -> String {
    let who = match plan.apps.as_slice() {
        [(name, _)] => name.as_str(),
        _ => plan.label.as_str(),
    };
    files::base_name(who, t)
}

/// Seconds after which the session must stop, and why: the earlier of the
/// user's auto-stop and the free limit.
pub fn stop_at(plan: &Plan) -> Option<(u64, Why)> {
    match (plan.auto_stop, plan.limit) {
        (Some(a), Some(l)) if l < a => Some((l, Why::Limit)),
        (Some(a), _) => Some((a, Why::AutoStop)),
        (None, Some(l)) => Some((l, Why::Limit)),
        (None, None) => None,
    }
}

fn run(live: &Live, plan: Plan, rx: Receiver<Command>) -> Outcome {
    let mut sources: Vec<Source> = Vec::new();
    let mut mic_index = None;
    for (_, pid) in &plan.apps {
        match Source::app(*pid) {
            Ok(s) => sources.push(s),
            Err(e) => return Outcome::Failed(Failure::Start(e)),
        }
    }
    let app_count = sources.len();
    if plan.mic {
        match Source::microphone() {
            Ok(s) => {
                mic_index = Some(sources.len());
                sources.push(s);
            }
            Err(e) => return Outcome::Failed(Failure::Start(e)),
        }
    }
    if sources.is_empty() {
        return Outcome::Failed(Failure::Start("Nothing to record.".to_owned()));
    }
    let _ = std::fs::create_dir_all(&plan.folder);
    let mut format = plan.format;
    let mut path = plan
        .path
        .clone()
        .unwrap_or_else(|| files::unique_path(&plan.folder, &file_stem(&plan, files::now()), format.extension()));
    let mut output = match Output::create(&path, format) {
        Ok(o) => o,
        Err(_) if matches!(format, Format::Mp3 { .. }) => {
            // No MP3 encoder (N editions without the Media Feature Pack): keep the recording as WAV.
            let _ = std::fs::remove_file(&path);
            format = Format::Wav;
            path = match &plan.path {
                Some(p) => p.with_extension("wav"),
                None => files::unique_path(&plan.folder, &file_stem(&plan, files::now()), "wav"),
            };
            match Output::create(&path, format) {
                Ok(o) => o,
                Err(e) => return Outcome::Failed(Failure::Start(e)),
            }
        }
        Err(e) => return Outcome::Failed(Failure::Start(e)),
    };

    live.set_phase(Phase::Recording);
    let limit = stop_at(&plan);
    let mut why = Why::Stopped;
    let mut produced: u64 = 0; // frames the clock asked for
    let mut skipped: u64 = 0; // frames dropped as leading silence
    let mut written: u64 = 0;
    let mut heard = !plan.skip_silence;
    let mut heard_apps = false;
    let mut active = Duration::ZERO;
    let mut last = Instant::now();
    let mut pending: Vec<i16> = Vec::new();
    let mut paused = false;
    let mut size_check = Instant::now() - Duration::from_secs(1);
    let mut error = None;

    'session: loop {
        std::thread::sleep(Duration::from_millis(20));
        let now = Instant::now();
        let dt = now - last;
        last = now;
        loop {
            match rx.try_recv() {
                Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => break 'session,
                Ok(Command::Pause(p)) => {
                    paused = p;
                    live.set_phase(if p { Phase::Paused } else { Phase::Recording });
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }

        // Levels for the meters, whether or not the sound is kept.
        let mut app_peak = 0.0f32;
        for (i, source) in sources.iter().enumerate() {
            let p = source.take_peak();
            if Some(i) == mic_index {
                store_level(&live.mic_level, p);
            } else {
                app_peak = app_peak.max(p);
            }
        }
        store_level(&live.level, app_peak);
        if app_peak > 0.002 {
            heard_apps = true;
        }

        if paused {
            for source in &sources {
                source.queue.lock().unwrap().clear();
            }
            continue;
        }
        active += dt;
        let due = mixer::frames_due(active, produced) as usize;
        if due > 0 {
            let mut guards: Vec<_> = sources.iter().map(|s| s.queue.lock().unwrap()).collect();
            let mut queues: Vec<&mut std::collections::VecDeque<i16>> = guards.iter_mut().map(|g| &mut **g).collect();
            let block = mixer::mix(&mut queues, due);
            drop(queues);
            drop(guards);
            produced += due as u64;
            if !heard && mixer::is_silent(&block) {
                skipped += due as u64;
            } else {
                heard = true;
                pending.extend(block);
            }
        }
        if pending.len() >= 2 * (RATE as usize / 10) {
            let frames = pending.len() as u64 / 2;
            if let Err(e) = output.write(&pending) {
                error = Some(e);
                break;
            }
            written += frames;
            pending.clear();
        }
        let seconds = (produced - skipped) / RATE as u64;
        live.elapsed_ms.store((produced - skipped) * 1000 / RATE as u64, Ordering::Relaxed);
        if size_check.elapsed() > Duration::from_millis(500) {
            size_check = Instant::now();
            if let Ok(meta) = std::fs::metadata(&path) {
                live.bytes.store(meta.len(), Ordering::Relaxed);
            }
        }
        if seconds >= SILENT_HINT_AFTER && !heard_apps && app_count > 0 {
            live.silent.store(true, Ordering::Relaxed);
        } else if heard_apps {
            live.silent.store(false, Ordering::Relaxed);
        }
        if let Some((secs, reason)) = &limit
            && seconds >= *secs
        {
            why = reason.clone();
            break;
        }
        if app_count > 0 && sources[..app_count].iter().all(|s| s.finished()) && mic_index.is_none() {
            why = Why::AppsClosed;
            break;
        }
    }

    if !pending.is_empty() {
        let frames = pending.len() as u64 / 2;
        match output.write(&pending) {
            Ok(()) => written += frames,
            Err(e) => error = Some(e),
        }
    }
    for source in &mut sources {
        source.stop();
    }
    let finished = output.finish();
    let silent = !heard_apps && app_count > 0;
    if let Some(e) = error.or(finished.err()) {
        let _ = std::fs::remove_file(&path);
        return Outcome::Failed(Failure::Write(e));
    }
    if written == 0 {
        let _ = std::fs::remove_file(&path);
        return Outcome::Failed(if plan.skip_silence { Failure::Nothing } else { Failure::AppGone });
    }
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Outcome::Saved { path, seconds: written / RATE as u64, bytes, why, silent }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            apps: vec![("Spotify".into(), 4)],
            mic: false,
            format: Format::Wav,
            folder: PathBuf::from("."),
            label: "Mixed apps".into(),
            auto_stop: None,
            limit: None,
            skip_silence: false,
            path: None,
        }
    }

    #[test]
    fn earlier_of_limit_and_auto_stop_wins() {
        let mut p = plan();
        assert_eq!(stop_at(&p), None);
        p.limit = Some(600);
        assert_eq!(stop_at(&p), Some((600, Why::Limit)));
        p.auto_stop = Some(300);
        assert_eq!(stop_at(&p), Some((300, Why::AutoStop)));
        p.auto_stop = Some(900);
        assert_eq!(stop_at(&p), Some((600, Why::Limit)));
        p.limit = None;
        assert_eq!(stop_at(&p), Some((900, Why::AutoStop)));
    }

    #[test]
    fn single_app_names_the_file_after_it() {
        let t = files::Stamp { year: 2026, month: 1, day: 2, hour: 3, minute: 4, second: 5 };
        let mut p = plan();
        assert_eq!(file_stem(&p, t), "Spotify 2026-01-02 03-04-05");
        p.apps.push(("Chrome".into(), 5));
        assert_eq!(file_stem(&p, t), "Mixed apps 2026-01-02 03-04-05");
    }

    #[test]
    fn phases_round_trip_through_the_atomic() {
        let live = Live::default();
        assert_eq!(live.phase(), Phase::Idle);
        for p in [Phase::Starting, Phase::Recording, Phase::Paused, Phase::Idle] {
            live.set_phase(p);
            assert_eq!(live.phase(), p);
        }
    }

    #[test]
    fn levels_keep_the_loudest_until_read() {
        let live = Live::default();
        store_level(&live.level, 0.3);
        store_level(&live.level, 0.1);
        assert_eq!(live.take_level(), 0.3);
        assert_eq!(live.take_level(), 0.0);
    }
}
