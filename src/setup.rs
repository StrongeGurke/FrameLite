//! The setup wizard and the uninstaller.
//!
//! There is no separate installer: the program runs this wizard when its file name contains
//! "setup", and then copies itself. Everything is installed for the current user only.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;
use std::{fs, thread};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemServices::{SS_BITMAP, SS_CENTERIMAGE, SS_ICON, SS_NOPREFIX};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use crate::frames::Frames;
use crate::library::{self, Wallpaper};
use crate::{desktop, tray, ui, video};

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

/// Browsers rename repeated downloads to "frame-lite-setup (1).exe", so part of the name is enough.
pub fn is_setup(exe: &Path) -> bool {
    exe.file_stem()
        .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("setup"))
}

// ---------------------------------------------------------------- Installing and removing

/// Ends a running FrameLite and waits until its file is free.
fn quit_running() {
    // SAFETY: finds the control window of the running instance; the handle is closed again.
    unsafe {
        let Ok(window) = FindWindowW(w!("frame-lite-control"), None) else {
            return;
        };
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

/// Installs this program and starts it, with `args`.
fn install(autostart: bool, args: Option<&str>) -> std::io::Result<()> {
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

fn start_installed(args: Option<&str>) -> std::io::Result<()> {
    Command::new(installed_exe())
        .args(args)
        .current_dir(install_dir())
        .spawn()
        .map(drop)
}

/// Runs in the setup that `update.rs` has downloaded. `version` is what the release promised: if this
/// is a different one, installing it would repeat at every search.
pub fn install_update(version: Option<&str>, quiet: bool) {
    let current = env!("CARGO_PKG_VERSION");
    // Uninstalled in the meantime? Then it must not come back by itself.
    if version != Some(current) || (quiet && !installed_exe().is_file()) {
        return;
    }
    // SAFETY: once per process, before any other COM call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let paused = crate::running_status() & crate::PAUSED_BIT != 0;
    let args = paused.then_some("--paused");
    let text = match install(tray::autostart(), args) {
        Ok(()) => format!("FrameLite was updated to version {current}."),
        Err(e) => {
            let _ = fs::write(library::log_file(), format!("Update: {e}\n"));
            // The old version keeps going.
            let _ = start_installed(args);
            format!("The update could not be installed.\n\n{e}")
        }
    };
    if !quiet {
        ui::message(None, &text, &["OK"]);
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
        link.SetArguments(w!("--menu"))?;
        link.SetWorkingDirectory(&HSTRING::from(install_dir().as_path()))?;
        link.SetDescription(w!("Choose or pause your video wallpaper"))?;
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
    if !quiet {
        let text = "Remove FrameLite from this PC?\n\nIts settings and prepared copies are deleted \
                    too. Your own videos and your Wallpaper Engine library are not touched.";
        if !ui::message(None, text, &["&Remove", "Cancel"]) {
            return;
        }
    }
    quit_running();
    tray::set_autostart(None);
    let _ = fs::remove_file(shortcut());
    remove_old_shortcut();
    // SAFETY: deletes only our own key.
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL_KEY);
    }
    library::remove_data();
    if !quiet {
        ui::message(None, "FrameLite was removed.", &["OK"]);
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

// ---------------------------------------------------------------- Wizard

const ID_NEXT: usize = IDOK.0 as usize;
const ID_CANCEL: usize = IDCANCEL.0 as usize;
const ID_BACK: usize = 10;
const ID_LIST: usize = 11;
const ID_BROWSE: usize = 12;
const ID_DARK: usize = 13;
const POLL_TIMER: usize = 1;

/// Size of the window contents and of the footer, for 96 DPI like all numbers in `layout`.
const WINDOW: (i32, i32) = (600, 430);
const FOOTER: i32 = 60;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Welcome,
    Choose,
    Working,
    Done,
}

struct Wizard {
    window: HWND,
    icon: HWND,
    title: HWND,
    text: HWND,
    autostart: HWND,
    dark: HWND,
    updates: HWND,
    list: HWND,
    preview: HWND,
    browse: HWND,
    progress: HWND,
    back: HWND,
    next: HWND,
    cancel: HWND,
    page: Cell<Page>,
    update: bool,
    videos: RefCell<Vec<Wallpaper>>,
    converter: RefCell<Option<Child>>,
    fonts: Cell<[HFONT; 2]>,
}

thread_local! {
    static WIZARD: OnceCell<Wizard> = const { OnceCell::new() };
}

/// Shows the wizard until it is finished or closed.
pub fn run() {
    if windows_build() < WINDOWS_11 {
        tray::error_box("FrameLite needs Windows 11.");
        return;
    }
    if let Err(e) = show() {
        tray::error_box(&format!("Setup could not start:\n{e}"));
    }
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

fn show() -> Result<()> {
    // SAFETY: ordinary window calls on this thread; the class outlives its window.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        })
        .ok()?;
        let style = WS_OVERLAPPEDWINDOW & !WS_THICKFRAME & !WS_MAXIMIZEBOX;
        let class = w!("frame-lite-setup");
        let window = ui::dialog_window(class, "FrameLite Setup", style, None, Some(window_proc))?;
        let wizard = Wizard::new(window)?;
        WIZARD.with(|w| {
            let _ = w.set(wizard);
        });
        with_wizard(|w| {
            w.resize();
            ui::apply(window);
            w.show(Page::Welcome);
        });
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(window);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Handles Tab, Enter and Esc.
            if !IsDialogMessageW(window, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

fn with_wizard(f: impl FnOnce(&Wizard)) {
    WIZARD.with(|w| {
        if let Some(w) = w.get() {
            f(w);
        }
    });
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, event) = (wp.0 & 0xffff, (wp.0 >> 16) as u32);
            with_wizard(|w| w.command(id, event));
        }
        WM_TIMER if wp.0 == POLL_TIMER => with_wizard(Wizard::poll),
        WM_DPICHANGED => with_wizard(Wizard::resize),
        WM_CTLCOLORSTATIC => return ui::color_control(wp, ui::Area::Page),
        WM_CTLCOLORLISTBOX => return ui::color_control(wp, ui::Area::Field),
        WM_CTLCOLORBTN => {
            // SAFETY: `lp` is the button.
            let id = unsafe { GetDlgCtrlID(HWND(lp.0 as *mut c_void)) } as usize;
            let footer = [ID_BACK, ID_NEXT, ID_CANCEL].contains(&id);
            let area = if footer {
                ui::Area::Footer
            } else {
                ui::Area::Page
            };
            return ui::color_control(wp, area);
        }
        WM_NOTIFY if wp.0 == 0 || wp.0 == ID_DARK => return ui::draw_checkbox(lp),
        WM_DRAWITEM if wp.0 == ID_LIST => {
            ui::draw_list_item(lp);
            return LRESULT(1);
        }
        WM_ERASEBKGND => {
            ui::paint_back(hwnd, HDC(wp.0 as *mut c_void), FOOTER);
            return LRESULT(1);
        }
        WM_CLOSE => with_wizard(Wizard::close),
        // SAFETY: only ends our own message loop.
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        // SAFETY: default handling.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn set_text(control: HWND, text: &str) {
    // SAFETY: the text lives through the call.
    unsafe {
        let _ = SetWindowTextW(control, &HSTRING::from(text));
    }
}

fn send(control: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    // SAFETY: only used with our own controls and with values that live through the call.
    unsafe { SendMessageW(control, msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0
}

fn is_checked(control: HWND) -> bool {
    send(control, BM_GETCHECK, 0, 0) == BST_CHECKED.0 as isize
}

impl Wizard {
    fn new(window: HWND) -> Result<Self> {
        let control = |class, text, style, id| ui::control(window, class, text, style, id);
        let tab = WS_TABSTOP.0 as i32;
        let list_style = tab
            | (WS_BORDER | WS_VSCROLL).0 as i32
            | LBS_NOTIFY
            | LBS_NOINTEGRALHEIGHT
            | LBS_OWNERDRAWFIXED
            | LBS_HASSTRINGS;
        let update = installed_exe().is_file();
        let wizard = Self {
            window,
            icon: control(w!("STATIC"), "", SS_ICON.0 as i32, 0)?,
            title: control(w!("STATIC"), "", 0, 0)?,
            text: control(w!("STATIC"), "", SS_NOPREFIX.0 as i32, 0)?,
            autostart: control(
                w!("BUTTON"),
                "&Start FrameLite with Windows",
                tab | BS_AUTOCHECKBOX,
                0,
            )?,
            dark: control(w!("BUTTON"), "&Dark mode", tab | BS_AUTOCHECKBOX, ID_DARK)?,
            updates: control(
                w!("BUTTON"),
                "Install &updates automatically",
                tab | BS_AUTOCHECKBOX,
                0,
            )?,
            list: control(w!("LISTBOX"), "Wallpapers", list_style, ID_LIST)?,
            preview: control(w!("STATIC"), "", (SS_BITMAP.0 | SS_CENTERIMAGE.0) as i32, 0)?,
            browse: control(
                w!("BUTTON"),
                "Choose a &video file…",
                tab | BS_PUSHBUTTON,
                ID_BROWSE,
            )?,
            progress: control(w!("msctls_progress32"), "", PBS_MARQUEE as i32, 0)?,
            back: control(w!("BUTTON"), "&Back", tab | BS_PUSHBUTTON, ID_BACK)?,
            next: control(w!("BUTTON"), "&Next", tab | BS_DEFPUSHBUTTON, ID_NEXT)?,
            cancel: control(w!("BUTTON"), "Cancel", tab | BS_PUSHBUTTON, ID_CANCEL)?,
            page: Cell::new(Page::Welcome),
            update,
            videos: RefCell::default(),
            converter: RefCell::default(),
            fonts: Cell::default(),
        };
        // An update keeps the current setting.
        let autostart = !update || tray::autostart();
        send(wizard.autostart, BM_SETCHECK, usize::from(autostart), 0);
        send(wizard.dark, BM_SETCHECK, usize::from(ui::dark_mode()), 0);
        let updates = usize::from(library::load_auto_update());
        send(wizard.updates, BM_SETCHECK, updates, 0);
        send(wizard.progress, PBM_SETMARQUEE, 1, 30);
        wizard.fill_list();
        Ok(wizard)
    }

    fn fill_list(&self) {
        let current = library::load_selection().and_then(|p| library::resolve(&p));
        let mut videos = library::workshop_videos();
        let mut selected = 0;
        if let Some(current) = current {
            let known = library::normalized(&current.video);
            match videos
                .iter()
                .position(|w| library::normalized(&w.video) == known)
            {
                Some(i) => selected = i,
                None => videos.insert(0, current),
            }
        }
        for video in &videos {
            self.add_title(&video.title, -1);
        }
        self.videos.replace(videos);
        self.choose(selected);
    }

    fn add_title(&self, title: &str, at: isize) {
        let title = HSTRING::from(title);
        send(
            self.list,
            LB_INSERTSTRING,
            at as usize,
            title.as_ptr() as isize,
        );
    }

    fn choose(&self, index: usize) {
        send(self.list, LB_SETCURSEL, index, 0);
    }

    fn chosen(&self) -> Option<PathBuf> {
        let index = usize::try_from(send(self.list, LB_GETCURSEL, 0, 0)).ok()?;
        self.videos.borrow().get(index).map(|w| w.video.clone())
    }

    /// Places everything for the DPI of the monitor the window is on.
    fn resize(&self) {
        // SAFETY: only our own windows; the old fonts are deleted once nobody uses them.
        unsafe {
            let dpi = GetDpiForWindow(self.window) as i32;
            let px = |v: i32| v * dpi / 96;
            let font = |size, weight| ui::font(px(size), weight);
            let old = self
                .fonts
                .replace([font(14, FW_NORMAL), font(22, FW_SEMIBOLD)]);
            let [normal, large] = self.fonts.get();

            let place = |control: HWND, x, y, w, h, font: HFONT| {
                send(control, WM_SETFONT, font.0 as usize, 1);
                let _ = MoveWindow(control, px(x), px(y), px(w), px(h), true);
            };
            place(self.icon, 32, 26, 40, 40, normal);
            place(self.title, 86, 30, 482, 34, large);
            place(self.text, 32, 88, 536, 196, normal);
            place(self.autostart, 32, 274, 536, 26, normal);
            place(self.updates, 32, 302, 536, 26, normal);
            place(self.dark, 32, 330, 536, 26, normal);
            place(self.list, 32, 140, 256, 204, normal);
            send(self.list, LB_SETITEMHEIGHT, 0, px(24) as isize);
            place(self.preview, 304, 140, 264, 149, normal);
            place(self.browse, 304, 312, 264, 32, normal);
            place(self.progress, 32, 150, 536, 6, normal);
            let row = WINDOW.1 - FOOTER + 14;
            place(self.back, 236, row, 104, 32, normal);
            place(self.next, 350, row, 104, 32, normal);
            place(self.cancel, 464, row, 104, 32, normal);
            for font in old {
                let _ = DeleteObject(font.into());
            }

            let module = GetModuleHandleW(None).unwrap_or_default();
            if let Ok(icon) = LoadImageW(
                Some(module.into()),
                PCWSTR(1 as _),
                IMAGE_ICON,
                px(40),
                px(40),
                LR_DEFAULTCOLOR,
            ) {
                let old = send(self.icon, STM_SETICON, icon.0 as usize, 0);
                let _ = DestroyIcon(HICON(old as *mut c_void));
            }

            ui::center(self.window, px(WINDOW.0), px(WINDOW.1));
        }
        if self.page.get() == Page::Choose {
            self.show_preview();
        }
    }

    fn show(&self, page: Page) {
        self.page.set(page);
        let found = !self.videos.borrow().is_empty();
        let (title, text, next) = match page {
            Page::Welcome if self.update => (
                "Update FrameLite",
                "FrameLite is already installed. This brings it up to date and keeps your \
                 settings.\n\nYou can also choose a different wallpaper in the next step.",
                "&Next",
            ),
            Page::Welcome => (
                "Welcome to FrameLite",
                "FrameLite plays a video as your desktop wallpaper, using next to no CPU and \
                 memory.\n\nSetup takes less than a minute:\n\n\
                 \u{2003}1.\u{2002}You choose a wallpaper.\n\
                 \u{2003}2.\u{2002}FrameLite prepares it for your screen.\n\
                 \u{2003}3.\u{2002}Done. It is already playing.\n\n\
                 It is installed just for you and needs no administrator rights.",
                "&Next",
            ),
            Page::Choose => (
                "Choose your wallpaper",
                if found {
                    "Pick one from the list or choose a video file. You can change it at any time."
                } else {
                    "Choose any video file, for example an MP4. You can also do this later: just \
                     click Install."
                },
                "&Install",
            ),
            Page::Working => (
                "Setting up…",
                "Preparing the wallpaper for your screen. This usually takes a few seconds, \
                 longer for long videos.",
                "&Install",
            ),
            Page::Done => (
                "FrameLite is ready",
                if self.chosen().is_some() {
                    "Your wallpaper is now playing behind your desktop icons.\n\n\
                     To change or pause it, click the orange FrameLite icon next to the clock. \
                     Windows may hide it behind the small ^ arrow. You can also open FrameLite \
                     from the Start menu.\n\n\
                     When windows cover your whole desktop, the wallpaper pauses by itself to \
                     save power."
                } else {
                    "To choose your wallpaper, click the orange FrameLite icon next to the clock. \
                     Windows may hide it behind the small ^ arrow. You can also open FrameLite \
                     from the Start menu."
                },
                "&Finish",
            ),
        };
        set_text(self.title, title);
        set_text(self.text, text);
        set_text(self.next, next);
        let choose = page == Page::Choose;
        let visible = [
            (self.icon, true),
            (self.title, true),
            (self.autostart, page == Page::Welcome),
            (self.updates, page == Page::Welcome),
            (self.dark, page == Page::Welcome),
            (self.list, choose),
            (self.preview, choose),
            (self.browse, choose),
            (self.progress, page == Page::Working),
            (self.back, choose),
            (self.next, page != Page::Working),
            (self.cancel, page != Page::Done),
        ];
        // SAFETY: only our own controls.
        unsafe {
            let dpi = GetDpiForWindow(self.window) as i32;
            // Other controls need the space below the text.
            let height = match page {
                Page::Welcome => 182,
                Page::Choose | Page::Working => 46,
                Page::Done => 210,
            };
            let size = (536 * dpi / 96, height * dpi / 96);
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_SHOWWINDOW;
            let _ = SetWindowPos(self.text, None, 0, 0, size.0, size.1, flags);
            // The last button always sits in the corner.
            let x = if page == Page::Done { 464 } else { 350 } * dpi / 96;
            let y = (WINDOW.1 - FOOTER + 14) * dpi / 96;
            let _ = SetWindowPos(self.next, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
            for (control, on) in visible {
                let _ = ShowWindow(control, if on { SW_SHOWNA } else { SW_HIDE });
            }
            let _ = EnableWindow(self.list, found);
            let _ = SetFocus(Some(match page {
                Page::Choose if found => self.list,
                Page::Choose => self.browse,
                Page::Working => self.cancel,
                _ => self.next,
            }));
            let _ = InvalidateRect(Some(self.window), None, true);
        }
        if choose {
            self.show_preview();
        }
    }

    /// Shows the same thumbnail as Explorer.
    fn show_preview(&self) {
        let bitmap = self.chosen().and_then(|video| {
            // Steam reports its folder with forward slashes, which the shell does not accept.
            let video = video.to_string_lossy().replace('/', "\\");
            // SAFETY: ordinary COM calls; the text lives through the call.
            unsafe {
                let mut area = RECT::default();
                GetClientRect(self.preview, &mut area).ok()?;
                let size = SIZE {
                    cx: area.right,
                    cy: area.bottom,
                };
                let item: IShellItemImageFactory =
                    SHCreateItemFromParsingName(&HSTRING::from(video), None).ok()?;
                item.GetImage(size, SIIGBF_RESIZETOFIT).ok()
            }
        });
        let bitmap = bitmap.unwrap_or_default();
        let old = send(
            self.preview,
            STM_SETIMAGE,
            IMAGE_BITMAP.0 as usize,
            bitmap.0 as isize,
        );
        // SAFETY: the control has just given back its old picture.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(old as *mut c_void));
            let _ = InvalidateRect(Some(self.preview), None, true);
        }
    }

    fn command(&self, id: usize, event: u32) {
        match (self.page.get(), id) {
            (_, ID_CANCEL) => self.close(),
            (_, ID_DARK) => {
                ui::set_dark_mode(is_checked(self.dark));
                ui::apply(self.window);
            }
            (Page::Welcome, ID_NEXT) => self.show(Page::Choose),
            (Page::Choose, ID_BACK) => self.show(Page::Welcome),
            (Page::Choose, ID_LIST) if event == LBN_SELCHANGE => self.show_preview(),
            (Page::Choose, ID_LIST) if event == LBN_DBLCLK => self.start(),
            (Page::Choose, ID_BROWSE) => self.browse(),
            (Page::Choose, ID_NEXT) => self.start(),
            (Page::Done, ID_NEXT) => self.close(),
            _ => {}
        }
    }

    fn browse(&self) {
        let Some(file) = tray::pick_file(Some(self.window)) else {
            return;
        };
        let Some(wallpaper) = library::resolve(&file) else {
            self.message("This file is not a video that FrameLite can play.");
            return;
        };
        let known =
            self.videos.borrow().iter().position(|w| {
                library::normalized(&w.video) == library::normalized(&wallpaper.video)
            });
        if known.is_none() {
            self.add_title(&wallpaper.title, 0);
            self.videos.borrow_mut().insert(0, wallpaper);
        }
        self.choose(known.unwrap_or(0));
        self.show(Page::Choose);
        // SAFETY: our own control.
        unsafe {
            let _ = SetFocus(Some(self.next));
        }
    }

    fn message(&self, text: &str) {
        ui::message(Some(self.window), text, &["OK"]);
    }

    /// Prepares the wallpaper first. If that fails, nothing has been installed yet.
    fn start(&self) {
        self.show(Page::Working);
        if let Some(source) = self.chosen() {
            let areas: Vec<_> = desktop::monitors().iter().map(|m| m.bounds).collect();
            let ready = video::cached_path(&source, &areas).map(|file| {
                if Frames::open(&file).is_ok() {
                    return Ok(None);
                }
                crate::spawn_converter(&source, &file, &areas).map(Some)
            });
            match ready {
                Some(Ok(child)) => {
                    self.converter.replace(child);
                }
                _ => return self.unplayable(),
            }
        }
        // SAFETY: a timer of our own window.
        unsafe {
            SetTimer(Some(self.window), POLL_TIMER, 100, None);
        }
    }

    fn unplayable(&self) {
        self.show(Page::Choose);
        self.message(
            "Windows cannot play this video.\n\nPlease choose a different one. MP4 files work best.",
        );
    }

    fn poll(&self) {
        let finished = match self.converter.borrow_mut().as_mut().map(Child::try_wait) {
            None => true,
            Some(Ok(None)) => return,
            Some(Ok(Some(status))) => status.success(),
            Some(Err(_)) => false,
        };
        self.converter.replace(None);
        // SAFETY: a timer of our own window.
        unsafe {
            let _ = KillTimer(Some(self.window), POLL_TIMER);
        }
        if !finished {
            return self.unplayable();
        }
        let autostart = is_checked(self.autostart);
        let saved = self
            .chosen()
            .map_or(Ok(()), |video| library::save_selection(&video));
        let saved = saved.and_then(|()| library::save_dark_mode(ui::dark_mode()));
        let updates = is_checked(self.updates);
        let saved = saved.and_then(|()| library::save_auto_update(updates));
        match saved.and_then(|()| install(autostart, None)) {
            Ok(()) => self.show(Page::Done),
            Err(e) => {
                self.show(Page::Choose);
                self.message(&format!("FrameLite could not be installed:\n{e}"));
            }
        }
    }

    fn close(&self) {
        if let Some(child) = self.converter.take() {
            library::cancel_conversion(child);
        }
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_download_starts_the_wizard() {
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
