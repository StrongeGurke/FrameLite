//! Tray icon, menu, autostart and file picker.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::menus;
use crate::settings::Settings;

const ICON: &[u8] = include_bytes!("../assets/tray.png");
pub const WM_TRAY: u32 = WM_APP + 1;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("frame-lite");

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

pub fn add_icon(hwnd: HWND) {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    // SAFETY: `ICON` is a complete PNG; 0x00030000 is the required version.
    unsafe {
        data.hIcon = CreateIconFromResourceEx(ICON, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR)
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
        for (to, from) in data.szTip.iter_mut().zip("FrameLite".encode_utf16()) {
            *to = from;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
        // The taskbar has its own copy.
        let _ = DestroyIcon(data.hIcon);
    }
}

pub fn remove_icon(hwnd: HWND) {
    // SAFETY: `data` is complete.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
    }
}

pub enum Command {
    Open,
    TogglePause,
    Next,
    Quit,
}

/// Shows the menu and waits for a choice. Everything else is in the window.
pub fn menu(hwnd: HWND, paused: bool) -> Option<Command> {
    const OPEN: usize = 1;
    const PAUSE: usize = 2;
    const NEXT: usize = 3;
    const QUIT: usize = 4;
    // SAFETY: the menu is created and destroyed here; texts live through the calls.
    let picked = unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open FrameLite"));
        let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let check = if paused { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, PAUSE, w!("Pause"));
        let _ = AppendMenuW(menu, MF_STRING, NEXT, w!("Next wallpaper"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        menus::color(Settings::load().dark);
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without being in the foreground, the menu would not close on a click elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        picked.0 as usize
    };
    match picked {
        OPEN => Some(Command::Open),
        PAUSE => Some(Command::TogglePause),
        NEXT => Some(Command::Next),
        QUIT => Some(Command::Quit),
        _ => None,
    }
}

pub fn autostart() -> bool {
    // SAFETY: only asks whether the value exists.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    }
    .is_ok()
}

/// Starts `exe` with Windows from now on, or nothing.
pub fn set_autostart(exe: Option<&Path>) {
    // SAFETY: the value is null-terminated UTF-16 and lives through the call.
    unsafe {
        let Some(exe) = exe else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
            return;
        };
        let line: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            REG_SZ.0,
            Some(line.as_ptr().cast()),
            (line.len() * 2) as u32,
        );
    }
}

/// The file dialog for one or several videos.
pub fn pick_files(owner: Option<HWND>) -> Vec<PathBuf> {
    let filter: Vec<u16> = "Videos\0*.mp4;*.m4v;*.mov;*.mkv;*.webm;*.avi;*.wmv\0\0"
        .encode_utf16()
        .collect();
    let mut names = vec![0u16; 32 << 10];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(names.as_mut_ptr()),
        nMaxFile: names.len() as u32,
        Flags: OFN_FILEMUSTEXIST
            | OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY
            | OFN_ALLOWMULTISELECT,
        ..Default::default()
    };
    // SAFETY: all pointers in `dialog` live through the call.
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return Vec::new();
    }
    split_names(&names)
}

/// One file comes as its path; several as their folder and then the names, each ending with a zero.
fn split_names(names: &[u16]) -> Vec<PathBuf> {
    let mut parts = names
        .split(|&c| c == 0)
        .take_while(|p| !p.is_empty())
        .map(|p| PathBuf::from(String::from_utf16_lossy(p)));
    let Some(first) = parts.next() else {
        return Vec::new();
    };
    let files: Vec<_> = parts.map(|name| first.join(name)).collect();
    if files.is_empty() { vec![first] } else { files }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_or_several_files_are_understood() {
        let split = |text: &str| split_names(&text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(split("C:\\a b.mp4\0\0\0"), [PathBuf::from("C:\\a b.mp4")]);
        assert_eq!(
            split("D:\\v\0a.mp4\0b.mp4\0\0x"),
            [PathBuf::from("D:\\v\\a.mp4"), PathBuf::from("D:\\v\\b.mp4")]
        );
        assert!(split("\0\0").is_empty());
    }

    #[test]
    fn windows_accepts_the_embedded_icon() {
        // SAFETY: `ICON` is a complete PNG, and the icon is released right away.
        unsafe {
            let icon = CreateIconFromResourceEx(ICON, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR);
            DestroyIcon(icon.unwrap()).unwrap();
        }
    }
}
