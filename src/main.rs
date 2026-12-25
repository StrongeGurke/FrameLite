#![windows_subsystem = "windows"]
//! FrameLite: video wallpapers behind the desktop icons, using as little CPU and RAM as possible.

mod desktop;
mod frames;
mod library;
mod optimize;
mod player;
mod setup;
mod tray;
mod ui;
mod update;
mod video;

use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Media::MediaFoundation::{
    MF_E_NOT_FOUND, MF_VERSION, MFSTARTUP_LITE, MFStartup,
};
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
use windows::core::{Error, HRESULT, PCWSTR, Result, w};

use desktop::{Monitor, Rect};
use frames::Frames;
use player::{Player, Stage};

/// How often to check whether windows cover the desktop. Events report most changes at once.
const COVER_CHECK: Duration = Duration::from_secs(1);
/// How long the GPU stays in use after being covered, so quick window switching does not flicker.
const RELEASE_AFTER: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(3);
const CONVERTER_CHECK: Duration = Duration::from_millis(250);

const WM_RELOAD: u32 = WM_APP + 2;
/// Answers with the state as bits, for `--status`.
const WM_STATUS: u32 = WM_APP + 3;
/// The Start menu entry opens the same menu as the tray icon.
const WM_MENU: u32 = WM_APP + 4;
const MENU_TIMER: usize = 1;
const UPDATE_TIMER: usize = 2;
/// The first search for updates waits until Windows has settled down after signing in.
const FIRST_UPDATE_CHECK_MS: u32 = 60_000;
const UPDATE_CHECK_MS: u32 = 6 * 60 * 60 * 1000;
/// The bit for "Paused" in the answer to `WM_STATUS`.
const PAUSED_BIT: isize = 1 << 3;

// The window procedure and hooks only set these flags; the work happens in `App::tick`.
static CHECK_COVER: AtomicBool = AtomicBool::new(true);
static REBUILD: AtomicBool = AtomicBool::new(false);
static RELOAD: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
static SAVER: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

struct App {
    // The stage draws into the window, so it goes first.
    stage: Option<Stage>,
    wall: Option<HWND>,
    monitors: Vec<Monitor>,
    /// The selected video.
    source: Option<PathBuf>,
    player: Option<Player>,
    /// `player` still shows the previous wallpaper.
    outdated: bool,
    /// Frame number to continue from after the GPU was released.
    position: u32,
    running: bool,
    user_paused: bool,
    covered: bool,
    next_check: Instant,
    hidden_since: Option<Instant>,
    retry_at: Option<Instant>,
    /// Failed attempts in a row.
    failures: u32,
    converter: Option<Child>,
    /// Trims memory once, when everything is running after a start.
    trim_at: Option<Instant>,
}

impl App {
    fn new() -> Self {
        let mut app = Self {
            stage: None,
            wall: None,
            monitors: desktop::monitors(),
            source: None,
            player: None,
            outdated: false,
            position: 0,
            running: false,
            user_paused: false,
            covered: false,
            next_check: Instant::now(),
            hidden_since: None,
            retry_at: None,
            failures: 0,
            converter: None,
            trim_at: None,
        };
        app.load();
        app
    }

    fn load(&mut self) {
        let video = library::load_selection()
            .and_then(|p| library::resolve(&p))
            .map(|w| w.video);
        if video != self.source {
            self.source = video;
            self.stop_converter();
            self.position = 0;
            // The old wallpaper keeps playing until the new one is prepared.
            self.outdated = true;
        }
        self.user_paused = false;
        self.retry_at = None;
        self.failures = 0;
    }

    fn status(&self) -> isize {
        let flags = [
            self.source.is_some(),
            self.player.is_some(),
            self.running,
            self.user_paused,
            self.covered,
            LOCKED.load(Relaxed),
            DISPLAY_OFF.load(Relaxed),
            SAVER.load(Relaxed),
            self.converter.is_some(),
        ];
        let bits = flags
            .iter()
            .enumerate()
            .map(|(i, &on)| isize::from(on) << i);
        bits.sum::<isize>() | 1 << 16
    }

    fn stop_converter(&mut self) {
        if let Some(child) = self.converter.take() {
            library::cancel_conversion(child);
        }
    }

    /// Releases the decoder, textures and GPU device. The last picture stays on screen.
    fn release(&mut self) {
        if let Some(player) = self.player.take()
            && !self.outdated
        {
            self.position = player.position();
        }
        self.running = false;
        trim_memory();
    }

    /// Starts over with window and monitors; the player starts on the next `tick`.
    fn rebuild(&mut self) {
        self.release();
        self.stage = None;
        if let Some(wall) = self.wall.take() {
            // SAFETY: our own window; if Explorer already destroyed it, the call merely fails.
            unsafe {
                let _ = DestroyWindow(wall);
            }
        }
        self.monitors = desktop::monitors();
        CHECK_COVER.store(true, Relaxed);
    }

