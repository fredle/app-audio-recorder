# App Audio Recorder

Record the sound of one app, such as a browser, game or call, to MP3 or WAV. No driver, no other sounds.

Windows sound recorders capture the microphone or the whole system mix, so notifications, music and other apps end up in the recording. App Audio Recorder uses the process-loopback capture built into Windows 10 (version 2004 and later) to take the sound of just the app you tick, plus the processes it starts, such as a browser's helper processes. Nothing is installed besides the app.

## What it does

- Lists the apps that have an audio session, one row per app with its icon and a live level, refreshed continuously. Tick one or several; several apps are mixed into one file.
- Optionally adds the microphone, with its own level, for calls.
- Saves MP3 (128, 192 or 320 kbps, encoded by Windows) or WAV, into a folder you choose. File names come from the app and the time, and an existing file is never overwritten.
- Record, pause and stop, with the elapsed time, the file size and a live level meter. Optional auto-stop after a number of minutes, and skipping silence at the start.
- A tray icon while recording and a global shortcut (Ctrl + Alt + a key you choose, R by default) to start and stop. Closing the window while recording sends it to the tray and the recording goes on.
- A list of your recordings: play, show in folder, rename, move to the Recycle Bin.
- Says so when Windows is older than Windows 10 version 2004 (build 19041), and when a capture stays silent. Protected video in a browser is silent by design, and some apps play their sound through another process. The app does not try to get around copy protection.
- 14 languages: English, German, French, Spanish, Italian, Portuguese, Dutch, Polish, Turkish, Russian, Japanese, Korean, Simplified and Traditional Chinese. It follows the Windows display language and can be changed under More options.

## Install

- Microsoft Store: search for "App Audio Recorder".
- GitHub Releases: download the installer from the [releases page](https://github.com/fredle/app-audio-recorder/releases). The app updates itself from there unless you switch off "Automatically update" in the footer.

## Where data lives

- Recordings: `Music\App Audio Recorder` in your user folder, or the folder you pick.
- Settings and the recordings list: `%LOCALAPPDATA%\AppAudioRecorder` (`settings.json`, `recordings.json`).

Uninstalling does not delete your recordings.

## Privacy

- No telemetry, no accounts, no admin rights.
- Audio never leaves your PC. Nothing is uploaded.
- The only network use is the update check against GitHub Releases (about once a day, switchable in the footer) and the "What would make this better?" box, which sends only the note you type and the app version when you press Send.

## Licence limit

The code supports a one-off unlock that lifts a 10-minute limit per recording, checked offline against a signed key. The limit is switched off until a buy link and the signing key's public half are filled in (`BUY_URL` and `PUBLIC_KEY` in `src/license.rs`), so a build never limits recordings without a way to pay.

## Building

```
cargo build --release
cargo test --release
cargo test -- --ignored        # opens a real capture; needs an audio device
cargo run --release -- --shots target/shots [--theme dark] [--lang de]
pwsh -NoProfile -File assets/make-icon.ps1
```

Rust 2024, egui/eframe 0.36, the `windows` crate for WASAPI, Media Foundation, the tray and the Recycle Bin.
