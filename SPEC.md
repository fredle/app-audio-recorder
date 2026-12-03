# App Audio Recorder - Record Sound from One App

Record the sound of one app, such as a browser, game or call, to MP3 or WAV. No driver, no other sounds.

## Problem

Windows sound recorders capture the microphone or the whole system mix, so notifications, music and other apps end up in the recording. Recording one app on its own needs a virtual audio cable or OBS. Since Windows 10 2004 the process-loopback API can capture a single process tree without a driver, but no Store app offers it. Mac users pay for this (Audio Hijack, Piezo).

## Features (1.0)

- List apps that are playing or can play sound (one row per process, with icon and name, refreshed live, with a level meter each); pick one or several to record
- Capture each chosen app with WASAPI process loopback (AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, include the process tree so browser child processes are caught); several apps mix into one file
- Optional: add the microphone as a second source (for calls), with its own level
- Save as MP3 (128/192/320 kbps, encoded through Media Foundation as in mp3-converter) or WAV; file name from app name and time, into a chosen folder, never overwriting
- Record, pause, stop; elapsed time and file size; a big live level meter; optional auto-stop after a set time and skip silence at start
- Tray icon while recording, global hotkey to start/stop (configurable), stays recording when the window is closed to tray
- Recordings list in the window: play, open folder, rename, delete to Recycle Bin
- Clear message when the OS is older than Windows 10 2004 (build 19041), and a hint when a capture stays silent (DRM-protected video in browsers, or the app plays through another process)
- Free: every feature, recordings up to 10 minutes. A one-off unlock (licence key, checked offline, same pattern as heic-webp-converter license.rs) removes the limit
- Ships in the 14 standard languages (i18n.rs pattern)

## Non-goals

- No virtual audio driver
- No video or screen recording
- No editing beyond rename/delete; no cloud upload
- No bypassing DRM: protected streams stay silent and the app says so
- No scheduled recordings in 1.0

## Evidence of demand

- https://apps.microsoft.com/search?query=audio+recorder
- https://apps.microsoft.com/search?query=record+app+audio
- https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_process_loopback_params
- https://rogueamoeba.com/audiohijack/
- Idea search 2026-12-03: six Store searches for audio-recorder phrases show no per-app recorder; leader ~6K ratings; 2025 entrants gain 9-14 ratings/month; OBS and Audacity in the top three
