//! What all windows share: dark and light colors, fonts and the message dialog.
//!
//! Windows draws classic controls and menus dark only on request, and has no dark `MessageBox`.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, OpenThemeDataForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCSTR, PCWSTR, Result, w};

use crate::library;

// ---------------------------------------------------------------- Dark and light

const UNKNOWN: u8 = 0;
const DARK: u8 = 1;
const LIGHT: u8 = 2;
static MODE: AtomicU8 = AtomicU8::new(UNKNOWN);

/// Whether the user wants dark mode. That is the default.
pub fn dark_mode() -> bool {
    if MODE.load(Ordering::Relaxed) == UNKNOWN {
        set_dark_mode(library::load_dark_mode());
    }
    MODE.load(Ordering::Relaxed) == DARK
}

/// Applies to windows and menus from now on, but is not saved.
pub fn set_dark_mode(on: bool) {
    MODE.store(if on { DARK } else { LIGHT }, Ordering::Relaxed);
}

/// People who need high contrast have chosen their own colors, and those win.
fn dark() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `contrast` is complete and writable.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&raw mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    !contrast.dwFlags.contains(HCF_HIGHCONTRASTON) && dark_mode()
}

#[derive(Clone, Copy)]
pub enum Area {
    Page,
    Footer,
    Field,
}

const DARK_PAGE: COLORREF = COLORREF(0x20_2020);
const DARK_FOOTER: COLORREF = COLORREF(0x2b_2b2b);
const DARK_FIELD: COLORREF = COLORREF(0x2d_2d2d);
const DARK_TRACK: COLORREF = COLORREF(0x45_4545);
/// The light blue Windows 11 uses for accents on dark; the order is blue, green, red.
const DARK_ACCENT: COLORREF = COLORREF(0xff_c24c);

fn back_color(area: Area) -> COLORREF {
    if dark() {
        return match area {
            Area::Page => DARK_PAGE,
            Area::Footer => DARK_FOOTER,
            Area::Field => DARK_FIELD,
        };
    }
    // SAFETY: only asks for a system color.
    COLORREF(unsafe { GetSysColor(system_color(area)) })
}

fn system_color(area: Area) -> SYS_COLOR_INDEX {
    match area {
        Area::Page | Area::Field => COLOR_WINDOW,
        Area::Footer => COLOR_BTNFACE,
    }
}

fn text_color() -> COLORREF {
    if dark() {
        COLORREF(0xf3_f3f3)
    } else {
        // SAFETY: only asks for a system color.
        COLORREF(unsafe { GetSysColor(COLOR_WINDOWTEXT) })
    }
}

thread_local! {
    /// One brush per `Area`, kept until the program ends.
    static DARK_BRUSHES: [HBRUSH; 3] = [DARK_PAGE, DARK_FOOTER, DARK_FIELD]
        // SAFETY: only creates a brush.
        .map(|color| unsafe { CreateSolidBrush(color) });
}

fn brush(area: Area) -> HBRUSH {
    if dark() {
        DARK_BRUSHES.with(|brushes| brushes[area as usize])
    } else {
        // SAFETY: system brushes need no cleanup.
        unsafe { GetSysColorBrush(system_color(area)) }
    }
}

/// The answer to `WM_CTLCOLOR…`: how a control on `area` is colored.
pub fn color_control(wp: WPARAM, area: Area) -> LRESULT {
    let dc = HDC(wp.0 as *mut c_void);
    // SAFETY: `wp` is the device context of the control.
    unsafe {
        SetTextColor(dc, text_color());
        SetBkColor(dc, back_color(area));
    }
    LRESULT(brush(area).0 as isize)
}

/// Paints the window behind the controls: the page and, below it, the footer.
pub fn paint_back(window: HWND, dc: HDC, footer: i32) {
    // SAFETY: normal painting of our own window.
    unsafe {
        let mut area = RECT::default();
        let _ = GetClientRect(window, &mut area);
        let split = area.bottom - footer * GetDpiForWindow(window) as i32 / 96;
        let page = RECT {
            bottom: split,
            ..area
        };
        FillRect(dc, &page, brush(Area::Page));
        area.top = split;
        FillRect(dc, &area, brush(Area::Footer));
    }
}