    /// Explorer restarting, driver update, missing file: try again later, less and less often.
    fn fail(&mut self, what: &str, error: &windows::core::Error) -> Option<Instant> {
        log_error(what, error);
        self.rebuild();
        // 3 s, 6 s, 12 s ... up to about 13 minutes: an unreadable video must not keep the GPU busy.
        self.retry_at = Some(Instant::now() + RETRY * (1 << self.failures.min(8)));
        self.failures += 1;
        self.retry_at
    }

    /// Does whatever is due and says when to continue. `None`: not before the next event.
    fn tick(&mut self) -> Option<Instant> {
        if RELOAD.swap(false, Relaxed) {
            self.load();
        }
        if REBUILD.swap(false, Relaxed) {
            self.rebuild();
            // The situation has changed, so do not wait out an earlier failure.
            self.retry_at = None;
            self.failures = 0;
        }
        self.source.as_ref()?;

        let now = Instant::now();
        let off = LOCKED.load(Relaxed) || DISPLAY_OFF.load(Relaxed) || SAVER.load(Relaxed);
        if !off && (CHECK_COVER.swap(false, Relaxed) || now >= self.next_check) {
            self.covered = desktop::all_covered(&self.monitors);
            self.next_check = now + COVER_CHECK;
        }
        if off || self.covered {
            return self.hidden(now, off);
        }
        if self.user_paused && self.stage.is_some() && !self.outdated {
            return self.hidden(now, true);
        }
        self.hidden_since = None;

        let mut wake = None;
        if self.player.is_none() || self.outdated {
            if let Some(at) = self.retry_at.filter(|&at| now < at) {
                wake = Some(at);
            } else {
                match self.start() {
                    Ok(true) => {
                        self.retry_at = None;
                        self.failures = 0;
                    }
                    Ok(false) => {
                        wake = Some(now + CONVERTER_CHECK);
                        self.retry_at = wake;
                    }
                    Err(e) => return self.fail("Start", &e),
                }
            }
        }
        if self.user_paused {
            return wake.or_else(|| self.hidden(now, true));
        }
        let Some(player) = self.player.as_mut() else {
            return wake;
        };
        if !self.running {
            self.running = true;
            player.resume();
        }
        if player.wait().is_zero()
            && let Err(e) = player.advance()
        {
            return self.fail("Playback", &e);
        }
        let due = Instant::now() + player.wait();
        if self.trim_at.is_some_and(|at| now >= at) {
            self.trim_at = None;
            trim_memory();
        }
        Some(due)
    }

    /// Nobody can see the wallpaper, or it is paused: stop at once, release the GPU a little later.
    /// `off`: there is no need to check whether it is still covered.
    fn hidden(&mut self, now: Instant, off: bool) -> Option<Instant> {
        self.running = false;
        // When the display is off, Windows reports it turning back on.
        let poll = (!off).then_some(self.next_check);
        let release_at = *self.hidden_since.get_or_insert(now) + RELEASE_AFTER;
        if self.player.is_none() {
            return poll;
        }
        if now >= release_at {
            self.release();
            return poll;
        }
        Some(poll.map_or(release_at, |p| p.min(release_at)))
    }

    /// Starts the selected wallpaper. `false`: it is still being prepared.
    fn start(&mut self) -> Result<bool> {
        let source = self.source.clone().ok_or_else(Error::empty)?;
        let areas: Vec<_> = self.monitors.iter().map(|m| m.bounds).collect();
        let file = video::cached_path(&source, &areas).ok_or(MF_E_NOT_FOUND)?;
        if let Some(child) = &mut self.converter {
            let Some(status) = child.try_wait()? else {
                return Ok(false);
            };
            self.converter = None;
            if !status.success() {
                return Err(HRESULT(status.code().unwrap_or(-1)).into());
            }
        }
        if Frames::open(&file).is_err() {
            self.converter = Some(spawn_converter(&source, &file, &areas)?);
            return Ok(false);
        }

        // SAFETY: query only.
        let exists = |&w: &HWND| unsafe { IsWindow(Some(w)) }.as_bool();
        let wall = match self.wall.filter(exists) {
            Some(wall) => wall,
            None => {
                let style = WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT;
                self.stage = None;
                let wall = create_window(w!("frame-lite-wallpaper"), style)?;
                self.wall = Some(wall);
                desktop::embed(wall, desktop::bounding(&self.monitors))?;
                wall
            }
        };
        let stage = match self.stage.take() {
            Some(stage) => stage,
            None => Stage::new(wall, &self.monitors)?,
        };
        let stage = self.stage.insert(stage);
        let mut player = Player::new(&file, self.position)?;
        // The new pictures replace the old ones only when they are ready.
        player.advance()?;
        stage.show(&player)?;
        self.player = Some(player);
        self.outdated = false;
        self.running = true;
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(wall, SW_SHOWNOACTIVATE);
        }
        self.trim_at = Some(Instant::now() + Duration::from_secs(3));
        Ok(true)
    }
}

