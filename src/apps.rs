//! Finding the apps that play sound: a background thread reads Windows'
//! audio sessions on the default output device several times a second and
//! publishes one row per app, with its icon and current level.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, BITMAP,
    ReleaseDC,
};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, Endpoints::IAudioMeterInformation, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE_ACTIVE, eRender,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{SHGFI_ICON, SHGFI_LARGEICON, SHFILEINFOW, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{Interface, PWSTR};

/// First Windows 10 build with process loopback capture (version 2004).
pub const MIN_BUILD: u32 = 19041;

#[derive(Clone, Debug)]
pub struct Icon {
    pub size: usize,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct AppEntry {
    /// Lowercase exe name, which identifies the app across restarts.
    pub key: String,
    pub name: String,
    /// Process to capture: the top of this app's process tree.
    pub pid: u32,
    /// Current output level, 0.0 to 1.0.
    pub level: f32,
    /// Whether it is playing right now.
    pub playing: bool,
    pub icon: Option<Arc<Icon>>,
}

#[derive(Default)]
pub struct Shared {
    pub apps: Vec<AppEntry>,
}

pub struct Monitor {
    pub shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
}

impl Monitor {
    pub fn start(ctx: eframe::egui::Context) -> Monitor {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::spawn(move || run(shared, stop, ctx));
        }
        Monitor { shared, stop }
    }

    pub fn apps(&self) -> Vec<AppEntry> {
        self.shared.lock().map(|s| s.apps.clone()).unwrap_or_default()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Whether this Windows can capture one app's sound.
pub fn os_supported() -> bool {
    windows_build().is_none_or(|b| b >= MIN_BUILD)
}

pub fn windows_build() -> Option<u32> {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let status = unsafe { RtlGetVersion(&mut info) };
    status.is_ok().then_some(info.dwBuildNumber)
}

/// A readable name for an executable: well-known apps by their product name,
/// others by the file name with a capital.
pub fn pretty_name(exe: &str) -> String {
    let stem = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    let known = match stem.to_ascii_lowercase().as_str() {
        "msedge" => "Microsoft Edge",
        "chrome" => "Google Chrome",
        "firefox" => "Firefox",
        "brave" => "Brave",
        "opera" => "Opera",
        "vivaldi" => "Vivaldi",
        "ms-teams" | "teams" => "Microsoft Teams",
        "zoom" => "Zoom",
        "slack" => "Slack",
        "discord" => "Discord",
        "spotify" => "Spotify",
        "vlc" => "VLC",
        "wmplayer" => "Windows Media Player",
        "applemusic" => "Apple Music",
        "obs64" => "OBS Studio",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) if stem.chars().all(|c| !c.is_uppercase()) => first.to_uppercase().chain(chars).collect(),
        _ => stem.to_owned(),
    }
}

/// Walks up from `pid` while the parent runs the same program, so a browser's
/// helper processes lead back to the main one, whose tree includes them all.
pub fn tree_root(pid: u32, table: &HashMap<u32, (u32, String)>) -> u32 {
    let mut current = pid;
    for _ in 0..16 {
        let Some((parent, name)) = table.get(&current) else { break };
        match table.get(parent) {
            Some((_, parent_name)) if parent_name.eq_ignore_ascii_case(name) && parent != &current => current = *parent,
            _ => break,
        }
    }
    current
}

fn process_table() -> HashMap<u32, (u32, String)> {
    let mut table = HashMap::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return table };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                table.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    table
}

fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; MAX_PATH as usize * 2];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_FORMAT(0), PWSTR(buffer.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        ok.ok()?;
        Some(String::from_utf16_lossy(&buffer[..len as usize]))
    }
}

/// The program's icon as RGBA, or `None` when Windows has none to give.
fn load_icon(path: &str) -> Option<Icon> {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut info = SHFILEINFOW::default();
        let got = SHGetFileInfoW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if got == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let icon = icon_pixels(info.hIcon);
        let _ = DestroyIcon(info.hIcon);
        icon
    }
}