/// Windows has offered this since 2018, but only by number.
fn uxtheme(ordinal: usize) -> FARPROC {
    // SAFETY: a number instead of a name is allowed; the library stays loaded.
    unsafe {
        let library = LoadLibraryW(w!("uxtheme.dll")).ok()?;
        GetProcAddress(library, PCSTR(ordinal as *const u8))
    }
}

/// Colors the menus of this process, and the parts Windows draws itself.
pub fn apply_to_menus() {
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;
    // SAFETY: SetPreferredAppMode(int) and FlushMenuThemes().
    unsafe {
        if let (Some(set), Some(flush)) = (uxtheme(135), uxtheme(136)) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(if dark() { FORCE_DARK } else { FORCE_LIGHT });
            flush();
        }
    }
}

fn class_name(window: HWND) -> String {
    let mut name = [0u16; 32];
    // SAFETY: `name` is writable.
    let len = unsafe { GetClassNameW(window, &mut name) } as usize;
    String::from_utf16_lossy(&name[..len])
}

/// Colors the title bar and all controls of `window`.
pub fn apply(window: HWND) {
    apply_to_menus();
    let on = dark();
    // SAFETY: our own window and its children; AllowDarkModeForWindow(HWND, bool).
    unsafe {
        let value = BOOL::from(on);
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        );
        let allow = uxtheme(133)
            .map(|f| std::mem::transmute::<_, unsafe extern "system" fn(HWND, u8) -> u8>(f));
        let theme = if on {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        let mut child = GetWindow(window, GW_CHILD).ok();
        while let Some(control) = child {
            if let Some(allow) = allow {
                allow(control, u8::from(on));
            }
            // The dark theme has no progress bar, but the classic one can be given colors.
            let classic = on && class_name(control) == "msctls_progress32";
            let theme = if classic { w!("") } else { theme };
            let _ = SetWindowTheme(
                control,
                theme,
                if classic { w!("") } else { PCWSTR::null() },
            );
            if classic {
                let color = |c: COLORREF| Some(LPARAM(c.0 as isize));
                SendMessageW(control, PBM_SETBKCOLOR, None, color(DARK_TRACK));
                SendMessageW(control, PBM_SETBARCOLOR, None, color(DARK_ACCENT));
            }
            child = GetWindow(control, GW_HWNDNEXT).ok();
        }
        let _ = RedrawWindow(
            Some(window),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME,
        );
    }
}