fn spawn_converter(source: &Path, dest: &Path, monitors: &[Rect]) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("--optimize")
        .args([source, dest])
        .args(monitors.iter().map(|m| format!("{}x{}", m.w, m.h)))
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0)
        .spawn()
}

/// Keeps only the last error; nothing is written during normal operation.
fn log_error(what: &str, error: &windows::core::Error) {
    let _ = std::fs::write(library::log_file(), format!("{what}: {error}\n"));
}

/// Gives back pages that were only needed during startup.
fn trim_memory() {
    // SAFETY: affects only our own process.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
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
        tray::WM_TRAY if matches!(lp.0 as u32, WM_RBUTTONUP | WM_LBUTTONUP) => show_menu(hwnd),
        WM_MENU => show_menu(hwnd),
        WM_STATUS => {
            let bits = APP.with(|app| {
                app.try_borrow()
                    .ok()
                    .and_then(|a| a.as_ref().map(App::status))
                    .unwrap_or(0)
            });
            return LRESULT(bits);
        }
        WM_RELOAD => RELOAD.store(true, Relaxed),
        WM_DISPLAYCHANGE => REBUILD.store(true, Relaxed),
        WM_TIMER if wp.0 == MENU_TIMER => {
            APP.with(|app| {
                if let Ok(mut app) = app.try_borrow_mut() {
                    app.as_mut().and_then(App::tick);
                }
            });
        }
        WM_TIMER if wp.0 == UPDATE_TIMER => update_due(hwnd),
        WM_WTSSESSION_CHANGE => match wp.0 as u32 {
            WTS_SESSION_LOCK => LOCKED.store(true, Relaxed),
            WTS_SESSION_UNLOCK => LOCKED.store(false, Relaxed),
            _ => {}
        },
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

/// Dialogs and downloads run in a process of their own, so their memory does not linger.
fn spawn_self(arg: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg(arg).spawn();
    }
}

fn update_due(hwnd: HWND) {
    // SAFETY: our own window; replaces the timer that has just fired.
    unsafe { SetTimer(Some(hwnd), UPDATE_TIMER, UPDATE_CHECK_MS, None) };
    // Left over from the last update.
    let _ = std::fs::remove_dir_all(library::update_dir());
    // A copy that was started from somewhere else must not change the installed one.
    if library::load_auto_update() && setup::is_installed() {
        spawn_self("--auto-update");
    }
}

fn show_menu(hwnd: HWND) {
    // The menu runs its own message loop; the timer keeps the video going.
    // SAFETY: our own window.
    unsafe { SetTimer(Some(hwnd), MENU_TIMER, 10, None) };
    let state = APP.with(|app| {
        let app = app.try_borrow().ok()?;
        app.as_ref().map(|a| (a.source.clone(), a.user_paused))
    });
    let (current, paused) = state.unwrap_or_default();
    let picked = tray::menu(hwnd, library::workshop_videos(), current.as_deref(), paused);
    // SAFETY: our own window.
    unsafe {
        let _ = KillTimer(Some(hwnd), MENU_TIMER);
    }
    match picked {
        Some(tray::Command::Show(path)) => {
            let _ = library::save_selection(&path);
            RELOAD.store(true, Relaxed);
        }
        Some(tray::Command::OpenFile) => spawn_self("--pick"),
        Some(tray::Command::CheckForUpdates) => spawn_self("--check-for-updates"),
        Some(tray::Command::ToggleAutoUpdate) => {
            let _ = library::save_auto_update(!library::load_auto_update());
        }
        Some(tray::Command::TogglePause) => APP.with(|app| {
            if let Ok(mut app) = app.try_borrow_mut()
                && let Some(app) = app.as_mut()
            {
                app.user_paused = !app.user_paused;
            }
        }),
        Some(tray::Command::ToggleAutostart) => tray::toggle_autostart(),
        Some(tray::Command::ToggleDarkMode) => {
            let on = !ui::dark_mode();
            ui::set_dark_mode(on);
            let _ = library::save_dark_mode(on);
        }
        // SAFETY: our own window.
        Some(tray::Command::Quit) => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        None => {}
    }
}

