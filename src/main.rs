//! App Audio Recorder - Record Sound from One App - Record the sound of one app, such as a browser, game or call, to MP3 or WAV. No driver, no other sounds.
//!
//!   app_audio_recorder.exe                 open the app
//!   app_audio_recorder.exe --auto-update   internal: background update check/download
//!   app_audio_recorder.exe --shots <dir>   write screenshots of made-up scenes, then exit
//!                                 (add --theme dark for the dark look)

#![windows_subsystem = "windows"]

mod app;
mod apps;
mod cli;
mod encoder;
mod feedback;
mod files;
mod hub;
mod i18n;
mod license;
mod mixer;
mod recorder;
mod settings;
mod shots;
mod theme;
mod tray;
mod update;
mod wasapi;

fn main() {
    // First thing, always: Velopack may need to run an install/uninstall/
    // update hook and exit before any of our own argument handling runs.
    update::run_app_hooks();

    let args: Vec<String> = std::env::args().skip(1).collect();

    // The detached child spawned below; must not spawn another.
    if args.first().map(String::as_str) == Some("--auto-update") {
        update::run_background_update();
        return;
    }
    if !args.iter().any(|a| a == "--shots") {
        update::maybe_spawn_background_update();
    }

    if let Err(e) = app::run(args) {
        eprintln!("{e}");
    }
}