/// Windows draws the text of a dark check box in black, so we draw it. The answer to `WM_NOTIFY`.
pub fn draw_checkbox(lp: LPARAM) -> LRESULT {
    // SAFETY: `lp` points to at least an NMHDR, and to an NMCUSTOMDRAW after the check.
    unsafe {
        let header = &*(lp.0 as *const NMHDR);
        if header.code != NM_CUSTOMDRAW || !dark() {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        let draw = &*(lp.0 as *const NMCUSTOMDRAW);
        if draw.dwDrawStage != CDDS_PREPAINT {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        let (control, dc, mut area) = (header.hwndFrom, draw.hdc, draw.rc);
        let on = |flag: NMCUSTOMDRAW_DRAW_STATE_FLAGS| draw.uItemState.0 & flag.0 != 0;
        let dpi = GetDpiForWindow(control);
        FillRect(dc, &area, brush(Area::Page));

        let checked = SendMessageW(control, BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize;
        let state = if checked {
            CBS_CHECKEDNORMAL.0
        } else {
            CBS_UNCHECKEDNORMAL.0
        } + if on(CDIS_SELECTED) {
            2
        } else {
            i32::from(on(CDIS_HOT))
        };
        let theme = OpenThemeDataForDpi(Some(control), w!("Button"), dpi);
        let size = GetThemePartSize(theme, Some(dc), BP_CHECKBOX.0, state, None, TS_DRAW)
            .unwrap_or(SIZE { cx: 13, cy: 13 });
        let top = area.top + (area.bottom - area.top - size.cy) / 2;
        let glyph = RECT {
            left: area.left,
            top,
            right: area.left + size.cx,
            bottom: top + size.cy,
        };
        let _ = DrawThemeBackground(theme, dc, BP_CHECKBOX.0, state, &glyph, None);
        let _ = CloseThemeData(theme);

        let mut text = [0u16; 128];
        let len = GetWindowTextW(control, &mut text) as usize;
        let text = &mut text[..len];
        let font = SendMessageW(control, WM_GETFONT, None, None);
        let old = SelectObject(dc, HGDIOBJ(font.0 as *mut c_void));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, text_color());
        area.left = glyph.right + 5 * dpi as i32 / 96;
        let cues = on(CDIS_SHOWKEYBOARDCUES);
        let format = DT_SINGLELINE | DT_VCENTER | if cues { DT_LEFT } else { DT_HIDEPREFIX };
        DrawTextW(dc, text, &mut area, format);
        if cues && on(CDIS_FOCUS) {
            let middle = i32::midpoint(area.top, area.bottom);
            let mut around = RECT::default();
            let height = DrawTextW(dc, text, &mut around, DT_SINGLELINE | DT_CALCRECT);
            let around = RECT {
                left: area.left - 2,
                top: middle - height / 2 - 1,
                right: area.left + around.right + 2,
                bottom: middle + height / 2 + 2,
            };
            let _ = DrawFocusRect(dc, &around);
        }
        SelectObject(dc, old);
        LRESULT(CDRF_SKIPDEFAULT as isize)
    }
}

/// A dark list would show the selected line white on white, so we draw the lines. The answer to
/// `WM_DRAWITEM`.
pub fn draw_list_item(lp: LPARAM) {
    // SAFETY: `lp` points to a DRAWITEMSTRUCT while its message is handled.
    unsafe {
        let item = &*(lp.0 as *const DRAWITEMSTRUCT);
        let (list, dc, mut area) = (item.hwndItem, item.hDC, item.rcItem);
        let has = |state: ODS_FLAGS| item.itemState.0 & state.0 != 0;
        let selected = has(ODS_SELECTED);
        let back = if selected {
            GetSysColorBrush(COLOR_HIGHLIGHT)
        } else {
            brush(Area::Field)
        };
        FillRect(dc, &area, back);
        // An empty list has no line, but may have the focus.
        if item.itemID != u32::MAX {
            let index = Some(WPARAM(item.itemID as usize));
            let len = SendMessageW(list, LB_GETTEXTLEN, index, None).0;
            let mut text = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
            let buffer = Some(LPARAM(text.as_mut_ptr() as isize));
            SendMessageW(list, LB_GETTEXT, index, buffer);
            text.pop();
            let color = if selected {
                COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT))
            } else {
                text_color()
            };
            SetTextColor(dc, color);
            SetBkMode(dc, TRANSPARENT);
            let margin = 6 * GetDpiForWindow(list) as i32 / 96;
            area.left += margin;
            area.right -= margin;
            let format = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
            DrawTextW(dc, &mut text, &mut area, format);
        }
        if has(ODS_FOCUS) && !has(ODS_NOFOCUSRECT) {
            SetTextColor(dc, text_color());
            let _ = DrawFocusRect(dc, &item.rcItem);
        }
    }
}

// ---------------------------------------------------------------- Windows

/// The Windows font; `height` in pixels.
pub fn font(height: i32, weight: FONT_WEIGHT) -> HFONT {
    let mut font = LOGFONTW {
        lfHeight: -height,
        lfWeight: weight.0 as i32,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    for (to, from) in font.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *to = from;
    }
    // SAFETY: `font` is complete.
    unsafe { CreateFontIndirectW(&font) }
}

/// Gives the window contents this size in pixels, centered on its monitor.
pub fn center(window: HWND, width: i32, height: i32) {
    // SAFETY: our own window; all structures live through the calls.
    unsafe {
        let mut frame = RECT {
            right: width,
            bottom: height,
            ..Default::default()
        };
        let style = WINDOW_STYLE(GetWindowLongW(window, GWL_STYLE) as u32);
        let dpi = GetDpiForWindow(window);
        let _ = AdjustWindowRectExForDpi(&mut frame, style, false, WINDOW_EX_STYLE(0), dpi);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
        let area = monitor.rcWork;
        let x = area.left + (area.right - area.left - w) / 2;
        let y = area.top + (area.bottom - area.top - h) / 2;
        let _ = MoveWindow(window, x, y, w, h, true);
    }
}

/// Creates a hidden window with a title bar whose class is registered on first use.
pub fn dialog_window(
    class: PCWSTR,
    title: &str,
    style: WINDOW_STYLE,
    owner: Option<HWND>,
    proc: WNDPROC,
) -> Result<HWND> {
    // SAFETY: the class name is static; the texts live through the calls.
    unsafe {
        let module = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: module.into(),
            hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(title),
            style | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            owner,
            None,
            Some(module.into()),
            None,
        )
    }
}

