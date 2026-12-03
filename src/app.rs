//! The window: a Record screen (pick the app, choose how to save, start) and
//! a Recordings screen. Everything that records lives in `recorder`; this
//! file only shows it and sends it commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, FontId, Rect, Sense, pos2, vec2};

use crate::apps::{self, AppEntry, Monitor};
use crate::encoder::Format;
use crate::files;
use crate::hub::{self, Hub, Recording, Spec};
use crate::i18n::{self, Lang, Strings};
use crate::license;
use crate::mixer;
use crate::recorder::{Failure, Outcome, Phase, Why};
use crate::shots::Shots;
use crate::theme::{self, Icon, Palette};
use crate::tray;

const WIDTH: f32 = 860.0;
const HEIGHT: f32 = 560.0;
/// How many scenes screenshot mode captures (see `show_scene`).
const SHOT_SCENES: usize = 4;
const APP_ROW_HEIGHT: f32 = 48.0;
/// Space a card's frame takes around its content (margins and stroke).
const CARD_CHROME: f32 = 26.0;
/// Height of the microphone row at the foot of the apps card.
const MIC_ROW: f32 = 36.0;
/// Height of the line at the top of the record card (time, or the result of
/// the last recording).
const TOP_AREA: f32 = 46.0;
/// Width of the apps column.
const LEFT_WIDTH: f32 = 400.0;
const REC_ROW_HEIGHT: f32 = 54.0;
const BITRATES: [u32; 3] = [128, 192, 320];

/// The app's own icon for the title bar and taskbar, drawn by
/// `assets/make-icon.ps1`. Without it the window shows egui's logo.
fn window_icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../assets/icon-64.rgba").to_vec(),
        width: 64,
        height: 64,
    }
}

pub fn run(args: Vec<String>) -> eframe::Result<()> {
    if let Some(code) = crate::cli::maybe_run(&args) {
        std::process::exit(code);
    }
    let viewport = egui::ViewportBuilder::default()
        .with_title(tray::WINDOW_TITLE)
        .with_inner_size([WIDTH, HEIGHT])
        .with_min_inner_size([800.0, 540.0])
        .with_icon(window_icon());
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        tray::WINDOW_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(App::new(&args, &cc.egui_ctx)))),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Record,
    Recordings,
}

/// What the record card shows after a session ended.
#[derive(Clone)]
enum Banner {
    Saved { path: PathBuf, seconds: u64, bytes: u64, why: Why, silent: bool },
    Failed(Failure),
}

/// Made-up state for Store screenshots.
struct Fake {
    apps: Vec<AppEntry>,
    phase: Phase,
    seconds: u64,
    bytes: u64,
    level: f32,
    mic_level: f32,
}

/// What the screen shows of the recording right now.
struct View {
    phase: Phase,
    seconds: u64,
    bytes: u64,
    silent: bool,
}

struct Renaming {
    path: PathBuf,
    text: String,
    error: Option<String>,
    focus: bool,
}

pub struct App {
    settings: crate::settings::Settings,
    version: String,
    shots: Option<Shots>,
    feedback: crate::feedback::Feedback,
    lang: Lang,
    hub: Arc<Hub>,
    monitor: Option<Monitor>,
    tab: Tab,
    apps: Vec<AppEntry>,
    textures: HashMap<String, egui::TextureHandle>,
    history: Vec<Recording>,
    banner: Option<Banner>,
    renaming: Option<Renaming>,
    more_open: bool,
    unlock_open: bool,
    key_input: String,
    key_error: bool,
    licensed_email: Option<String>,
    shown_levels: HashMap<String, f32>,
    level: f32,
    mic_level: f32,
    os_build: Option<u32>,
    os_ok: bool,
    fake: Option<Fake>,
    last_frame: std::time::Instant,
}

impl App {
    fn new(args: &[String], ctx: &egui::Context) -> Self {
        theme::apply(ctx);
        // For checking both looks without changing Windows' setting.
        if let Some(theme) = crate::shots::theme_from_args(args) {
            ctx.set_theme(theme);
        }
        let shots = Shots::from_args(args);
        let mut settings = crate::settings::load();
        let mut version = crate::update::current_version();
        let mut history = hub::load_history();
        if shots.is_some() {
            // Screenshots show the app as a new user first sees it.
            ctx.set_pixels_per_point(1.0);
            settings = crate::settings::Settings::default();
            version = env!("CARGO_PKG_VERSION").to_owned();
            history.clear();
        }
        let system = Lang::system();
        // Screenshots are in English unless `--lang <locale>` asks otherwise,
        // which is how translated text is checked for fit.
        let asked = args.iter().position(|a| a == "--lang").and_then(|i| args.get(i + 1));
        let lang = if shots.is_some() {
            asked.map_or(Lang::En, |l| Lang::from_locale(l))
        } else {
            settings.language.unwrap_or(system)
        };
        theme::install_fonts(ctx, &[lang, system]);
        let monitor = shots.is_none().then(|| Monitor::start(ctx.clone()));
        let shared = monitor.as_ref().map(|m| m.shared.clone()).unwrap_or_default();
        let hub = Hub::new(shared, ctx.clone());
        if shots.is_none() {
            tray::start(hub.clone());
        }
        let mut feedback = crate::feedback::Feedback::default();
        feedback.set_texts(lang.feedback_texts());
        let licensed_email = license::verify(&settings.license_key);
        Self {
            settings,
            version,
            shots,
            feedback,
            lang,
            hub,
            monitor,
            tab: Tab::Record,
            apps: Vec::new(),
            textures: HashMap::new(),
            history,
            banner: None,
            renaming: None,
            more_open: false,
            unlock_open: false,
            key_input: String::new(),
            key_error: false,
            licensed_email,
            shown_levels: HashMap::new(),
            level: 0.0,
            mic_level: 0.0,
            os_build: apps::windows_build(),
            os_ok: apps::os_supported(),
            fake: None,
            last_frame: std::time::Instant::now(),
        }
    }