unsafe fn icon_pixels(hicon: HICON) -> Option<Icon> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &mut info).ok()?;
        let color = info.hbmColor;
        let mask = info.hbmMask;
        let result = (|| {
            if color.is_invalid() {
                return None;
            }
            let mut bitmap = BITMAP::default();
            if GetObjectW(color.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bitmap as *mut _ as *mut _)) == 0 {
                return None;
            }
            let (w, h) = (bitmap.bmWidth, bitmap.bmHeight);
            if w <= 0 || h <= 0 || w != h || w > 256 {
                return None;
            }
            let dc = GetDC(None);
            let mut header = BITMAPINFO::default();
            header.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let rows = GetDIBits(dc, color, 0, h as u32, Some(pixels.as_mut_ptr() as *mut _), &mut header, DIB_RGB_COLORS);
            let mut mask_pixels = vec![0u8; (w * h * 4) as usize];
            let mask_rows = if mask.is_invalid() {
                0
            } else {
                GetDIBits(dc, mask, 0, h as u32, Some(mask_pixels.as_mut_ptr() as *mut _), &mut header, DIB_RGB_COLORS)
            };
            ReleaseDC(None, dc);
            if rows == 0 {
                return None;
            }
            let has_alpha = pixels.chunks_exact(4).any(|p| p[3] != 0);
            for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
                p.swap(0, 2);
                if !has_alpha {
                    let transparent = mask_rows != 0 && mask_pixels[i * 4] != 0;
                    p[3] = if transparent { 0 } else { 255 };
                }
            }
            Some(Icon { size: w as usize, rgba: pixels })
        })();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        result
    }
}

fn run(shared: Arc<Mutex<Shared>>, stop: Arc<AtomicBool>, ctx: eframe::egui::Context) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let own = std::process::id();
    let mut table = process_table();
    let mut table_at = Instant::now();
    let mut icons: HashMap<String, Option<Arc<Icon>>> = HashMap::new();
    while !stop.load(Ordering::Relaxed) {
        if table_at.elapsed() > Duration::from_millis(1500) {
            table = process_table();
            table_at = Instant::now();
        }
        let sessions = read_sessions().unwrap_or_default();
        let mut by_key: HashMap<String, AppEntry> = HashMap::new();
        for (pid, level, playing) in sessions {
            if pid == 0 || pid == own {
                continue;
            }
            let root = tree_root(pid, &table);
            let Some((_, exe)) = table.get(&root).or_else(|| table.get(&pid)) else { continue };
            let key = exe.to_ascii_lowercase();
            let entry = by_key.entry(key.clone()).or_insert_with(|| {
                let path = image_path(root).unwrap_or_default();
                let icon = icons
                    .entry(path.clone())
                    .or_insert_with(|| if path.is_empty() { None } else { load_icon(&path).map(Arc::new) })
                    .clone();
                AppEntry { key, name: pretty_name(exe), pid: root, level: 0.0, playing: false, icon }
            });
            entry.level = entry.level.max(level);
            entry.playing |= playing;
        }
        let mut apps: Vec<AppEntry> = by_key.into_values().collect();
        apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        if let Ok(mut s) = shared.lock() {
            s.apps = apps;
        }
        ctx.request_repaint();
        std::thread::sleep(Duration::from_millis(90));
    }
}

/// (pid, peak, playing) for each audio session on every active output device
/// (apps may play to a device other than the default).
fn read_sessions() -> Option<Vec<(u32, f32, bool)>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
        let mut out = Vec::new();
        for d in 0..devices.GetCount().ok()? {
            let Ok(device) = devices.Item(d) else { continue };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(list) = manager.GetSessionEnumerator() else { continue };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(control) = list.GetSession(i) else { continue };
                let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
                if control2.IsSystemSoundsSession().0 == 0 {
                    continue;
                }
                let Ok(pid) = control2.GetProcessId() else { continue };
                let level = control.cast::<IAudioMeterInformation>().and_then(|m| m.GetPeakValue()).unwrap_or(0.0);
                let playing = control.GetState().map(|s| s == AudioSessionStateActive).unwrap_or(false);
                out.push((pid, level, playing));
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_readable() {
        assert_eq!(pretty_name("msedge.exe"), "Microsoft Edge");
        assert_eq!(pretty_name("CHROME.EXE"), "Google Chrome");
        assert_eq!(pretty_name("witcher3.exe"), "Witcher3");
        assert_eq!(pretty_name("FactorioGame.exe"), "FactorioGame");
    }

    #[test]
    fn helper_processes_lead_to_the_main_one() {
        let mut table = HashMap::new();
        table.insert(1, (0, "explorer.exe".to_owned()));
        table.insert(10, (1, "chrome.exe".to_owned()));
        table.insert(11, (10, "chrome.exe".to_owned()));
        table.insert(12, (11, "Chrome.exe".to_owned()));
        assert_eq!(tree_root(12, &table), 10);
        assert_eq!(tree_root(10, &table), 10);
        assert_eq!(tree_root(1, &table), 1);
        assert_eq!(tree_root(99, &table), 99);
    }

    #[test]
    fn this_machine_reports_a_build() {
        assert!(windows_build().is_some());
    }
}
