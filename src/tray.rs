//! The tray icon (shown while recording) and the global hotkey. Both live on
//! a thread of their own with a hidden window, so they keep working when the
//! main window is hidden.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    FindWindowW, GetCursorPos, GetMessageW, HICON, MF_STRING, MSG, PostMessageW,
    RegisterClassW, RegisterWindowMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_HOTKEY,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::hub::Hub;
use crate::recorder::Phase;

/// Window title the main window carries, so the tray can find it.
pub const WINDOW_TITLE: &str = "App Audio Recorder";

const WM_TRAY: u32 = WM_APP + 1;
const WM_SYNC: u32 = WM_APP + 2;
const HOTKEY_ID: i32 = 1;
const MENU_SHOW: usize = 1;
const MENU_TOGGLE: usize = 2;
const MENU_QUIT: usize = 3;

/// Keys that can be chosen for the shortcut (used with Ctrl and Alt).
pub const HOTKEYS: [&str; 36] = [
    "R", "S", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "T", "U",
    "V", "W", "X", "Y", "Z", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10",
];

/// The virtual-key code for a key name from `HOTKEYS`.
pub fn hotkey_vk(key: &str) -> Option<u32> {
    let key = key.trim().to_ascii_uppercase();
    if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=12).contains(&n).then(|| 0x70 + n - 1);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_uppercase() => Some(c as u32),
        _ => None,
    }
}

/// What the tray shows; the window keeps it up to date.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct State {
    pub icon_visible: bool,
    pub hotkey: String,
    pub tip: String,
    pub show: String,
    pub start: String,
    pub stop: String,
    pub quit: String,
}

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();
static STATE: Mutex<Option<State>> = Mutex::new(None);
static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);
static ICON_ADDED: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);

/// Starts the tray thread.
pub fn start(hub: Arc<Hub>) {
    if HUB.set(hub).is_err() {
        return;
    }
    std::thread::spawn(run);
}

/// Tells the tray what to show. Cheap to call every frame.
pub fn update(state: State) {
    {
        let mut current = STATE.lock().unwrap();
        if current.as_ref() == Some(&state) {
            return;
        }
        *current = Some(state);
    }
    let hwnd = TRAY_WINDOW.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}

fn main_window() -> Option<HWND> {
    unsafe { FindWindowW(PCWSTR::null(), &HSTRING::from(WINDOW_TITLE)).ok().filter(|h| !h.0.is_null()) }
}

/// Brings the main window back from the tray.
pub fn show_main_window() {
    if let Some(hwnd) = main_window() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    if let Some(hub) = HUB.get() {
        hub.wake();
    }
}

/// Hides the main window; the tray icon stays.
pub fn hide_main_window() {
    if let Some(hwnd) = main_window() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn make_icon() -> Option<HICON> {
    let rgba = include_bytes!("../assets/icon-64.rgba");
    let mut bgra = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
    }
    let mask = vec![0u8; 64 * 64 / 8];
    unsafe { CreateIcon(None, 64, 64, 1, 32, mask.as_ptr(), bgra.as_ptr()).ok() }
}

fn tip_buffer(text: &str) -> [u16; 128] {
    let mut buf = [0u16; 128];
    for (slot, unit) in buf.iter_mut().zip(text.encode_utf16().take(127)) {
        *slot = unit;
    }
    buf
}

fn notify(hwnd: HWND, message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, tip: &str) -> bool {
    static ICON: Mutex<Option<isize>> = Mutex::new(None);
    let icon = {
        let mut slot = ICON.lock().unwrap();
        if slot.is_none() {
            *slot = make_icon().map(|i| i.0 as isize);
        }
        slot.map(|i| HICON(i as *mut _))
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon.unwrap_or_default(),
        szTip: tip_buffer(tip),
        ..Default::default()
    };
    unsafe { Shell_NotifyIconW(message, &mut data).as_bool() }
}

fn sync(hwnd: HWND) {
    let Some(state) = STATE.lock().unwrap().clone() else { return };
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        if let Some(vk) = hotkey_vk(&state.hotkey) {
            let _ = RegisterHotKey(Some(hwnd), HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, vk);
        }
    }
    let added = ICON_ADDED.load(Ordering::Relaxed);
    if state.icon_visible && !added {
        ICON_ADDED.store(notify(hwnd, NIM_ADD, &state.tip), Ordering::Relaxed);
    } else if state.icon_visible {
        notify(hwnd, NIM_MODIFY, &state.tip);
    } else if added {
        notify(hwnd, NIM_DELETE, "");
        ICON_ADDED.store(false, Ordering::Relaxed);
    }
}

fn show_menu(hwnd: HWND) {
    let Some(state) = STATE.lock().unwrap().clone() else { return };
    let Some(hub) = HUB.get() else { return };
    let recording = hub.controller.live.phase() != Phase::Idle;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_SHOW, &HSTRING::from(state.show.as_str()));
        let toggle = if recording { &state.stop } else { &state.start };
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE, &HSTRING::from(toggle.as_str()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, &HSTRING::from(state.quit.as_str()));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match chosen.0 as usize {
            MENU_SHOW => show_main_window(),
            MENU_TOGGLE => hub.toggle(),
            MENU_QUIT => {
                hub.controller.stop_and_wait();
                std::process::exit(0);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_TRAY => {
            match (lparam.0 as u32) & 0xFFFF {
                WM_LBUTTONUP => show_main_window(),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_SYNC => {
            sync(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(hub) = HUB.get() {
                hub.toggle();
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) as u32 => {
            // Explorer restarted: its tray lost our icon.
            ICON_ADDED.store(false, Ordering::Relaxed);
            sync(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn run() {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = w!("AppAudioRecorderTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")) as isize, Ordering::Relaxed);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("App Audio Recorder tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        TRAY_WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
        sync(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_map_to_virtual_keys() {
        assert_eq!(hotkey_vk("R"), Some(0x52));
        assert_eq!(hotkey_vk("r"), Some(0x52));
        assert_eq!(hotkey_vk("F1"), Some(0x70));
        assert_eq!(hotkey_vk("F12"), Some(0x7B));
        assert_eq!(hotkey_vk("F13"), None);
        assert_eq!(hotkey_vk("1"), None);
        assert_eq!(hotkey_vk(""), None);
    }

    #[test]
    fn every_offered_key_is_valid_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for key in HOTKEYS {
            assert!(hotkey_vk(key).is_some(), "{key}");
            assert!(seen.insert(key), "{key} twice");
        }
    }

    #[test]
    fn tooltips_are_cut_and_terminated() {
        let long = "x".repeat(300);
        let buf = tip_buffer(&long);
        assert_eq!(buf[126], 'x' as u16);
        assert_eq!(buf[127], 0);
    }
}
