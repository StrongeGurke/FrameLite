//! Monitors, the window behind the desktop icons, and whether anyone can see it right now.
//!
//! Embedding into Explorer follows `crates/desktop-host` of frame-rust (GPL-3.0-only,
//! https://github.com/aliumutidiz/frame-rust).

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, ScreenToClient,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn area(self) -> i64 {
        i64::from(self.w) * i64::from(self.h)
    }
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub bounds: Rect,
    /// Without the taskbar: exactly what a maximized window covers.
    pub work: Rect,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `list` points to the Vec in `monitors`, which outlives the call.
        unsafe {
            if GetMonitorInfoW(m, &mut info).as_bool() {
                (*(list.0 as *mut Vec<Monitor>)).push(Monitor {
                    bounds: info.rcMonitor.into(),
                    work: info.rcWork.into(),
                });
            }
        }
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: synchronous call, `list` lives longer.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut list as isize));
    }
    list
}

/// The rectangle that encloses all monitors.
pub fn bounding(monitors: &[Monitor]) -> Rect {
    let left = monitors.iter().map(|m| m.bounds.x).min().unwrap_or(0);
    let top = monitors.iter().map(|m| m.bounds.y).min().unwrap_or(0);
    let right = monitors
        .iter()
        .map(|m| m.bounds.x + m.bounds.w)
        .max()
        .unwrap_or(0);
    let bottom = monitors
        .iter()
        .map(|m| m.bounds.y + m.bounds.h)
        .max()
        .unwrap_or(0);
    Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    }
}

/// Where the wallpaper window belongs: the parent and the window directly in front of it.
fn find_host() -> Result<(HWND, Option<HWND>)> {
    // SAFETY: queries only; stale handles return errors.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None)?;
        // Undocumented but customary: makes Explorer create the wallpaper layer.
        SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(1),
            SMTO_ABORTIFHUNG,
            1000,
            None,
        );
        // Windows 11 24H2 and later: the icons sit directly in Progman, we go right behind them.
        if let Ok(icons) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) {
            return Ok((progman, Some(icons)));
        }
        // Older: the icons sit in a WorkerW, and the next WorkerW behind it is ours.
        let mut top = HWND::default();
        while let Ok(next) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
            top = next;
            if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
                if let Ok(behind) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
                    return Ok((behind, None));
                }
                break;
            }
        }
        Ok((progman, None))
    }
}

/// Places `hwnd` behind the icons across all monitors, still hidden.
pub fn embed(hwnd: HWND, area: Rect) -> Result<()> {
    let (parent, in_front) = find_host()?;
    // SAFETY: `hwnd` is ours, `parent` is Explorer's window.
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, WS_CHILD.0 as isize);
        SetParent(hwnd, Some(parent))?;
        let mut origin = POINT {
            x: area.x,
            y: area.y,
        };
        let _ = ScreenToClient(parent, &mut origin);
        SetWindowPos(
            hwnd,
            Some(in_front.unwrap_or(HWND_TOP)),
            origin.x,
            origin.y,
            area.w,
            area.h,
            SWP_NOACTIVATE | SWP_HIDEWINDOW,
        )
    }
}

