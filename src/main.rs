#![windows_subsystem = "windows"]
//! FrameLite: video wallpapers behind the desktop icons, using as little CPU and RAM as possible.
//!
//! One file, several processes: the player runs all the time and stays small. The window (`app`),
//! conversion and updates run in processes of their own, so their memory does not linger.

mod app;
mod audio;
mod desktop;
mod engine;
mod frames;
mod library;
mod menus;
mod net;
mod online;
mod optimize;
mod player;
mod settings;
mod setup;
mod steam;
mod tray;
mod update;
mod video;
mod ytdlp;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use desktop::Rect;
use engine::*;
use library::Selection;
use settings::Settings;

/// Selection or settings have changed.
pub const WM_RELOAD: u32 = WM_APP + 2;
/// Answers with the state as bits, see `Flag`.
const WM_STATUS: u32 = WM_APP + 3;
/// Pauses (1) or continues (0).
pub const WM_PAUSE: u32 = WM_APP + 5;
/// Shows another wallpaper from the library.
pub const WM_NEXT: u32 = WM_APP + 6;
const MENU_TIMER: usize = 1;
const UPDATE_TIMER: usize = 2;
const SHUFFLE_TIMER: usize = 3;
/// The first search for updates waits until Windows has settled down after signing in.
const FIRST_UPDATE_CHECK_MS: u32 = 60_000;
const UPDATE_CHECK_MS: u32 = 6 * 60 * 60 * 1000;
/// While the window is open, an update would close it, so it waits.
const UPDATE_POSTPONED_MS: u32 = 10 * 60 * 1000;

const CONTROL_CLASS: PCWSTR = w!("frame-lite-control");

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