    fn t(&self) -> &'static Strings {
        self.lang.strings()
    }

    /// Saves settings, except in screenshot mode.
    fn save(&self) {
        if self.shots.is_none() {
            crate::settings::save(&self.settings);
        }
    }

    /// Puts the app into made-up state number `scene` (0-based) for a Store
    /// screenshot. Fill the window with believable content; start nothing
    /// real.
    fn show_scene(&mut self, scene: usize) {
        let icon_less = |key: &str, name: &str, level: f32, playing: bool| AppEntry {
            key: key.to_owned(),
            name: name.to_owned(),
            pid: 0,
            level,
            playing,
            icon: None,
        };
        let apps = vec![
            icon_less("chrome.exe", "Google Chrome", 0.62, true),
            icon_less("spotify.exe", "Spotify", 0.38, true),
            icon_less("ms-teams.exe", "Microsoft Teams", 0.0, false),
            icon_less("discord.exe", "Discord", 0.0, false),
        ];
        let rec = |name: &str, seconds: u64, bytes: u64| Recording {
            path: PathBuf::from(format!("C:\\Users\\Sam\\Music\\App Audio Recorder\\{name}")),
            seconds,
            bytes,
        };
        self.history = vec![
            rec("Google Chrome 2026-12-02 19-42-10.mp3", 724, 17_400_000),
            rec("Microsoft Teams 2026-12-02 10-00-03.mp3", 2_385, 57_200_000),
            rec("Spotify 2026-12-01 21-15-48.mp3", 213, 5_100_000),
            rec("Discord 2026-11-29 20-31-22.mp3", 1_602, 38_400_000),
        ];
        self.settings.mp3 = true;
        self.settings.kbps = 192;
        self.settings.folder = "C:\\Users\\Sam\\Music\\App Audio Recorder".to_owned();
        self.settings.selected = vec!["chrome.exe".to_owned()];
        self.settings.mic = false;
        self.banner = None;
        self.tab = Tab::Record;
        self.more_open = false;
        let mut fake = Fake { apps, phase: Phase::Idle, seconds: 0, bytes: 0, level: 0.0, mic_level: 0.0 };
        match scene {
            0 => {}
            1 => {
                self.settings.selected = vec!["teams.exe".to_owned(), "ms-teams.exe".to_owned()];
                self.settings.mic = true;
                fake.apps[2].level = 0.7;
                fake.apps[2].playing = true;
                fake.apps[0].level = 0.0;
                fake.apps[0].playing = false;
                fake.apps[1].level = 0.0;
                fake.apps[1].playing = false;
                fake.phase = Phase::Recording;
                fake.seconds = 261;
                fake.bytes = 6_300_000;
                fake.level = 0.68;
                fake.mic_level = 0.34;
            }
            2 => {
                self.banner = Some(Banner::Saved {
                    path: PathBuf::from("C:\\Users\\Sam\\Music\\App Audio Recorder\\Google Chrome 2026-12-03 14-05-09.mp3"),
                    seconds: 724,
                    bytes: 17_400_000,
                    why: Why::Stopped,
                    silent: false,
                });
                fake.apps[0].level = 0.0;
                fake.apps[0].playing = false;
                fake.apps[1].level = 0.0;
                fake.apps[1].playing = false;
            }
            _ => {
                self.tab = Tab::Recordings;
            }
        }
        self.shown_levels.clear();
        self.level = fake.level;
        self.mic_level = fake.mic_level;
        self.fake = Some(fake);
    }

    fn view(&self) -> View {
        match &self.fake {
            Some(f) => View { phase: f.phase, seconds: f.seconds, bytes: f.bytes, silent: false },
            None => {
                let live = &self.hub.controller.live;
                View {
                    phase: live.phase(),
                    seconds: live.elapsed().as_secs(),
                    bytes: live.bytes(),
                    silent: live.silent(),
                }
            }
        }
    }

    fn format(&self) -> Format {
        if self.settings.mp3 { Format::Mp3 { kbps: self.settings.kbps } } else { Format::Wav }
    }

    fn limit(&self) -> Option<u64> {
        license::recording_limit(self.licensed_email.is_some())
    }

    /// Per-frame work: pick up the app list and results, share the choices
    /// with the hotkey, keep the tray in step.
    fn tick(&mut self, ctx: &egui::Context) {
        let dt = self.last_frame.elapsed().as_secs_f32().min(0.2);
        self.last_frame = std::time::Instant::now();
        self.apps = match &self.fake {
            Some(f) => f.apps.clone(),
            None => self.monitor.as_ref().map(Monitor::apps).unwrap_or_default(),
        };
        for app in &self.apps {
            let shown = self.shown_levels.entry(app.key.clone()).or_insert(0.0);
            *shown = mixer::smooth_level(*shown, app.level, dt);
            if let Some(icon) = &app.icon
                && !self.textures.contains_key(&app.key)
            {
                let image = egui::ColorImage::from_rgba_unmultiplied([icon.size, icon.size], &icon.rgba);
                let texture = ctx.load_texture(format!("icon-{}", app.key), image, egui::TextureOptions::LINEAR);
                self.textures.insert(app.key.clone(), texture);
            }
        }

        if self.fake.is_none() {
            let live = &self.hub.controller.live;
            let raw = live.take_level();
            self.level = mixer::smooth_level(self.level, raw, dt);
            let raw_mic = live.take_mic_level();
            self.mic_level = mixer::smooth_level(self.mic_level, raw_mic, dt);
            if live.phase() == Phase::Idle {
                // Before recording, the meter previews the chosen apps.
                let preview = self
                    .apps
                    .iter()
                    .filter(|a| self.settings.selected.contains(&a.key))
                    .map(|a| a.level)
                    .fold(0.0f32, f32::max);
                self.level = mixer::smooth_level(self.level, preview, dt);
            }
            self.collect_results();
        }

        // Share the choices with the tray and the hotkey.
        let t = self.t();
        let spec = Spec {
            keys: self.settings.selected.clone(),
            mic: self.settings.mic,
            format: self.format(),
            folder: self.settings.output_folder(),
            label: t.mixed_apps.to_owned(),
            auto_stop: (self.settings.auto_stop_minutes > 0).then(|| self.settings.auto_stop_minutes as u64 * 60),
            limit: self.limit(),
            skip_silence: self.settings.skip_silence,
        };
        *self.hub.spec.lock().unwrap() = spec;
        if self.shots.is_none() {
            let view = self.view();
            tray::update(tray::State {
                icon_visible: view.phase != Phase::Idle,
                hotkey: self.settings.hotkey.clone(),
                tip: i18n::fill(t.tray_recording, &[("time", &files::format_duration(view.seconds))]),
                show: t.tray_show.to_owned(),
                start: t.tray_start.to_owned(),
                stop: t.tray_stop.to_owned(),
                quit: t.tray_quit.to_owned(),
            });
        }
    }

    fn collect_results(&mut self) {
        for outcome in self.hub.controller.take_outcomes() {
            match outcome {
                Outcome::Saved { path, seconds, bytes, why, silent } => {
                    self.history.insert(0, Recording { path: path.clone(), seconds, bytes });
                    self.history.truncate(200);
                    hub::save_history(&self.history);
                    self.banner = Some(Banner::Saved { path, seconds, bytes, why, silent });
                }
                Outcome::Failed(f) => self.banner = Some(Banner::Failed(f)),
            }
        }
    }

    fn start_recording(&mut self) {
        self.banner = None;
        if self.fake.is_none() {
            self.hub.start();
        }
    }

    // ----------------------------------------------------------------- pieces

    fn state_pill(&self, ui: &mut egui::Ui, p: Palette, view: &View) {
        let t = self.t();
        let (text, fg, bg) = match (view.phase, &self.banner) {
            (Phase::Recording, _) => (t.st_recording, p.error, p.error_soft),
            (Phase::Paused, _) => (t.st_paused, p.warn, p.warn_soft),
            (Phase::Starting, _) => (t.st_starting, p.accent_text, p.accent_soft),
            (Phase::Idle, Some(Banner::Saved { .. })) => (t.st_saved, p.success, p.success_soft),
            _ => (t.st_ready, p.muted, p.track),
        };
        theme::pill(ui, text, fg, bg);
    }

    fn header(&mut self, ui: &mut egui::Ui, p: Palette, view: &View) {
        let t = self.t();
        let count = self.history.len();
        let recordings = if count > 0 { format!("{} ({count})", t.tab_recordings) } else { t.tab_recordings.to_owned() };
        ui.horizontal(|ui| {
            let width = 280.0;
            ui.allocate_ui(vec2(width, theme::CONTROL_HEIGHT), |ui| {
                ui.set_width(width);
                let selected = if self.tab == Tab::Record { 0 } else { 1 };
                if let Some(i) = theme::segmented(ui, egui::Id::new("tabs"), &[t.tab_record, &recordings], selected, p) {
                    self.tab = if i == 0 { Tab::Record } else { Tab::Recordings };
                    self.renaming = None;
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.state_pill(ui, p, view);
            });
        });
    }

    fn app_icon(&self, ui: &egui::Ui, rect: Rect, app: &AppEntry, p: Palette) {
        if let Some(texture) = self.textures.get(&app.key) {
            ui.painter().image(
                texture.id(),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().rect_filled(rect, 7, p.accent_soft);
            let letter: String = app.name.chars().take(1).collect::<String>().to_uppercase();
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                letter,
                FontId::new(15.0, theme::semibold()),
                p.accent_text,
            );
        }
    }

    fn apps_card(&mut self, ui: &mut egui::Ui, p: Palette, locked: bool, height: f32) {
        let t = self.t();
        theme::card(p).show(ui, |ui| {
            inside_card(ui);
            ui.set_min_height(height - CARD_CHROME);
            theme::section_label(ui, t.apps_label, p);
            ui.add_space(4.0);
            if !self.os_ok {
                let text = i18n::fill(t.os_old, &[("n", &self.os_build.unwrap_or(0).to_string())]);
                ui.label(egui::RichText::new(text).color(p.warn));
                return;
            }
            // The list takes the room above the microphone row, which
            // stays at the bottom of the card.
            let room = (height - CARD_CHROME - 24.0 - MIC_ROW).max(APP_ROW_HEIGHT);
            self.app_list(ui, p, locked, room);
            let spare = ui.available_height() - MIC_ROW - ui.spacing().item_spacing.y;
            if spare > 0.0 {
                ui.add_space(spare);
            }
            ui.add_enabled_ui(!locked, |ui| {
                ui.horizontal(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(vec2(20.0, CONTROL_H), Sense::hover());
                    theme::paint_icon(ui.painter(), icon_rect.center(), Icon::Mic, p.muted);
                    let mut mic = self.settings.mic;
                    if theme::checkbox(ui, &mut mic, egui::RichText::new(t.mic).color(p.text)).changed() {
                        self.settings.mic = mic;
                        self.save();
                    }
                });
            });
        });
    }

    fn app_list(&mut self, ui: &mut egui::Ui, p: Palette, locked: bool, room: f32) {
        let t = self.t();
        {
            if self.apps.is_empty() {
                let top = ((room - 150.0) / 2.0).max(6.0);
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(80.0, 76.0), Sense::hover());
                    theme::speaker_motif(ui.painter(), rect.center(), p);
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(t.no_apps_title).family(theme::semibold()).color(p.text));
                    ui.label(egui::RichText::new(t.no_apps_body).font(theme::small()).color(p.muted));
                });
                ui.add_space(top);
                return;
            }
            let rows = self.apps.len() as f32;
            let height = (rows * (APP_ROW_HEIGHT + 4.0) - 4.0).min(room);
            let apps = self.apps.clone();
            egui::ScrollArea::vertical()
                .max_height(height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for app in &apps {
                        self.app_row(ui, p, app, locked);
                    }
                });
        }
    }

    fn app_row(&mut self, ui: &mut egui::Ui, p: Palette, app: &AppEntry, locked: bool) {
        let t = self.t();
        let selected = self.settings.selected.contains(&app.key);
        let (rect, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), APP_ROW_HEIGHT),
            if locked { Sense::hover() } else { Sense::click() },
        );
        let fill = if selected {
            p.accent_soft
        } else if response.hovered() && !locked {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, theme::CONTROL_RADIUS, fill);
        theme::tick_circle(ui.painter(), pos2(rect.left() + 18.0, rect.center().y), selected, p);
        self.app_icon(ui, Rect::from_center_size(pos2(rect.left() + 56.0, rect.center().y), vec2(28.0, 28.0)), app, p);
        let text_left = rect.left() + 80.0;
        let meter_w = 96.0;
        let name_w = (rect.right() - 14.0 - meter_w - 12.0 - text_left).max(40.0);
        let name = theme::truncated(ui.painter(), &app.name, theme::body(), p.text, name_w);
        ui.painter().galley(pos2(text_left, rect.top() + 7.0), name, p.text);
        let (state, color) = if app.playing { (t.playing, p.accent_text) } else { (t.quiet, p.muted) };
        let small = theme::truncated(ui.painter(), state, theme::small(), color, name_w);
        ui.painter().galley(pos2(text_left, rect.top() + 26.0), small, color);
        let level = self.shown_levels.get(&app.key).copied().unwrap_or(app.level);
        let meter = Rect::from_center_size(pos2(rect.right() - 14.0 - meter_w / 2.0, rect.center().y), vec2(meter_w, 6.0));
        theme::level_line(ui.painter(), meter, level, p);
        if response.clicked() {
            if selected {
                self.settings.selected.retain(|k| k != &app.key);
            } else {
                self.settings.selected.push(app.key.clone());
            }
            self.save();
        }
        if !locked {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
    }

    fn output_card(&mut self, ui: &mut egui::Ui, p: Palette, locked: bool, view: &View) {
        let t = self.t();
        theme::card(p).show(ui, |ui| {
            inside_card(ui);
            ui.add_enabled_ui(!locked, |ui| {
                theme::section_label(ui, t.save_as, p);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.allocate_ui(vec2(124.0, theme::CONTROL_HEIGHT), |ui| {
                        ui.set_width(124.0);
                        let selected = if self.settings.mp3 { 0 } else { 1 };
                        if let Some(i) = theme::segmented(ui, egui::Id::new("format"), &["MP3", "WAV"], selected, p) {
                            self.settings.mp3 = i == 0;
                            self.save();
                        }
                    });
                    if self.settings.mp3 {
                        ui.allocate_ui(vec2(156.0, theme::CONTROL_HEIGHT), |ui| {
                            ui.set_width(156.0);
                            let labels: Vec<String> = BITRATES.iter().map(|k| k.to_string()).collect();
                            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                            let selected = BITRATES.iter().position(|k| *k == self.settings.kbps).unwrap_or(1);
                            if let Some(i) = theme::segmented(ui, egui::Id::new("kbps"), &labels, selected, p) {
                                self.settings.kbps = BITRATES[i];
                                self.save();
                            }
                        })
                        .response
                        .on_hover_text(t.quality);
                        ui.label(egui::RichText::new("kbps").font(theme::small()).color(p.muted));
                    } else {
                        ui.label(egui::RichText::new(t.wav_note).font(theme::small()).color(p.muted));
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(vec2(20.0, CONTROL_H), Sense::hover());
                    theme::paint_icon(ui.painter(), icon_rect.center(), Icon::Folder, p.muted);
                    let folder = self.settings.output_folder();
                    let shown = folder.display().to_string();
                    let width = (ui.available_width() - 100.0).max(60.0);
                    let galley = theme::truncated(ui.painter(), &shown, theme::body(), p.text, width);
                    let (rect, hover) = ui.allocate_exact_size(vec2(width, CONTROL_H), Sense::hover());
                    ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, p.text);
                    hover.on_hover_text(format!("{}: {shown}", t.save_to));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(theme::secondary_button(p, t.change)).clicked()
                            && let Some(picked) = files::pick_folder()
                        {
                            self.settings.folder = picked.display().to_string();
                            self.save();
                        }
                    });
                });
                ui.add_space(2.0);
                if theme::disclosure(ui, t.more_options, false, p).clicked() {
                    self.more_open = true;
                }
            });
            let _ = view;
        });
    }

    /// The rarely used settings, in a card over the window.
    fn options_window(&mut self, ctx: &egui::Context, p: Palette) {
        if !self.more_open {
            return;
        }
        let t = self.t();
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("more-options")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(theme::card(p).inner_margin(egui::Margin::symmetric(20, 16)))
            .fixed_size([340.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t.more_options).font(theme::title()).color(p.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Close, p).clicked() {
                            close = true;
                        }
                    });
                });
                self.more_options(ui, p);
            });
        if close {
            self.more_open = false;
        }
    }

    fn more_options(&mut self, ui: &mut egui::Ui, p: Palette) {
        let t = self.t();
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(t.auto_stop).color(p.text));
            let mut minutes = self.settings.auto_stop_minutes;
            let (off, unit) = (t.off, t.minutes);
            let response = ui.add(
                egui::DragValue::new(&mut minutes)
                    .range(0..=720)
                    .speed(0.2)
                    .custom_formatter(move |v, _| if v == 0.0 { off.to_owned() } else { format!("{v} {unit}") })
                    .custom_parser(|s| {
                        let digits: String = s.chars().filter(char::is_ascii_digit).collect();
                        digits.parse::<f64>().ok()
                    }),
            );
            if response.changed() {
                self.settings.auto_stop_minutes = minutes;
                self.save();
            }
        });
        let mut skip = self.settings.skip_silence;
        if theme::checkbox(ui, &mut skip, egui::RichText::new(t.skip_silence).color(p.text)).changed() {
            self.settings.skip_silence = skip;
            self.save();
        }
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(t.shortcut).color(p.text));
            let current = self.settings.hotkey.clone();
            egui::ComboBox::from_id_salt("hotkey")
                .selected_text(format!("Ctrl + Alt + {current}"))
                .width(130.0)
                .show_ui(ui, |ui| {
                    for key in tray::HOTKEYS {
                        if ui.selectable_label(current == key, format!("Ctrl + Alt + {key}")).clicked() {
                            self.settings.hotkey = key.to_owned();
                            self.save();
                        }
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(t.language).color(p.text));
            egui::ComboBox::from_id_salt("language")
                .selected_text(self.lang.name())
                .width(170.0)
                .show_ui(ui, |ui| {
                    for lang in Lang::ALL {
                        if ui.selectable_label(self.lang == lang, lang.name()).clicked() && self.lang != lang {
                            self.lang = lang;
                            self.settings.language = Some(lang);
                            self.feedback.set_texts(lang.feedback_texts());
                            theme::install_fonts(ui.ctx(), &[lang, Lang::system()]);
                            self.save();
                        }
                    }
                });
        });
    }

    /// The big meter, the time and the buttons.
    fn record_card(&mut self, ui: &mut egui::Ui, p: Palette, view: &View, height: f32) {
        let t = self.t();
        let recording = matches!(view.phase, Phase::Recording | Phase::Paused);
        theme::card(p).show(ui, |ui| {
            inside_card(ui);
            ui.set_min_height(height - CARD_CHROME);
            let top = ui.cursor().top();
            if recording || self.banner.is_none() {
                self.time_row(ui, p, view, recording);
            } else {
                self.result_row(ui, p);
            }
            ui.allocate_space(vec2(0.0, (TOP_AREA - (ui.cursor().top() - top)).max(0.0)));
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
            theme::level_bars(ui.painter(), rect, self.level, 40, p);
            if recording && self.settings.mic {
                ui.horizontal(|ui| {
                    let (icon_rect, hover) = ui.allocate_exact_size(vec2(20.0, 18.0), Sense::hover());
                    theme::paint_icon(ui.painter(), icon_rect.center(), Icon::Mic, p.muted);
                    hover.on_hover_text(t.mic_name);
                    let width = ui.available_width();
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 18.0), Sense::hover());
                    let line = Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
                    theme::level_line(ui.painter(), line, self.mic_level, p);
                });
            }
            if view.silent && recording {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(t.silent_hint).font(theme::small()).color(p.warn));
            }
            // The buttons stay at the foot of the card.
            let spare = ui.available_height() - theme::PRIMARY_HEIGHT - ui.spacing().item_spacing.y;
            ui.add_space(spare.max(8.0));
            match view.phase {
                Phase::Idle | Phase::Starting => {
                    let can = self.can_start() && view.phase == Phase::Idle;
                    ui.horizontal(|ui| {
                        if let Some(Banner::Saved { path, .. }) = self.banner.clone() {
                            let (play, folder) = (t.play, t.show_file);
                            if self.square_button(ui, p, Icon::Play).on_hover_text(play).clicked() && self.fake.is_none() {
                                files::play(&path);
                            }
                            if self.square_button(ui, p, Icon::Folder).on_hover_text(folder).clicked() && self.fake.is_none() {
                                files::reveal(&path);
                            }
                        }
                        let width = ui.available_width();
                        if ui.add_enabled(can, theme::primary_button(p, t.start, can, width)).clicked() {
                            self.start_recording();
                        }
                    });
                    if license::paid_tier_enabled() {
                        self.limit_row(ui, p);
                    }
                }
                _ => {
                    ui.horizontal(|ui| {
                        let paused = view.phase == Phase::Paused;
                        let (label, icon) = if paused { (t.resume, Icon::Play) } else { (t.pause, Icon::Pause) };
                        let response = ui.add(
                            theme::secondary_button(p, format!("      {label}")).min_size(vec2(124.0, theme::PRIMARY_HEIGHT)),
                        );
                        theme::paint_icon(
                            ui.painter(),
                            pos2(response.rect.left() + 22.0, response.rect.center().y),
                            icon,
                            p.text,
                        );
                        if response.clicked() && self.fake.is_none() {
                            self.hub.controller.set_paused(!paused);
                        }
                        let rest = ui.available_width();
                        let stop = ui.add(theme::primary_button(p, format!("      {}", t.stop), true, rest));
                        theme::paint_icon(
                            ui.painter(),
                            pos2(stop.rect.center().x - 6.0 - ui.fonts_text_width(t.stop) / 2.0 - 8.0, stop.rect.center().y),
                            Icon::Stop,
                            p.on_accent,
                        );
                        if stop.clicked() && self.fake.is_none() {
                            self.hub.controller.stop();
                        }
                    });
                }
            }
        });
    }

    fn limit_row(&mut self, ui: &mut egui::Ui, p: Palette) {
        let t = self.t();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            match &self.licensed_email {
                Some(email) => {
                    ui.label(egui::RichText::new(i18n::fill(t.unlocked_for, &[("email", email)])).font(theme::small()).color(p.success));
                }
                None => {
                    let minutes = (license::FREE_SECONDS / 60).to_string();
                    ui.label(
                        egui::RichText::new(i18n::fill(t.free_limit, &[("n", &minutes)]))
                            .font(theme::small())
                            .color(p.muted),
                    );
                    if theme::link_button(ui, t.unlock, p).clicked() {
                        self.unlock_open = !self.unlock_open;
                    }
                }
            }
        });
        if self.unlock_open && self.licensed_email.is_none() {
            let minutes = (license::FREE_SECONDS / 60).to_string();
            ui.label(egui::RichText::new(i18n::fill(t.unlock_body, &[("n", &minutes)])).font(theme::small()).color(p.muted));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.key_input).hint_text(t.paste_key).desired_width(220.0));
                if ui.add(theme::secondary_button(p, t.activate)).clicked() {
                    match license::verify(&self.key_input) {
                        Some(email) => {
                            self.licensed_email = Some(email);
                            self.settings.license_key = self.key_input.trim().to_owned();
                            self.key_error = false;
                            self.save();
                        }
                        None => self.key_error = true,
                    }
                }
                if !license::BUY_URL.is_empty() && theme::link_button(ui, t.buy, p).clicked() {
                    files::open_url(license::BUY_URL);
                }
            });
            if self.key_error {
                ui.label(egui::RichText::new(t.bad_key).font(theme::small()).color(p.error));
            }
        }
    }

    fn can_start(&self) -> bool {
        self.os_ok && (self.settings.mic || self.apps.iter().any(|a| self.settings.selected.contains(&a.key)))
    }

    /// The first line of the record card while idle or recording: the time
    /// and the size so far.
    fn time_row(&mut self, ui: &mut egui::Ui, p: Palette, view: &View, recording: bool) {
        let t = self.t();
        ui.horizontal(|ui| {
            let color = if recording { p.text } else { p.muted };
            let time = files::format_duration(view.seconds);
            ui.label(egui::RichText::new(time).font(FontId::new(32.0, theme::semibold())).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if recording || view.bytes > 0 {
                    let mut info = files::format_size(view.bytes);
                    if let Some(limit) = self.limit() {
                        info = format!("{info} / {}", files::format_duration(limit));
                    }
                    ui.label(egui::RichText::new(info).color(p.muted));
                } else if !self.can_start() && self.os_ok {
                    ui.label(egui::RichText::new(t.pick_app).font(theme::small()).color(p.muted));
                }
            });
        });
    }

    /// What the last recording did, in the place the time usually is.
    fn result_row(&mut self, ui: &mut egui::Ui, p: Palette) {
        let t = self.t();
        let Some(banner) = self.banner.clone() else { return };
        match banner {
            Banner::Saved { path, seconds, bytes, why, silent } => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 10.0, p.success);
                    theme::paint_icon(ui.painter(), rect.center(), Icon::Check, p.surface);
                    let width = ui.available_width();
                    let font = FontId::new(theme::BODY_SIZE, theme::semibold());
                    let galley = theme::truncated(ui.painter(), &name, font, p.text, width);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
                    ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, p.text);
                });
                let mut detail = format!("{} · {}", files::format_duration(seconds), files::format_size(bytes));
                let mut color = p.muted;
                match why {
                    Why::Limit => {
                        let minutes = (license::FREE_SECONDS / 60).to_string();
                        detail = format!("{detail} · {}", i18n::fill(t.limit_note, &[("n", &minutes)]));
                        color = p.warn;
                    }
                    Why::AutoStop => {
                        let minutes = self.settings.auto_stop_minutes.to_string();
                        detail = format!("{detail} · {}", i18n::fill(t.auto_note, &[("n", &minutes)]));
                    }
                    _ => {}
                }
                if silent {
                    detail = t.silent_hint.to_owned();
                    color = p.warn;
                }
                let galley = theme::truncated(ui.painter(), &detail, theme::small(), color, ui.available_width());
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 2.0), Sense::hover());
                ui.painter().galley(rect.left_top(), galley, color);
            }
            Banner::Failed(failure) => {
                let text = match failure {
                    Failure::Start(detail) => i18n::fill(t.err_start, &[("detail", &detail)]),
                    Failure::Write(detail) => i18n::fill(t.err_write, &[("detail", &detail)]),
                    Failure::Nothing => t.err_nothing.to_owned(),
                    Failure::AppGone => t.err_gone.to_owned(),
                };
                ui.add(egui::Label::new(egui::RichText::new(text).color(p.error)).wrap());
            }
        }
    }

    /// A square secondary button with an icon only.
    fn square_button(&self, ui: &mut egui::Ui, p: Palette, icon: Icon) -> egui::Response {
        let size = vec2(theme::PRIMARY_HEIGHT, theme::PRIMARY_HEIGHT);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let fill = if response.hovered() { p.control_hover } else { p.control };
        ui.painter().rect_filled(rect, 10, fill);
        ui.painter().rect_stroke(rect, 10, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
        theme::paint_icon(ui.painter(), rect.center(), icon, p.text);
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    // ---------------------------------------------------------------- screens

    fn record_screen(&mut self, ui: &mut egui::Ui, p: Palette, view: &View) {
        let locked = view.phase != Phase::Idle;
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let right_w = (ui.available_width() - LEFT_WIDTH - 12.0).max(300.0);
            ui.allocate_ui_with_layout(vec2(LEFT_WIDTH, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(LEFT_WIDTH);
                self.apps_card(ui, p, locked, height);
            });
            ui.allocate_ui_with_layout(vec2(right_w, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(right_w);
                // Twelve points between cards; inside them the usual eight.
                ui.spacing_mut().item_spacing.y = 12.0;
                let column_top = ui.cursor().top();
                self.output_card(ui, p, locked, view);
                let remaining = height - (ui.cursor().top() - column_top);
                self.record_card(ui, p, view, remaining.max(150.0));
            });
        });
    }

    fn recordings_screen(&mut self, ui: &mut egui::Ui, p: Palette) {
        let t = self.t();
        let height = ui.available_height();
        let link_row = theme::CONTROL_HEIGHT + 8.0;
        theme::card(p).show(ui, |ui| {
            inside_card(ui);
            ui.set_min_height(height - link_row - CARD_CHROME);
            if self.history.is_empty() {
                let top = ((height - link_row - CARD_CHROME - 110.0) / 2.0).max(12.0);
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(80.0, 76.0), Sense::hover());
                    theme::speaker_motif(ui.painter(), rect.center(), p);
                    ui.label(egui::RichText::new(t.rec_empty_title).family(theme::semibold()).color(p.text));
                    ui.label(egui::RichText::new(t.rec_empty_body).font(theme::small()).color(p.muted));
                });
                return;
            }
            let list = self.history.clone();
            egui::ScrollArea::vertical()
                .max_height(height - link_row - CARD_CHROME)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for rec in &list {
                        self.recording_row(ui, p, rec);
                    }
                });
        });
        ui.add_space(8.0);
        if theme::link_button(ui, t.open_folder, p).clicked() && self.fake.is_none() {
            let folder = self.settings.output_folder();
            let _ = std::fs::create_dir_all(&folder);
            files::open_folder(&folder);
        }
    }


    fn recording_row(&mut self, ui: &mut egui::Ui, p: Palette, rec: &Recording) {
        let t = self.t();
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), REC_ROW_HEIGHT), Sense::hover());
        if response.hovered() {
            ui.painter().rect_filled(rect, theme::CONTROL_RADIUS, p.hover);
        }
        let name = rec.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = rec.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();

        if self.renaming.as_ref().is_some_and(|r| r.path == rec.path) {
            let mut done = None;
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 0.0))).layout(
                egui::Layout::left_to_right(egui::Align::Center),
            ));
            if let Some(r) = self.renaming.as_mut() {
                let edit_w = (rect.width() - 16.0 - 190.0).max(80.0);
                let edit = child.add(egui::TextEdit::singleline(&mut r.text).desired_width(edit_w));
                if r.focus {
                    edit.request_focus();
                    r.focus = false;
                }
                let enter = edit.lost_focus() && child.input(|i| i.key_pressed(egui::Key::Enter));
                let escape = child.input(|i| i.key_pressed(egui::Key::Escape));
                if child.add(theme::secondary_button(p, t.save)).clicked() || enter {
                    done = Some(true);
                }
                if child.add(theme::secondary_button(p, t.cancel)).clicked() || escape {
                    done = Some(false);
                }
                if let Some(error) = &r.error {
                    ui.painter().text(
                        pos2(rect.left() + 8.0, rect.bottom() - 2.0),
                        egui::Align2::LEFT_BOTTOM,
                        error,
                        theme::small(),
                        p.error,
                    );
                }
            }
            match done {
                Some(true) => {
                    let new_name = self.renaming.as_ref().map(|r| r.text.clone()).unwrap_or_default();
                    match files::rename(&rec.path, &new_name) {
                        Ok(new_path) => {
                            if let Some(entry) = self.history.iter_mut().find(|h| h.path == rec.path) {
                                entry.path = new_path;
                            }
                            hub::save_history(&self.history);
                            self.renaming = None;
                        }
                        Err(_) => {
                            if let Some(r) = self.renaming.as_mut() {
                                r.error = Some(t.name_taken.to_owned());
                            }
                        }
                    }
                }
                Some(false) => self.renaming = None,
                None => {}
            }
            return;
        }

        // Name and details.
        let buttons_w = 4.0 * 30.0 + 8.0;
        let text_w = (rect.width() - buttons_w - 20.0).max(40.0);
        let galley = theme::truncated(ui.painter(), &name, theme::body(), p.text, text_w);
        ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 8.0), galley, p.text);
        let detail = format!("{} · {} · {}", files::format_duration(rec.seconds), files::format_size(rec.bytes), ext);
        let galley = theme::truncated(ui.painter(), &detail, theme::small(), p.muted, text_w);
        ui.painter().galley(pos2(rect.left() + 10.0, rect.top() + 30.0), galley, p.muted);

        // Actions.
        let mut x = rect.right() - 4.0 - 4.0 * 30.0;
        let actions = [
            (Icon::Play, t.play),
            (Icon::Folder, t.show_file),
            (Icon::Pencil, t.rename),
            (Icon::Trash, t.delete),
        ];
        for (i, (icon, tip)) in actions.into_iter().enumerate() {
            let button_rect = Rect::from_min_size(pos2(x, rect.center().y - 14.0), vec2(28.0, 28.0));
            x += 30.0;
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(button_rect));
            let clicked = theme::icon_button(&mut child, icon, p).on_hover_text(tip).clicked();
            if !clicked || self.fake.is_some() {
                continue;
            }
            match i {
                0 => files::play(&rec.path),
                1 => files::reveal(&rec.path),
                2 => {
                    self.renaming = Some(Renaming { path: rec.path.clone(), text: name.clone(), error: None, focus: true });
                }
                _ => {
                    if files::recycle(&rec.path).is_ok() || !rec.path.exists() {
                        self.history.retain(|h| h.path != rec.path);
                        hub::save_history(&self.history);
                    }
                }
            }
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        let t = self.t();
        ui.horizontal(|ui| {
            let mut auto_update = self.settings.auto_update;
            let label = egui::RichText::new(t.auto_update).font(theme::small()).color(p.muted);
            if theme::checkbox(ui, &mut auto_update, label)
                .on_hover_text(t.auto_update_hint)
                .changed()
            {
                self.settings.auto_update = auto_update;
                self.save();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(format!("v{}", self.version))
                        .font(theme::small())
                        .color(p.muted),
                );
                ui.add_space(8.0);
                self.feedback.link(ui);
            });
        });
    }

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        let view = self.view();
        self.header(ui, p, &view);
        ui.add_space(12.0);
        match self.tab {
            Tab::Record => self.record_screen(ui, p, &view),
            Tab::Recordings => self.recordings_screen(ui, p),
        }
    }
}

