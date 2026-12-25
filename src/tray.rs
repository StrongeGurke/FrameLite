//! Tray icon, menu, autostart and file picker.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::library::{self, Wallpaper, normalized};
use crate::ui;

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
    Show(PathBuf),
    OpenFile,
    TogglePause,
    ToggleAutostart,
    ToggleDarkMode,
    ToggleAutoUpdate,
    CheckForUpdates,
    Quit,
}

/// Shows the menu and waits for a choice.
pub fn menu(
    hwnd: HWND,
    mut list: Vec<Wallpaper>,
    current: Option<&Path>,
    paused: bool,
) -> Option<Command> {
    const OPEN: usize = 1;
    const PAUSE: usize = 2;
    const AUTOSTART: usize = 3;
    const DARK_MODE: usize = 4;
    const AUTO_UPDATE: usize = 5;
    const CHECK_UPDATES: usize = 6;
    const QUIT: usize = 7;
    const FIRST: usize = 100;
    let current = current.map(normalized);
    let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: the menu is created and destroyed here; texts live through the calls.
    let picked = unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, w) in list.iter().enumerate() {
            let on = current == Some(normalized(&w.video));
            // A single & would mark a keyboard shortcut.
            let title = HSTRING::from(w.title.replace('&', "&&"));
            let _ = AppendMenuW(menu, MF_STRING | check(on), FIRST + i, &title);
        }
        if !list.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open video file…"));
        let _ = AppendMenuW(menu, MF_STRING | check(paused), PAUSE, w!("Pause"));
        let _ = AppendMenuW(
            menu,
            MF_STRING | check(autostart()),
            AUTOSTART,
            w!("Start with Windows"),
        );
        let dark = check(ui::dark_mode());
        let _ = AppendMenuW(menu, MF_STRING | dark, DARK_MODE, w!("Dark mode"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            MF_STRING | check(library::load_auto_update()),
            AUTO_UPDATE,
            w!("Install updates automatically"),
        );
        let _ = AppendMenuW(menu, MF_STRING, CHECK_UPDATES, w!("Check for updates…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        ui::apply_to_menus();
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
        OPEN => Some(Command::OpenFile),
        PAUSE => Some(Command::TogglePause),
        AUTOSTART => Some(Command::ToggleAutostart),
        DARK_MODE => Some(Command::ToggleDarkMode),
        AUTO_UPDATE => Some(Command::ToggleAutoUpdate),
        CHECK_UPDATES => Some(Command::CheckForUpdates),
        QUIT => Some(Command::Quit),
        i if i >= FIRST => Some(Command::Show(list.swap_remove(i - FIRST).video)),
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

pub fn toggle_autostart() {
    if autostart() {
        set_autostart(None);
    } else if let Ok(exe) = std::env::current_exe() {
        set_autostart(Some(&exe));
    }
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

/// The file dialog. It loads half of Explorer, so the player runs it in a child process.
pub fn pick_file(owner: Option<HWND>) -> Option<PathBuf> {
    let filter: Vec<u16> = "Videos\0*.mp4;*.m4v;*.mov;*.mkv;*.webm;*.avi;*.wmv\0\0"
        .encode_utf16()
        .collect();
    ui::apply_to_menus();
    let mut file = [0u16; 1024];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };
    // SAFETY: all pointers in `dialog` live through the call.
    unsafe { GetOpenFileNameW(&mut dialog) }.as_bool().then(|| {
        let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        PathBuf::from(String::from_utf16_lossy(&file[..len]))
    })
}

pub fn error_box(text: &str) {
    ui::message(None, text, &["OK"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_accepts_the_embedded_icon() {
        // SAFETY: `ICON` is a complete PNG, and the icon is released right away.
        unsafe {
            let icon = CreateIconFromResourceEx(ICON, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR);
            DestroyIcon(icon.unwrap()).unwrap();
        }
    }
}