/// Saves the selection. A running FrameLite picks it up immediately.
fn select(path: &Path) -> bool {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    if library::resolve(&path).is_none() {
        tray::error_box(&format!(
            "This is not a video wallpaper:\n{}\n\nScene and web wallpapers are not supported.",
            path.display()
        ));
        return false;
    }
    library::save_selection(&path).is_ok()
}

fn notify_running(msg: u32) -> bool {
    // SAFETY: finds and messages the control window of the running instance.
    unsafe {
        // Otherwise its menu could not come to the foreground.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        FindWindowW(w!("frame-lite-control"), None)
            .and_then(|w| PostMessageW(Some(w), msg, WPARAM(0), LPARAM(0)))
            .is_ok()
    }
}

/// The state of the running instance as bits, 0 if there is none.
fn running_status() -> isize {
    // SAFETY: queries the control window of the running instance.
    unsafe {
        FindWindowW(w!("frame-lite-control"), None)
            .map_or(0, |w| SendMessageW(w, WM_STATUS, None, None).0)
    }
}

fn print_status() {
    const NAMES: [&str; 9] = [
        "Video selected",
        "GPU in use",
        "Playing",
        "Paused",
        "Covered",
        "Locked",
        "Display off",
        "Energy saver",
        "Preparing",
    ];
    // As a windowed program FrameLite has no console of its own, so use the caller's.
    // SAFETY: fails harmlessly if the caller has no console or redirects the output.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let bits = running_status();
    let mut text = String::new();
    if bits == 0 {
        text += "FrameLite is not running\n";
    } else {
        for (i, name) in NAMES.iter().enumerate() {
            text += &format!(
                "{name}: {}\n",
                if bits >> i & 1 == 1 { "yes" } else { "no" }
            );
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
    let mut menu = false;
    let mut paused = false;
    match args.first().and_then(|a| a.to_str()) {
        None if std::env::current_exe().is_ok_and(|exe| setup::is_setup(&exe)) => {
            setup::run();
            return;
        }
        Some("--uninstall") => {
            setup::uninstall(args.iter().any(|a| a.as_os_str() == "--quiet"));
            return;
        }
        Some("--install-update") => {
            let quiet = args.iter().any(|a| a.as_os_str() == "--quiet");
            setup::install_update(args.get(1).and_then(|a| a.to_str()), quiet);
            return;
        }
        Some("--check-for-updates") => return update::check(false),
        Some("--auto-update") => return update::check(true),
        Some("--menu") => menu = true,
        Some("--paused") => paused = true,
        Some("--optimize") => std::process::exit(optimize_command(&args[1..])),
        Some("--pick") => {
            if let Some(path) = tray::pick_file(None)
                && select(&path)
            {
                notify_running(WM_RELOAD);
            }
            return;
        }
        Some("--status") => {
            print_status();
            return;
        }
        Some("--quit") => {
            notify_running(WM_CLOSE);
            return;
        }
        Some(_) if !select(&args[0]) => return,
        _ => {}
    }
    if notify_running(if menu { WM_MENU } else { WM_RELOAD }) {
        return;
    }
    if let Err(e) = run(menu, paused) {
        tray::error_box(&format!("FrameLite could not start:\n{e}"));
    }
}

fn start_media() -> Result<()> {
    // SAFETY: once per process, before any other COM call.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)
    }
}

fn optimize_command(args: &[PathBuf]) -> i32 {
    let [source, dest, sizes @ ..] = args else {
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
    let monitors: Vec<Rect> = sizes.iter().filter_map(size).collect();
    match start_media().and_then(|()| optimize::run(source, dest, &monitors)) {
        Ok(()) => 0,
        Err(e) => e.code().0,
    }
}

fn run(menu: bool, paused: bool) -> Result<()> {
    start_media()?;
    let control = create_window(w!("frame-lite-control"), WS_EX_TOOLWINDOW)?;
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
    let mut app = App::new();
    app.user_paused = paused;
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    // SAFETY: a timer of our own window.
    unsafe { SetTimer(Some(control), UPDATE_TIMER, FIRST_UPDATE_CHECK_MS, None) };
    if menu {
        notify_running(WM_MENU);
    }

    // SAFETY: the timer belongs to this loop and lives until the process ends.
    let timer = unsafe {
        CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )?
    };
    loop {
        let mut msg = MSG::default();
        // SAFETY: standard message loop. APP is not borrowed while it runs.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    APP.with(|app| {
                        if let Some(mut app) = app.borrow_mut().take() {
                            app.stop_converter();
                            app.rebuild();
                        }
                    });
                    return Ok(());
                }
                DispatchMessageW(&msg);
            }
        }
        let next = APP.with(|app| app.borrow_mut().as_mut().and_then(App::tick));
        // SAFETY: `timer` is valid; this waits for it or for the next message.
        unsafe {
            let handles = [timer];
            let handles = if let Some(at) = next {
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