const CONTROL_H: f32 = theme::CONTROL_HEIGHT;

/// Starts a card's content: full width, with the house spacing whatever the
/// column around it uses.
fn inside_card(ui: &mut egui::Ui) {
    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
    ui.set_width(ui.available_width());
}

trait TextWidth {
    fn fonts_text_width(&self, text: &str) -> f32;
}

impl TextWidth for egui::Ui {
    fn fonts_text_width(&self, text: &str) -> f32 {
        self.painter()
            .layout_no_wrap(text.to_owned(), FontId::new(15.5, theme::semibold()), Color32::WHITE)
            .size()
            .x
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui_root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui_root.ctx().clone();
        if let Some(scene) = self.shots.as_mut().and_then(|shots| shots.drive(&ctx, SHOT_SCENES)) {
            self.show_scene(scene);
        }
        self.tick(&ctx);

        // Closing the window while recording sends it to the tray instead.
        if self.shots.is_none()
            && ctx.input(|i| i.viewport().close_requested())
            && self.hub.controller.live.phase() != Phase::Idle
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            tray::hide_main_window();
        }

        let p = theme::palette(&ctx);
        egui::Panel::bottom("footer")
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(16, 8)))
            .show(ui_root, |ui| self.footer(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::same(16)))
            .show(ui_root, |ui| self.main_ui(ui));
        self.options_window(&ctx, p);
        self.feedback.show(&ctx, &self.version, self.shots.is_some());
        if self.shots.is_none() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}