/// Creates an invisible child without a size; `layout` code places it later.
pub fn control(parent: HWND, class: PCWSTR, text: &str, style: i32, id: usize) -> Result<HWND> {
    // SAFETY: creates a child of our own window; the parent owns and destroys it.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(text),
            WS_CHILD | WINDOW_STYLE(style as u32),
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as *mut c_void)),
            None,
            None,
        )
    }
}

// ---------------------------------------------------------------- Message dialog

const MESSAGE_FOOTER: i32 = 56;

thread_local! {
    /// The ID of the button that closed the current message.
    static ANSWER: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Shows `text` with one or two buttons and waits. True if the first one was chosen.
pub fn message(owner: Option<HWND>, text: &str, buttons: &[&str]) -> bool {
    show_message(owner, text, buttons).unwrap_or_else(|_| {
        // Better a light dialog than none.
        let style = if buttons.len() > 1 {
            MB_OKCANCEL
        } else {
            MB_OK
        };
        // SAFETY: the texts live through the call.
        unsafe { MessageBoxW(owner, &HSTRING::from(text), w!("frame-lite"), style) == IDOK }
    })
}

fn show_message(owner: Option<HWND>, text: &str, buttons: &[&str]) -> Result<bool> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let class = w!("frame-lite-message");
    let window = dialog_window(class, "frame-lite", style, owner, Some(message_proc))?;
    // SAFETY: ordinary calls on our own windows; the font is deleted after its last user.
    unsafe {
        let dpi = GetDpiForWindow(window) as i32;
        let px = |v: i32| v * dpi / 96;
        let font = font(px(14), FW_NORMAL);
        let place = |control: HWND, x, y, w, h| {
            SendMessageW(
                control,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            let _ = MoveWindow(control, x, y, w, h, false);
            let _ = ShowWindow(control, SW_SHOWNA);
        };

        let mut area = RECT {
            right: px(400),
            ..Default::default()
        };
        let dc = GetDC(Some(window));
        let old = SelectObject(dc, font.into());
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let format = DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EXPANDTABS;
        DrawTextW(dc, &mut wide, &mut area, format);
        SelectObject(dc, old);
        ReleaseDC(Some(window), dc);

        let no_prefix = windows::Win32::System::SystemServices::SS_NOPREFIX.0 as i32;
        let label = control(window, w!("STATIC"), text, no_prefix, 0)?;
        place(label, px(24), px(24), px(400), area.bottom);
        let (width, height) = (px(448), area.bottom + px(48 + MESSAGE_FOOTER));
        let mut first = None;
        for (i, &text) in buttons.iter().enumerate() {
            let kind = if i == 0 {
                BS_DEFPUSHBUTTON
            } else {
                BS_PUSHBUTTON
            };
            let id = if i == 0 { IDOK } else { IDCANCEL }.0 as usize;
            let button = control(window, w!("BUTTON"), text, WS_TABSTOP.0 as i32 | kind, id)?;
            let x = width - px(24 + 114 * (buttons.len() - i) as i32 - 10);
            place(button, x, height - px(MESSAGE_FOOTER - 12), px(104), px(32));
            first = first.or(Some(button));
        }
        center(window, width, height);
        apply(window);

        ANSWER.set(None);
        if let Some(owner) = owner {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(first);
        let mut msg = MSG::default();
        while ANSWER.get().is_none() {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                // The program is ending: pass it on to the main loop.
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if !IsDialogMessageW(window, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // First the owner, or Windows would bring some other program to the front.
        if let Some(owner) = owner {
            let _ = EnableWindow(owner, true);
        }
        let _ = DestroyWindow(window);
        let _ = DeleteObject(font.into());
    }
    Ok(ANSWER.get() == Some(IDOK.0 as usize))
}

unsafe extern "system" fn message_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => ANSWER.set(Some(wp.0 & 0xffff)),
        WM_CLOSE => ANSWER.set(Some(IDCANCEL.0 as usize)),
        WM_CTLCOLORSTATIC => return color_control(wp, Area::Page),
        WM_CTLCOLORBTN => return color_control(wp, Area::Footer),
        WM_ERASEBKGND => {
            paint_back(hwnd, HDC(wp.0 as *mut c_void), MESSAGE_FOOTER);
            return LRESULT(1);
        }
        // SAFETY: default handling.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}