/// Does nothing while the engine is busy further up the call stack.
fn with_engine<T>(f: impl FnOnce(&mut Engine) -> T) -> Option<T> {
    ENGINE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn create_window(class: PCWSTR, ex: WINDOW_EX_STYLE) -> Result<HWND> {
    // SAFETY: the class is registered and `window_proc` has the right signature.
    unsafe {
        let module = GetModuleHandleW(None)?;
        // The second time around the class already exists; that is not an error.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            ex,
            class,
            class,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        tray::WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => spawn_self(&["--open"]),
            WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        },
        WM_STATUS => return LRESULT(with_engine(|e| e.status()).unwrap_or(0)),
        WM_RELOAD => RELOAD.store(true, Relaxed),
        WM_PAUSE => {
            with_engine(|e| e.user_paused = wp.0 != 0);
        }
        WM_NEXT => {
            with_engine(Engine::shuffle);
        }
        WM_DISPLAYCHANGE => REBUILD.store(true, Relaxed),
        WM_TIMER if wp.0 == MENU_TIMER => {
            with_engine(Engine::tick);
        }
        WM_TIMER if wp.0 == UPDATE_TIMER => update_due(hwnd),
        WM_TIMER if wp.0 == SHUFFLE_TIMER => {
            with_engine(|e| {
                // The timer stands still while the PC sleeps, and people change things by hand.
                if e.shuffle_in() == Some(Duration::ZERO) {
                    e.shuffle();
                }
                e.reschedule = true;
            });
        }
        WM_WTSSESSION_CHANGE => match wp.0 as u32 {
            WTS_SESSION_LOCK => LOCKED.store(true, Relaxed),
            WTS_SESSION_UNLOCK => LOCKED.store(false, Relaxed),
            _ => {}
        },
        WM_POWERBROADCAST if wp.0 as u32 == PBT_APMPOWERSTATUSCHANGE => {
            with_engine(Engine::power_changed);
            return LRESULT(1);
        }
        WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => {
            // SAFETY: for this message `lp` points to the structure.
            let setting = unsafe { &*(lp.0 as *const POWERBROADCAST_SETTING) };
            match setting.PowerSetting {
                GUID_CONSOLE_DISPLAY_STATE => DISPLAY_OFF.store(setting.Data[0] == 0, Relaxed),
                GUID_POWER_SAVING_STATUS => SAVER.store(setting.Data[0] != 0, Relaxed),
                _ => {}
            }
            return LRESULT(1);
        }
        WM_CLOSE | WM_ENDSESSION => {
            tray::remove_icon(hwnd);
            // SAFETY: only ends our own message loop.
            unsafe { PostQuitMessage(0) };
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Relaxed) => {
            tray::add_icon(hwnd);
            REBUILD.store(true, Relaxed);
        }
        // SAFETY: default handling.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

unsafe extern "system" fn on_window_event(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    CHECK_COVER.store(true, Relaxed);
}

pub fn spawn_self(args: &[&str]) {
    // Otherwise the new process could not bring its window to the front.
    // SAFETY: no pointers involved.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).args(args).spawn();
    }
}

fn update_due(hwnd: HWND) {
    let open = app::window().is_some();
    let next = if open {
        UPDATE_POSTPONED_MS
    } else {
        UPDATE_CHECK_MS
    };
    // SAFETY: our own window; replaces the timer that has just fired.
    unsafe { SetTimer(Some(hwnd), UPDATE_TIMER, next, None) };
    if open {
        return;
    }
    // Left over from the last update.
    let _ = std::fs::remove_dir_all(library::update_dir());
    // A copy that was started from somewhere else must not change the installed one.
    if Settings::load().auto_update && setup::is_installed() {
        spawn_self(&["--auto-update"]);
    }
}

fn show_menu(hwnd: HWND) {
    // The menu runs its own message loop; the timer keeps the video going.
    // SAFETY: our own window.
    unsafe { SetTimer(Some(hwnd), MENU_TIMER, 10, None) };
    let paused = with_engine(|e| e.user_paused).unwrap_or(false);
    let picked = tray::menu(hwnd, paused);
    // SAFETY: our own window.
    unsafe {
        let _ = KillTimer(Some(hwnd), MENU_TIMER);
    }
    match picked {
        Some(tray::Command::Open) => spawn_self(&["--open"]),
        Some(tray::Command::Next) => {
            with_engine(Engine::shuffle);
        }
        Some(tray::Command::TogglePause) => {
            with_engine(|e| e.user_paused = !paused);
        }
        Some(tray::Command::Quit) => quit(),
        None => {}
    }
}

/// Closes the window and the player.
pub fn quit() {
    for window in [app::window(), control_window()].into_iter().flatten() {
        // SAFETY: our own windows; if one is already gone, the call merely fails.
        unsafe {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Saves the selection for all monitors. A running FrameLite picks it up immediately.
fn select(path: &Path) -> bool {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let Some(wallpaper) = library::resolve(&path) else {
        app::message(
            "Not a video wallpaper",
            &format!(
                "{}\nScene and web wallpapers are not supported.",
                path.display()
            ),
            &["OK"],
        );
        return false;
    };
    let mut settings = Settings::load();
    if wallpaper.workshop.is_none() && !settings.videos.contains(&wallpaper.video) {
        settings.videos.push(wallpaper.video.clone());
        let _ = settings.save();
    }
    let selection = Selection {
        everywhere: Some(wallpaper.video),
        single: Vec::new(),
    };
    selection.save().is_ok()
}

/// The control window of the running player.
pub fn control_window() -> Option<HWND> {
    // SAFETY: query only.
    unsafe { FindWindowW(CONTROL_CLASS, None) }.ok()
}

pub fn tell_player(msg: u32, value: usize) -> bool {
    // SAFETY: messages the control window of the running instance.
    control_window()
        .is_some_and(|w| unsafe { PostMessageW(Some(w), msg, WPARAM(value), LPARAM(0)) }.is_ok())
}

/// The state of the running instance as bits, 0 if there is none.
pub fn player_status() -> isize {
    let mut status = 0usize;
    if let Some(window) = control_window() {
        // SAFETY: `status` is writable; a hanging player does not block us for long.
        unsafe {
            SendMessageTimeoutW(
                window,
                WM_STATUS,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                500,
                Some(&mut status),
            );
        }
    }
    status as isize
}

fn print_status() {
    const NAMES: [(Flag, &str); 12] = [
        (Flag::Selected, "Video selected"),
        (Flag::GpuInUse, "GPU in use"),
        (Flag::Playing, "Playing"),
        (Flag::Paused, "Paused"),
        (Flag::Covered, "Covered"),
        (Flag::Fullscreen, "Full-screen app"),
        (Flag::Locked, "Locked"),
        (Flag::DisplayOff, "Display off"),
        (Flag::EnergySaver, "Energy saver"),
        (Flag::OnBattery, "On battery"),
        (Flag::Preparing, "Preparing"),
        (Flag::Failed, "Failed"),
    ];
    // As a windowed program FrameLite has no console of its own, so use the caller's.
    // SAFETY: fails harmlessly if the caller has no console or redirects the output.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let status = player_status();
    let mut text = String::new();
    if status == 0 {
        text += "FrameLite is not running\n";
    } else {
        for (flag, name) in NAMES {
            let on = if flag.is_in(status) { "yes" } else { "no" };
            text += &format!("{name}: {on}\n");
        }
        if let Ok(error) = std::fs::read_to_string(library::log_file()) {
            text += &format!("Last error: {}\n", error.trim());
        }
    }
    // If the reader has already hung up, that is not an error.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
}

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    // SAFETY: process settings, before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let has = |name: &str| args.iter().any(|a| a.as_os_str() == name);
    let mut paused = false;
    match args.first().and_then(|a| a.to_str()) {
        None if std::env::current_exe().is_ok_and(|exe| setup::is_setup(&exe)) => {
            return setup::run();
        }
        Some("--uninstall") => return setup::uninstall(has("--quiet")),
        Some("--install-update") => {
            let version = args.get(1).and_then(|a| a.to_str());
            return setup::install_update(version, has("--quiet"));
        }
        // "--menu" is what the shortcut of version 0.4.0 says.
        Some("--open" | "--menu") => return app::run(app::Start::Library),
        Some("--updated") => return app::run(app::Start::Updated),
        Some("--check-for-updates") => return app::run(app::Start::Updates),
        Some("--auto-update") => return update::install_quietly(),
        Some("--paused") => paused = true,
        Some("--optimize") => std::process::exit(optimize_command(&args[1..])),
        Some("--status") => return print_status(),
        Some("--quit") => return quit(),
        Some(_) if !select(&args[0]) => return,
        _ => {}
    }
    if tell_player(WM_RELOAD, 0) || !be_the_only_one() {
        return;
    }
    if let Err(e) = run(paused) {
        app::message("FrameLite could not start", &e.to_string(), &["OK"]);
    }
}

/// Two starts at the same moment, for example by setup and window, must not end in two players.
/// Returns false if there already is one, after telling it what has changed.
fn be_the_only_one() -> bool {
    // SAFETY: the handle stays open on purpose; Windows closes it when the process ends.
    unsafe {
        let mutex = CreateMutexW(None, false, w!("frame-lite-player"));
        if mutex.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
    }
    for _ in 0..30 {
        if tell_player(WM_RELOAD, 0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

pub fn start_media() -> Result<()> {
    // SAFETY: once per process, before any other COM call.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)
    }
}

fn optimize_command(args: &[PathBuf]) -> i32 {
    let [source, dest, max_fps, sizes @ ..] = args else {
        return 2;
    };
    let size = |arg: &PathBuf| {
        let (w, h) = arg.to_str()?.split_once('x')?;
        Some(Rect {
            x: 0,
            y: 0,
            w: w.parse().ok()?,
            h: h.parse().ok()?,
        })
    };
    let max_fps = max_fps.to_str().and_then(|n| n.parse().ok()).unwrap_or(30);
    let monitors: Vec<Rect> = sizes.iter().filter_map(size).collect();
    match start_media().and_then(|()| optimize::run(source, dest, &monitors, max_fps)) {
        Ok(()) => 0,
        Err(e) => e.code().0,
    }
}

fn run(paused: bool) -> Result<()> {
    start_media()?;
    let control = create_window(CONTROL_CLASS, WS_EX_TOOLWINDOW)?;
    // SAFETY: all calls concern our own window or report events to this thread.
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        let _ = WTSRegisterSessionNotification(control, NOTIFY_FOR_THIS_SESSION);
        for setting in [GUID_CONSOLE_DISPLAY_STATE, GUID_POWER_SAVING_STATUS] {
            let _ = RegisterPowerSettingNotification(
                control.into(),
                &setting,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
        }
        for (first, last) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ] {
            SetWinEventHook(
                first,
                last,
                None,
                Some(on_window_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
        }
    }
    // The work takes a few milliseconds per second, but it must be on time: when other programs keep
    // the processor busy, a normal thread gets its turn up to 30 ms late and the video stutters.
    // SAFETY: affects only this thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    tray::add_icon(control);
    ENGINE.with(|cell| *cell.borrow_mut() = Some(Engine::new(paused)));
    // SAFETY: a timer of our own window.
    unsafe { SetTimer(Some(control), UPDATE_TIMER, FIRST_UPDATE_CHECK_MS, None) };

    // SAFETY: the timer belongs to this loop and lives until the process ends.
    let timer = unsafe {
        CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )?
    };
    let mut told = 0;
    loop {
        let mut msg = MSG::default();
        // SAFETY: standard message loop. The engine is not borrowed while it runs.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    if let Some(mut engine) = ENGINE.with(|cell| cell.borrow_mut().take()) {
                        engine.stop();
                    }
                    return Ok(());
                }
                DispatchMessageW(&msg);
            }
        }
        let next = with_engine(|engine| {
            let next = engine.tick();
            let status = engine.status();
            if status != told || std::mem::take(&mut engine.news) {
                told = status;
                app::notify();
            }
            if std::mem::take(&mut engine.reschedule) {
                schedule_shuffle(control, engine.shuffle_in());
            }
            next
        });
        // SAFETY: `timer` is valid; this waits for it or for the next message.
        unsafe {
            let handles = [timer];
            let handles = if let Some(at) = next.flatten() {
                let wait = at.saturating_duration_since(Instant::now()).as_nanos() / 100;
                // Negative means relative to now.
                SetWaitableTimer(timer, &-(wait.max(1) as i64), 0, None, None, false)?;
                &handles[..]
            } else {
                &[]
            };
            MsgWaitForMultipleObjectsEx(Some(handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

fn schedule_shuffle(control: HWND, due: Option<Duration>) {
    // SAFETY: a timer of our own window; setting it again replaces it.
    unsafe {
        match due {
            Some(due) => {
                let ms = due.as_millis().clamp(1000, 24 * 60 * 60 * 1000) as u32;
                SetTimer(Some(control), SHUFFLE_TIMER, ms, None);
            }
            None => {
                let _ = KillTimer(Some(control), SHUFFLE_TIMER);
            }
        }
    }
}