/// Is no part of the desktop visible on any monitor?
pub fn all_covered(monitors: &[Monitor]) -> bool {
    struct Search {
        /// The areas still visible, per monitor.
        open: Vec<(i64, Vec<Rect>)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` points to the structure in `all_covered`.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        if let Some(rect) = opaque_bounds(hwnd) {
            for (_, open) in &mut search.open {
                *open = open.iter().flat_map(|&r| subtract(r, rect)).collect();
            }
        }
        let done = search
            .open
            .iter()
            .all(|(total, open)| is_covered(*total, open));
        (!done).into()
    }
    if monitors.is_empty() {
        return true;
    }
    let mut search = Search {
        open: monitors
            .iter()
            .map(|m| (m.work.area(), vec![m.work]))
            .collect(),
    };
    // SAFETY: synchronous call, `search` lives longer. EnumWindows reports stopping as an error.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&raw mut search as isize));
    }
    search
        .open
        .iter()
        .all(|(total, open)| is_covered(*total, open))
}

/// Thin edges and rounded window corners do not count as visible desktop.
fn is_covered(total: i64, open: &[Rect]) -> bool {
    open.iter().map(|r| r.area()).sum::<i64>() * 100 < total
}

/// The visible area of a normal, opaque window.
fn opaque_bounds(hwnd: HWND) -> Option<Rect> {
    // SAFETY: queries on an enumerated window; the buffers match the sizes passed.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if ex.0 & (WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 != 0 {
            return None;
        }
        // Electron apps are "layered" yet opaque. Maximized windows always count as opaque.
        if ex.contains(WS_EX_LAYERED) && !IsZoomed(hwnd).as_bool() {
            let (mut alpha, mut flags) = (0, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).ok()?;
            if flags != LWA_ALPHA || alpha != 255 {
                return None;
            }
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if cloaked != 0 {
            return None;
        }
        let mut class = [0u16; 16];
        let len = GetClassNameW(hwnd, &mut class) as usize;
        if ["Progman", "WorkerW"]
            .iter()
            .any(|c| c.encode_utf16().eq(class[..len].iter().copied()))
        {
            return None;
        }
        let mut rect = RECT::default();
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
        .ok()?;
        Some(rect.into())
    }
}

/// `from` without `cut`, as up to four rectangles.
fn subtract(from: Rect, cut: Rect) -> Vec<Rect> {
    let (l, t) = (from.x.max(cut.x), from.y.max(cut.y));
    let (r, b) = (
        (from.x + from.w).min(cut.x + cut.w),
        (from.y + from.h).min(cut.y + cut.h),
    );
    if l >= r || t >= b {
        return vec![from];
    }
    [
        Rect {
            h: t - from.y,
            ..from
        },
        Rect {
            y: b,
            h: from.y + from.h - b,
            ..from
        },
        Rect {
            x: from.x,
            y: t,
            w: l - from.x,
            h: b - t,
        },
        Rect {
            x: r,
            y: t,
            w: from.x + from.w - r,
            h: b - t,
        },
    ]
    .into_iter()
    .filter(|p| p.w > 0 && p.h > 0)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: -1920,
        y: 0,
        w: 1920,
        h: 1080,
    };

    #[test]
    fn subtract_keeps_the_exact_remaining_area() {
        let hole = Rect {
            x: -1500,
            y: 200,
            w: 300,
            h: 400,
        };
        let rest = subtract(SCREEN, hole);
        assert_eq!(rest.len(), 4);
        assert_eq!(
            rest.iter().map(|r| r.area()).sum::<i64>(),
            SCREEN.area() - hole.area()
        );
        assert_eq!(
            subtract(
                SCREEN,
                Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080
                }
            ),
            [SCREEN]
        );
        assert!(
            subtract(
                SCREEN,
                Rect {
                    x: -1930,
                    y: -10,
                    w: 1940,
                    h: 1100
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn two_snapped_windows_cover_a_screen_but_one_does_not() {
        let left = Rect { w: 958, ..SCREEN };
        let right = Rect {
            x: -960,
            w: 960,
            ..SCREEN
        };
        let half = subtract(SCREEN, left);
        assert!(!is_covered(SCREEN.area(), &half));
        let gap: Vec<_> = half.iter().flat_map(|&r| subtract(r, right)).collect();
        assert!(is_covered(SCREEN.area(), &gap));
    }

    #[test]
    fn bounding_handles_monitors_left_of_the_primary() {
        let m = |x| Monitor {
            bounds: Rect {
                x,
                y: 0,
                w: 1920,
                h: 1080,
            },
            work: Rect {
                x,
                y: 0,
                w: 1920,
                h: 1032,
            },
        };
        assert_eq!(
            bounding(&[m(0), m(-1920), m(1920)]),
            Rect {
                x: -1920,
                y: 0,
                w: 5760,
                h: 1080
            }
        );
    }
}
