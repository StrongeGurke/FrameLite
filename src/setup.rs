//! Installing, updating and removing FrameLite.
//!
//! There is no separate installer: the program acts as one when its file name contains "setup", and
//! copies itself. What it looks like is in `app::popup`. Everything is installed for the current user
//! only.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{fs, thread};

use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use crate::engine::Flag;
use crate::{app, control_window, library, player_status, tray};

const UNINSTALL_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\frame-lite");
/// `IPresentationManager` exists since the first release of Windows 11.
const WINDOWS_11: u32 = 22000;

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
        .join("Programs")
        .join("frame-lite")
}

fn installed_exe() -> PathBuf {
    install_dir().join("frame-lite.exe")
}

fn start_menu() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
        .join("Microsoft\\Windows\\Start Menu\\Programs")
}

fn shortcut() -> PathBuf {
    start_menu().join("FrameLite.lnk")
}

/// Up to version 0.3.0 the program was called "frame-lite". Its file, folder and registry names
/// stay that way, so updates keep working; only the old shortcut has to go.
fn remove_old_shortcut() {
    let _ = fs::remove_file(start_menu().join("frame-lite.lnk"));
}

pub fn is_installed() -> bool {
    std::env::current_exe()
        .is_ok_and(|exe| library::normalized(&exe) == library::normalized(&installed_exe()))
}

/// Whether there is an installed FrameLite, no matter which version.
pub fn installed() -> bool {
    installed_exe().is_file()
}

/// Browsers rename repeated downloads to "frame-lite-setup (1).exe", so part of the name is enough.
pub fn is_setup(exe: &Path) -> bool {
    exe.file_stem()
        .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("setup"))
}

// ---------------------------------------------------------------- Installing and removing

/// Ends a running FrameLite with its window, and waits until their file is free.
fn quit_running() {
    for window in [app::window(), control_window()].into_iter().flatten() {
        // SAFETY: closes a window of ours in another process; the handle is closed again.
        unsafe {
            let mut id = 0;
            GetWindowThreadProcessId(window, Some(&mut id));
            let process = OpenProcess(PROCESS_SYNCHRONIZE, false, id);
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            if let Ok(process) = process {
                WaitForSingleObject(process, 5000);
                let _ = CloseHandle(process);
            }
        }
    }
}

/// Installs this program and starts it, with `args`.
pub fn install(autostart: bool, args: &[&str]) -> std::io::Result<()> {
    // SAFETY: once per thread is enough; more often does no harm.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    quit_running();
    let exe = installed_exe();
    fs::create_dir_all(install_dir())?;
    // Not `fs::copy`: that would also copy the "downloaded from the internet" mark, and Windows
    // would ask again at every start.
    let program = fs::read(std::env::current_exe()?)?;
    // The old program stays usable until the new one is completely written.
    let new = exe.with_extension("new");
    fs::write(&new, &program)?;
    let mut result = fs::rename(&new, &exe);
    for _ in 0..25 {
        if result.is_ok() {
            break;
        }
        // A virus scanner or a closing dialog may still hold the old file for a moment.
        thread::sleep(Duration::from_millis(200));
        result = fs::rename(&new, &exe);
    }
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result?;
    create_shortcut(&exe)?;
    remove_old_shortcut();
    register(&exe, program.len());
    tray::set_autostart(autostart.then_some(&exe));
    start_installed(args)
}

/// Starts the installed program and waits until the player is there.
pub fn start_installed(args: &[&str]) -> std::io::Result<()> {
    // Otherwise the new process could not bring its window to the front.
    // SAFETY: no pointers involved.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    Command::new(installed_exe())
        .args(args)
        .current_dir(install_dir())
        .spawn()?;
    for _ in 0..50 {
        if control_window().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(60));
    }
    Ok(())
}

/// Runs in the setup that `update.rs` has downloaded. `version` is what the release promised: if this
/// is a different one, installing it would repeat at every search.
pub fn install_update(version: Option<&str>, quiet: bool) {
    let current = env!("CARGO_PKG_VERSION");
    // Uninstalled in the meantime? Then it must not come back by itself.
    if version != Some(current) || (quiet && !installed()) {
        return;
    }
    let paused = Flag::Paused.is_in(player_status());
    let args: &[&str] = if paused { &["--paused"] } else { &[] };
    let result = install(tray::autostart(), args);
    if let Err(e) = &result {
        let _ = fs::write(library::log_file(), format!("Update: {e}\n"));
        // The old version keeps going.
        let _ = start_installed(args);
    }
    match result {
        _ if quiet => {}
        Ok(()) => {
            let _ = start_installed(&["--updated"]);
        }
        Err(e) => {
            app::message("The update failed", &e.to_string(), &["Close"]);
        }
    }
}

