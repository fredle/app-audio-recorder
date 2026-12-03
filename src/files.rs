//! File names, sizes and the few shell actions on finished recordings.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    FileOpenDialog, IFileOpenDialog, SHFILEOPSTRUCTW, SHFileOperationW, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

pub fn now() -> Stamp {
    let t = unsafe { GetLocalTime() };
    Stamp {
        year: t.wYear,
        month: t.wMonth,
        day: t.wDay,
        hour: t.wHour,
        minute: t.wMinute,
        second: t.wSecond,
    }
}

/// Makes `name` safe as a Windows file name stem.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = trimmed.trim_matches(|c: char| c == '.' || c == ' ');
    let short: String = trimmed.chars().take(80).collect();
    let short = short.trim_end_matches(|c: char| c == '.' || c == ' ').to_owned();
    const RESERVED: [&str; 8] = ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "LPT1", "LPT2"];
    if short.is_empty() || RESERVED.contains(&short.to_ascii_uppercase().as_str()) {
        "Recording".to_owned()
    } else {
        short
    }
}

/// `Chrome 2026-12-03 14-05-09`, from the app name and the time.
pub fn base_name(app: &str, t: Stamp) -> String {
    format!(
        "{} {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        safe_name(app),
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second
    )
}

/// A path in `dir` that does not exist yet: `stem.ext`, then `stem (2).ext`.
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}).{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// `m:ss`, or `h:mm:ss` from an hour on.
pub fn format_duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// `812 KB`, `4.2 MB`, `1.30 GB`.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB * KB {
        format!("{} KB", (b / KB).round() as u64)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

/// Where recordings go until the user picks a folder.
pub fn default_folder() -> PathBuf {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Music").join("App Audio Recorder")
}

/// Renames a recording to `new_stem`, keeping its extension. Never replaces
/// another file. Returns the new path.
pub fn rename(path: &Path, new_stem: &str) -> Result<PathBuf, String> {
    let stem = safe_name(new_stem);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let dir = path.parent().ok_or("No folder")?;
    let target = dir.join(format!("{stem}.{ext}"));
    if target == path {
        return Ok(target);
    }
    if target.exists() {
        return Err("A file with that name already exists.".to_owned());
    }
    std::fs::rename(path, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// Moves a file to the Recycle Bin.
pub fn recycle(path: &Path) -> Result<(), String> {
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0) as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code == 0 && !op.fAnyOperationsAborted.as_bool() {
        Ok(())
    } else {
        Err(format!("Windows could not move the file to the Recycle Bin ({code})."))
    }
}

/// Opens the file in the default player.
pub fn play(path: &Path) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Shows the file selected in Explorer.
pub fn reveal(path: &Path) {
    let args = format!("/select,\"{}\"", path.display());
    unsafe {
        ShellExecuteW(None, w!("open"), w!("explorer.exe"), &HSTRING::from(args), None, SW_SHOWNORMAL);
    }
}

/// Opens a web address in the default browser.
pub fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

/// Asks for a folder with Windows' own dialog. `None` if cancelled.
pub fn pick_folder() -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Opens a folder in Explorer.
pub fn open_folder(dir: &Path) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(dir.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("Chrome: tab/1?"), "Chrome tab 1");
        assert_eq!(safe_name("  ...  "), "Recording");
        assert_eq!(safe_name("con"), "Recording");
        assert_eq!(safe_name("a.b."), "a.b");
        assert_eq!(safe_name(&"x".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn base_name_has_app_and_time() {
        let t = Stamp { year: 2026, month: 12, day: 3, hour: 9, minute: 5, second: 7 };
        assert_eq!(base_name("Spotify", t), "Spotify 2026-12-03 09-05-07");
        assert_eq!(base_name("", t), "Recording 2026-12-03 09-05-07");
    }

    #[test]
    fn unique_paths_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("aar-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_path(&dir, "a", "mp3");
        assert_eq!(first, dir.join("a.mp3"));
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(&dir, "a", "mp3");
        assert_eq!(second, dir.join("a (2).mp3"));
        std::fs::write(&second, b"x").unwrap();
        assert_eq!(unique_path(&dir, "a", "mp3"), dir.join("a (3).mp3"));
        // Renaming onto an existing file is refused, to a free name works.
        assert!(rename(&first, "a (2)").is_err());
        let renamed = rename(&first, "b").unwrap();
        assert_eq!(renamed, dir.join("b.mp3"));
        assert_eq!(rename(&renamed, "b").unwrap(), renamed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn durations_and_sizes_read_naturally() {
        assert_eq!(format_duration(5), "0:05");
        assert_eq!(format_duration(125), "2:05");
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(format_size(0), "0 KB");
        assert_eq!(format_size(812 * 1024), "812 KB");
        assert_eq!(format_size(4_400_000), "4.2 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }
}