fn create_shortcut(exe: &Path) -> Result<()> {
    if let Some(dir) = shortcut().parent() {
        let _ = fs::create_dir_all(dir);
    }
    // SAFETY: ordinary COM calls; texts live through the calls.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetArguments(w!("--open"))?;
        link.SetWorkingDirectory(&HSTRING::from(install_dir().as_path()))?;
        link.SetDescription(w!("Video wallpapers for your desktop"))?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(shortcut().as_path()), true)
    }
}

/// Makes FrameLite appear under "Installed apps" in the Windows settings.
fn register(exe: &Path, size: usize) {
    let exe = exe.display();
    let texts = [
        (w!("DisplayName"), "FrameLite".to_owned()),
        (w!("DisplayVersion"), env!("CARGO_PKG_VERSION").to_owned()),
        (w!("Publisher"), "StrongeGurke".to_owned()),
        (w!("DisplayIcon"), format!("{exe}")),
        (w!("InstallLocation"), install_dir().display().to_string()),
        (w!("URLInfoAbout"), env!("CARGO_PKG_REPOSITORY").to_owned()),
        (w!("UninstallString"), format!("\"{exe}\" --uninstall")),
        (
            w!("QuietUninstallString"),
            format!("\"{exe}\" --uninstall --quiet"),
        ),
    ];
    for (name, text) in texts {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // SAFETY: the value is null-terminated UTF-16 and lives through the call.
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                UNINSTALL_KEY,
                name,
                REG_SZ.0,
                Some(text.as_ptr().cast()),
                (text.len() * 2) as u32,
            );
        }
    }
    let numbers = [
        (w!("EstimatedSize"), (size / 1024) as u32),
        (w!("NoModify"), 1),
        (w!("NoRepair"), 1),
    ];
    for (name, number) in numbers {
        // SAFETY: the value is a u32 that lives through the call.
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                UNINSTALL_KEY,
                name,
                REG_DWORD.0,
                Some((&raw const number).cast()),
                4,
            );
        }
    }
}

pub fn uninstall(quiet: bool) {
    if quiet {
        remove();
    } else if !app::uninstall() {
        return;
    }
    // A running program cannot delete itself, so a command prompt does it a moment later. It
    // removes the folder only if nothing else is in it.
    let (exe, dir) = (installed_exe(), install_dir());
    let (exe, dir) = (exe.display(), dir.display());
    let _ = Command::new("cmd.exe")
        .raw_arg(format!(
            "/d /c \"for /l %i in (1,1,15) do @if exist \"{exe}\" (ping -n 2 127.0.0.1 >nul & del /f /q \"{exe}\") & rd \"{dir}\"\""
        ))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
}

/// Removes everything except the program itself.
pub fn remove() {
    quit_running();
    tray::set_autostart(None);
    let _ = fs::remove_file(shortcut());
    remove_old_shortcut();
    // SAFETY: deletes only our own key.
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL_KEY);
    }
    library::remove_data();
}

/// Shows the setup until it is finished or closed.
pub fn run() {
    if windows_build() < WINDOWS_11 {
        app::message(
            "FrameLite needs Windows 11",
            "It uses a part of Windows that older versions do not have.",
            &["Close"],
        );
        return;
    }
    app::setup();
}

fn windows_build() -> u32 {
    let mut text = [0u16; 16];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: `text` is writable and `bytes` long.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let text = String::from_utf16_lossy(&text);
    match (result.is_ok(), text.trim_end_matches('\0').parse()) {
        (true, Ok(build)) => build,
        // Rather let someone try than turn them away by mistake.
        _ => u32::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_download_starts_the_setup() {
        for name in ["frame-lite-setup.exe", "Frame-Lite-Setup (1).exe"] {
            assert!(is_setup(Path::new(name)), "{name}");
        }
        assert!(!is_setup(Path::new("C:\\setup\\frame-lite.exe")));
        assert!(!is_setup(&installed_exe()));
    }

    #[test]
    fn this_windows_is_recognized() {
        assert!((10_000..100_000).contains(&windows_build()));
    }
}
