//! A window with its message loop, and what a page needs to draw and react.
//!
//! Pages are drawn anew for every frame and say on the way what can be clicked where. Nothing is
//! drawn while nothing changes, so an open window at rest costs no processor time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result};

use super::draw::{Canvas, Color, R};
use super::motion::{Feel, QUICK, SMOOTH, Spring};
use super::theme::Theme;
use super::{Event, WM_ENGINE, WM_SHOW};

const WM_WAKE: u32 = WM_APP + 40;
const FRAME_TIMER: usize = 1;
/// Small, endless movements are fine with fewer frames.
const AMBIENT: f64 = 1.0 / 30.0;

/// Identifies something on screen across frames.
pub type Id = u64;

/// FNV-1a over a name and a number.
pub const fn id(name: &str, index: u64) -> Id {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        hash = (hash ^ bytes[i] as u64).wrapping_mul(0x100_0000_01b3);
        i += 1;
    }
    (hash ^ index).wrapping_mul(0x100_0000_01b3) ^ hash.rotate_left(17)
}

pub fn id_of(name: &str, text: &str) -> Id {
    id(name, id(text, 0))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Button,
    /// Takes text; Space and arrow keys belong to it.
    Field,
    /// Moves the window.
    Drag,
    /// Behaves like the maximize button of Windows, including the layout suggestions.
    Maximize,
    /// Blocks everything drawn before it, and can be clicked to go back.
    Wall,
}

#[derive(Clone, Copy)]
struct Hit {
    id: Id,
    area: R,
    kind: Kind,
}

/// What survives from one frame to the next.
#[derive(Default)]
pub struct Memory {
    springs: HashMap<Id, (Spring, u64)>,
    hits: Vec<Hit>,
    /// The ones of the last complete frame.
    last: Vec<Hit>,
    frame: u64,
    pub mouse: Option<(f32, f32)>,
    pub hot: Id,
    hot_since: f64,
    tip: Option<(String, R)>,
    pub pressed: Id,
    pub clicked: Id,
    pub doubled: Id,
    pub focus: Id,
    /// Only people who use the keyboard need to see the focus.
    pub show_focus: bool,
    pub wheel: f32,
    pub keys: Vec<Key>,
    pub typed: String,
    moving: bool,
    ambient: bool,
    wake: Option<f64>,
    /// The person has switched off animations in Windows.
    still: bool,
    pub active: bool,
    pub maximized: bool,
    /// Where the text cursor is, for the input window of Asian keyboards.
    caret: Option<(f32, f32)>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Key {
    pub code: VIRTUAL_KEY,
    pub ctrl: bool,
    pub shift: bool,
}

impl Memory {
    fn top(&self, at: (f32, f32)) -> Option<Hit> {
        self.last.iter().rev().find(|h| h.area.has(at)).copied()
    }

    fn set_hot(&mut self, hot: Id, now: f64) {
        if hot != self.hot {
            (self.hot, self.hot_since) = (hot, now);
        }
    }

    fn find_hot(&self) -> Id {
        let Some(hit) = self.mouse.and_then(|at| self.top(at)) else {
            return 0;
        };
        if hit.kind == Kind::Drag { 0 } else { hit.id }
    }

    /// Tab moves through everything in front of the last wall.
    fn move_focus(&mut self, back: bool) {
        let wall = self.last.iter().rposition(|h| h.kind == Kind::Wall);
        let front = &self.last[wall.map_or(0, |w| w + 1)..];
        let mut order: Vec<Id> = Vec::new();
        for hit in front {
            if matches!(hit.kind, Kind::Button | Kind::Field) && !order.contains(&hit.id) {
                order.push(hit.id);
            }
        }
        if order.is_empty() {
            return;
        }
        let now = order.iter().position(|&i| i == self.focus);
        let next = match (now, back) {
            (Some(i), false) => (i + 1) % order.len(),
            (Some(i), true) => (i + order.len() - 1) % order.len(),
            (None, false) => 0,
            (None, true) => order.len() - 1,
        };
        self.focus = order[next];
        self.show_focus = true;
    }

    /// Moves the focus to the nearest thing in this direction.
    fn steer(&mut self, dx: f32, dy: f32) {
        let wall = self.last.iter().rposition(|h| h.kind == Kind::Wall);
        let front = &self.last[wall.map_or(0, |w| w + 1)..];
        let Some(from) = front.iter().find(|h| h.id == self.focus) else {
            return self.move_focus(false);
        };
        let (x, y) = from.area.center();
        let distance = |h: &&Hit| {
            let (hx, hy) = h.area.center();
            let along = (hx - x) * dx + (hy - y) * dy;
            let across = ((hx - x) * dy).abs() + ((hy - y) * dx).abs();
            (along > 4.0).then_some(along + across * 3.0)
        };
        let next = front
            .iter()
            .filter(|h| h.kind == Kind::Button && h.id != self.focus)
            .filter_map(|h| Some((distance(&h)?, h.id)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, id)) = next {
            self.focus = id;
        }
        self.show_focus = true;
    }

    pub fn pressed_key(&self, code: VIRTUAL_KEY) -> bool {
        self.keys.iter().any(|k| k.code == code && !k.ctrl)
    }

    pub fn shortcut(&self, letter: char) -> bool {
        let code = VIRTUAL_KEY(letter as u16);
        self.keys.iter().any(|k| k.code == code && k.ctrl)
    }

    pub fn take_key(&mut self, code: VIRTUAL_KEY) -> bool {
        let pressed = self.pressed_key(code);
        self.keys.retain(|k| k.code != code);
        pressed
    }
}

/// Handed to a page for one frame.
pub struct Ui<'a> {
    pub c: &'a Canvas,
    pub m: &'a mut Memory,
    pub t: &'static Theme,
    /// Seconds since the window was opened.
    pub now: f64,
    pub dt: f32,
    pub w: f32,
    pub h: f32,
    /// Draws without reacting, for things that are just fading away.
    pub passive: bool,
    clip: R,
}

impl Ui<'_> {
    /// Moves toward `target` and returns where it is now. Something new starts at its target.
    pub fn spring(&mut self, id: Id, target: f32, feel: Feel) -> f32 {
        self.spring_from(id, target, target, feel)
    }

    /// Like `spring`, but something new, or gone for a while, comes from `start`.
    pub fn spring_from(&mut self, id: Id, start: f32, target: f32, feel: Feel) -> f32 {
        let frame = self.m.frame;
        let (spring, seen) = self.m.springs.entry(id).or_insert((Spring::at(start), 0));
        if *seen != frame {
            // What was gone for a while starts anew instead of continuing where it was.
            if seen.wrapping_add(1) != frame {
                *spring = Spring::at(start);
            }
            *seen = frame;
            if self.m.still {
                *spring = Spring::at(target);
            } else if spring.step(target, self.dt, feel) {
                self.m.moving = true;
            }
        }
        spring.value
    }

    /// Continues from `value` without moving there.
    pub fn jump(&mut self, id: Id, value: f32) {
        self.m.springs.insert(id, (Spring::at(value), self.m.frame));
    }

    /// An endless movement: draw again soon, but not with every refresh. Only while someone is
    /// likely to be looking.
    pub fn ambient(&mut self) -> bool {
        let on = self.m.active && !self.m.still;
        self.m.ambient |= on;
        on
    }

    /// Something moves without a spring.
    pub fn moving(&mut self) {
        self.m.moving = true;
    }

    /// Draw again at this time.
    pub fn wake(&mut self, at: f64) {
        self.m.wake = Some(self.m.wake.map_or(at, |w| w.min(at)));
    }

    pub fn is_still(&self) -> bool {
        self.m.still
    }

    pub fn clip(&mut self, area: R) -> R {
        let old = self.clip;
        self.clip = old.cut(area);
        self.c.clip(self.clip);
        old
    }

    pub fn unclip(&mut self, old: R) {
        self.c.unclip();
        self.clip = old;
    }

    /// Declares something that reacts to the mouse. What comes later is in front.
    pub fn hit(&mut self, id: Id, area: R, kind: Kind) {
        let area = area.cut(self.clip);
        if !self.passive && area.w > 0.0 && area.h > 0.0 {
            self.m.hits.push(Hit { id, area, kind });
        }
    }

    pub fn is_hot(&self, id: Id) -> bool {
        !self.passive && self.m.hot == id && (self.m.pressed == 0 || self.m.pressed == id)
    }

    pub fn clicked(&self, id: Id) -> bool {
        !self.passive && self.m.clicked == id
    }

    /// Explains a symbol to someone who rests on it.
    pub fn tip(&mut self, id: Id, area: R, text: &str) {
        const PATIENCE: f64 = 0.45;
        if self.is_hot(id) && self.m.pressed == 0 {
            if self.now - self.m.hot_since >= PATIENCE {
                self.m.tip = Some((text.to_owned(), area));
            } else {
                self.wake(self.m.hot_since + PATIENCE);
            }
        } else if self.focused(id) {
            self.m.tip = Some((text.to_owned(), area));
        }
    }

    /// Draws the explanation on top of everything else.
    pub fn draw_tip(&mut self) {
        const FONT: super::draw::Font = super::draw::Font(12.0, super::draw::SEMIBOLD);
        let Some((text, at)) = self.m.tip.take() else {
            self.m.springs.remove(&id("tip", 0));
            return;
        };
        let show = self.spring_from(id("tip", 0), 0.0, 1.0, QUICK);
        let w = self.c.measure(&text, FONT).0 + 24.0;
        let x = (at.center().0 - w / 2.0).clamp(8.0, (self.w - w - 8.0).max(8.0));
        let below = at.bottom() + 8.0;
        let y = if below + 28.0 > self.h {
            at.y - 36.0
        } else {
            below
        };
        let area = R::new(x, y - 4.0 * (1.0 - show), w, 28.0);
        let old = self.c.fade(show);
        self.c.round(area, 14.0, Color::hex(0x1a_1a1c));
        self.c
            .outline(area, 14.0, 1.0, Color::hex(0xff_ffff).alpha(0.14));
        let align = super::draw::Align::Center;
        self.c.text(&text, FONT, area, align, Color::hex(0xff_ffff));
        self.c.unfade(old);
    }

    pub fn focused(&self, id: Id) -> bool {
        self.m.focus == id && self.m.show_focus
    }

    /// 0 to 1: how much `id` is highlighted.
    pub fn hover(&mut self, id: Id) -> f32 {
        let on = self.is_hot(id) || self.focused(id);
        self.spring(self::id("hover", id), f32::from(on), QUICK)
    }

    /// 0 to 1: how far `id` is pushed in.
    pub fn press(&mut self, id: Id) -> f32 {
        let on = self.m.pressed == id && self.m.hot == id;
        self.spring(self::id("press", id), f32::from(on), QUICK)
    }

    pub fn focus_ring(&self, id: Id, area: R, radius: f32) {
        if self.focused(id) {
            self.c
                .outline(area.inset(-3.0), radius + 3.0, 2.0, self.t.text.alpha(0.9));
        }
    }

    pub fn set_caret(&mut self, at: (f32, f32)) {
        self.m.caret = Some(at);
    }

    /// Scrolls `content` inside `view` and returns how far. Only reacts while `on`.
    pub fn scroll(&mut self, name: &str, view: R, content: f32, on: bool) -> f32 {
        let target_id = id(name, 1);
        let max = (content - view.h).max(0.0);
        let mut target = self.m.springs.get(&target_id).map_or(0.0, |s| s.0.value);
        let bar = id(name, 3);
        if on {
            if self.m.mouse.is_some_and(|at| view.has(at)) {
                target -= self.m.wheel;
            }
            if self.m.pressed_key(VK_NEXT) {
                target += view.h * 0.85;
            }
            if self.m.pressed_key(VK_PRIOR) {
                target -= view.h * 0.85;
            }
            let typing = self
                .m
                .last
                .iter()
                .any(|h| h.id == self.m.focus && h.kind == Kind::Field);
            if self.m.pressed_key(VK_HOME) && !typing {
                target = 0.0;
            }
            if self.m.pressed_key(VK_END) && !typing {
                target = max;
            }
        }
        let track = R::new(view.right() - 10.0, view.y, 10.0, view.h);
        let length = (view.h * view.h / content.max(1.0)).clamp(36.0, view.h);
        if max > 0.0 {
            self.hit(bar, track, Kind::Button);
            if self.m.pressed == bar
                && let Some((_, y)) = self.m.mouse
            {
                target = (y - view.y - length / 2.0) / (view.h - length).max(1.0) * max;
            }
        }
        target = target.clamp(0.0, max);
        self.jump(target_id, target);
        let feel = Feel {
            time: 0.3,
            damping: 1.0,
        };
        let shown = self.spring(id(name, 2), target, feel);
        if max > 0.0 {
            let far = (shown - target).abs() > 0.5;
            let near = self.is_hot(bar) || self.m.pressed == bar;
            let look = self.spring(id(name, 4), f32::from(near || far), SMOOTH);
            let wide = self.spring(id(name, 5), f32::from(near), QUICK);
            let thumb = R::new(
                track.right() - 6.0 - 2.0 * wide,
                view.y + shown / max * (view.h - length) + 4.0,
                4.0 + 2.0 * wide,
                length - 8.0,
            );
            self.c
                .round(thumb, 3.0, self.t.text.alpha(0.12 + 0.28 * look));
        }
        // Whole pixels, so resting pictures stay sharp.
        (shown * self.c.scale()).round() / self.c.scale()
    }

    pub fn scroll_target(&self, name: &str) -> f32 {
        self.m.springs.get(&id(name, 1)).map_or(0.0, |s| s.0.value)
    }

    pub fn scroll_to(&mut self, name: &str, to: f32) {
        self.jump(id(name, 1), to.max(0.0));
        self.moving();
    }

    /// Without any movement, for example when the contents are new.
    pub fn scroll_reset(&mut self, name: &str) {
        self.jump(id(name, 1), 0.0);
        self.jump(id(name, 2), 0.0);
    }
}

/// Runs after the frame, when it may open dialogs and close windows.
pub type Later = Box<dyn FnOnce(HWND)>;

/// The contents of a window.
pub trait Scene {
    fn draw(&mut self, ui: &mut Ui);
    fn event(&mut self, event: Event);
    fn back(&self) -> Color;
    fn later(&mut self) -> Vec<Later>;
}

/// Sends events to the window from any thread.
#[derive(Clone)]
pub struct Teller {
    sender: Sender<Event>,
    window: isize,
}

impl Teller {
    /// False if the window is gone.
    pub fn tell(&self, event: Event) -> bool {
        if self.sender.send(event).is_err() {
            return false;
        }
        let window = HWND(self.window as *mut c_void);
        // SAFETY: a stale window only causes an error.
        unsafe { PostMessageW(Some(window), WM_WAKE, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

pub struct Options {
    pub class: PCWSTR,
    pub title: &'static str,
    /// Size of the contents.
    pub size: (f32, f32),
    /// `None`: a floating, transparent window of fixed size that stays in front.
    pub min_size: Option<(f32, f32)>,
}

struct Shell {
    canvas: Option<Canvas>,
    scene: Box<dyn Scene>,
    memory: Memory,
    events: Receiver<Event>,
    opened: Instant,
    drawn: f64,
    dirty: bool,
    size: (u32, u32),
    min_size: Option<(f32, f32)>,
    tracks_mouse: bool,
    later: Vec<Later>,
    /// How often in a row the graphics device was lost.
    lost: u32,
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
}

/// Does nothing while the shell is busy further up the call stack.
fn with_shell<T>(f: impl FnOnce(&mut Shell) -> T) -> Option<T> {
    SHELL.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn scale_of(hwnd: HWND) -> f32 {
    // SAFETY: query only.
    unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
}

fn animations_off() -> bool {
    let mut on = BOOL(1);
    // SAFETY: `on` is writable.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    !on.as_bool()
}

/// Shows a window until it is closed.
pub fn run(options: &Options, scene: impl FnOnce(Teller) -> Box<dyn Scene>) -> Result<()> {
    let framed = options.min_size.is_some();
    // SAFETY: ordinary window calls on this thread; the class outlives its window.
    unsafe {
        let module = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: options.class,
            ..Default::default()
        });
        let (style, ex) = if framed {
            (WS_OVERLAPPEDWINDOW, WS_EX_NOREDIRECTIONBITMAP)
        } else {
            (
                WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_APPWINDOW,
            )
        };
        // On the monitor with the mouse.
        let mut mouse = POINT::default();
        let _ = GetCursorPos(&mut mouse);
        let hwnd = CreateWindowExW(
            ex,
            options.class,
            &HSTRING::from(options.title),
            style,
            mouse.x,
            mouse.y,
            10,
            10,
            None,
            None,
            Some(module.into()),
            None,
        )?;
        let (sender, events) = channel();
        let teller = Teller {
            sender,
            window: hwnd.0 as isize,
        };
        SHELL.with(|cell| {
            *cell.borrow_mut() = Some(Shell {
                canvas: None,
                scene: scene(teller),
                memory: Memory {
                    still: animations_off(),
                    ..Memory::default()
                },
                events,
                opened: Instant::now(),
                drawn: 0.0,
                dirty: true,
                size: (1, 1),
                min_size: options.min_size,
                tracks_mouse: false,
                later: Vec::new(),
                lost: 0,
            });
        });
        if framed {
            DragAcceptFiles(hwnd, true);
            let dark = BOOL(1);
            let border = COLORREF(0x26_2626);
            let set = |what, value: *const c_void| {
                let _ = DwmSetWindowAttribute(hwnd, what, value, 4);
            };
            set(DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast());
            set(DWMWA_BORDER_COLOR, (&raw const border).cast());
            // Without the smallest piece of frame, Windows would not draw a shadow.
            let margins = MARGINS {
                cyTopHeight: 1,
                ..Default::default()
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
        center(hwnd, options.size, !framed);
        // The first picture is ready before anyone sees the window.
        render();
        if with_shell(|s| s.canvas.is_none()) != Some(false) {
            let _ = DestroyWindow(hwnd);
            SHELL.with(|cell| cell.borrow_mut().take());
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
            return Err(windows::core::Error::new(
                E_FAIL,
                "Direct2D is not available",
            ));
        }
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        main_loop(hwnd);
        SHELL.with(|cell| cell.borrow_mut().take());
    }
    Ok(())
}

unsafe fn center(hwnd: HWND, size: (f32, f32), exact: bool) {
    // SAFETY: our own window; all structures live through the calls.
    unsafe {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
        let area = monitor.rcWork;
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let scale = scale_of(hwnd);
        let fit = |v: f32, room: i32| {
            let v = (v * scale).round() as i32;
            if exact { v } else { v.min(room * 94 / 100) }
        };
        let (w, h) = (fit(size.0, width), fit(size.1, height));
        let (x, y) = (area.left + (width - w) / 2, area.top + (height - h) / 2);
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn main_loop(hwnd: HWND) {
    loop {
        let mut msg = MSG::default();
        // SAFETY: standard message loop; the shell is not borrowed while it runs.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        for task in with_shell(|s| std::mem::take(&mut s.later)).unwrap_or_default() {
            task(hwnd);
        }
        // SAFETY: query only.
        let hidden = unsafe { IsIconic(hwnd) }.as_bool();
        let wait = if hidden {
            with_shell(Shell::receive);
            None
        } else {
            with_shell(Shell::due).flatten()
        };
        match wait {
            Some(seconds) if seconds <= 0.0 => render(),
            _ => {
                let ms = wait.map_or(u32::MAX, |s| (s * 1000.0).ceil() as u32);
                // SAFETY: waits for a message or the time.
                unsafe {
                    MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
        }
    }
}

thread_local! {
    /// The window of this thread; there is only one.
    static WINDOW: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

fn render() {
    let hwnd = HWND(WINDOW.get() as *mut c_void);
    if !hwnd.is_invalid() {
        with_shell(|s| s.render(hwnd));
    }
}

impl Shell {
    fn now(&self) -> f64 {
        self.opened.elapsed().as_secs_f64()
    }

    fn receive(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.scene.event(event);
            self.dirty = true;
        }
    }

    /// Seconds until the next frame; `None`: not before something happens.
    fn due(&mut self) -> Option<f64> {
        self.receive();
        if self.dirty || self.memory.moving {
            return Some(0.0);
        }
        let ambient = self.memory.ambient.then_some(self.drawn + AMBIENT);
        let times = [ambient, self.memory.wake].into_iter().flatten();
        times.min_by(f64::total_cmp).map(|at| at - self.now())
    }

    fn render(&mut self, hwnd: HWND) {
        let scale = scale_of(hwnd);
        if self.canvas.is_none() {
            match Canvas::new(hwnd, self.size, scale) {
                Ok(canvas) => self.canvas = Some(canvas),
                Err(_) => return self.give_up(hwnd),
            }
            self.scene.event(Event::NewCanvas);
        }
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        if canvas.resize(self.size, scale).is_err() {
            self.canvas = None;
            return self.give_up(hwnd);
        }
        let now = self.opened.elapsed().as_secs_f64();
        // After a rest, the first step must be as small as all others.
        let dt = if self.memory.moving {
            (now - self.drawn).clamp(0.001, 0.05) as f32
        } else {
            1.0 / 120.0
        };
        self.drawn = now;
        let m = &mut self.memory;
        m.frame += 1;
        (m.moving, m.ambient, m.wake, m.caret) = (false, false, None, None);
        for key in std::mem::take(&mut m.keys) {
            let typing = m
                .last
                .iter()
                .any(|h| h.id == m.focus && h.kind == Kind::Field);
            match key.code {
                VK_TAB => m.move_focus(key.shift),
                VK_RETURN | VK_SPACE if m.focus != 0 && m.show_focus && !typing => {
                    m.clicked = m.focus;
                }
                VK_LEFT if !typing => m.steer(-1.0, 0.0),
                VK_RIGHT if !typing => m.steer(1.0, 0.0),
                VK_UP if !typing => m.steer(0.0, -1.0),
                VK_DOWN if !typing => m.steer(0.0, 1.0),
                _ => m.keys.push(key),
            }
        }
        let (w, h) = canvas.size();
        canvas.begin(self.scene.back());
        let mut ui = Ui {
            c: canvas,
            m,
            t: &super::theme::AMOLED,
            now,
            dt,
            w,
            h,
            passive: false,
            clip: R::new(0.0, 0.0, w, h),
        };
        self.scene.draw(&mut ui);
        let m = &mut self.memory;
        m.last = std::mem::take(&mut m.hits);
        (m.clicked, m.doubled, m.wheel) = (0, 0, 0.0);
        m.keys.clear();
        m.typed.clear();
        // What is not drawn any more does not need its springs.
        if m.frame.is_multiple_of(256) {
            let frame = m.frame;
            m.springs.retain(|_, s| frame - s.1 < 2000);
        }
        let hot = m.find_hot();
        self.dirty = hot != m.hot;
        m.set_hot(hot, now);
        self.later.extend(self.scene.later());
        let shown = canvas.end();
        self.place_input_window(hwnd, scale);
        if shown.is_err() {
            // Usually an update of the graphics driver.
            self.canvas = None;
            self.dirty = true;
            self.give_up(hwnd);
        } else {
            self.lost = 0;
        }
    }

    /// If the graphics device fails again and again, a frozen window would be worse than none.
    fn give_up(&mut self, hwnd: HWND) {
        self.lost += 1;
        self.dirty = true;
        std::thread::sleep(std::time::Duration::from_millis(100));
        if self.lost > 20 {
            // SAFETY: our own window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn place_input_window(&self, hwnd: HWND, scale: f32) {
        let Some((x, y)) = self.memory.caret else {
            return;
        };
        // SAFETY: the context is released again.
        unsafe {
            let context = ImmGetContext(hwnd);
            if context.is_invalid() {
                return;
            }
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT {
                    x: (x * scale) as i32,
                    y: (y * scale) as i32,
                },
                ..Default::default()
            };
            let _ = ImmSetCompositionWindow(context, &form);
            let _ = ImmReleaseContext(hwnd, context);
        }
    }

    fn mouse_at(&mut self, at: Option<(f32, f32)>) {
        let now = self.now();
        let m = &mut self.memory;
        m.mouse = at;
        let hot = m.find_hot();
        // Dragging changes something with every movement.
        self.dirty |= hot != m.hot || m.pressed != 0;
        m.set_hot(hot, now);
    }

    fn input(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let scale = scale_of(hwnd);
        let position = || {
            let (x, y) = (lp.0 as i16, (lp.0 >> 16) as i16);
            (f32::from(x) / scale, f32::from(y) / scale)
        };
        match msg {
            WM_MOUSEMOVE => {
                if !self.tracks_mouse {
                    self.tracks_mouse = true;
                    track_leaving(hwnd);
                }
                self.mouse_at(Some(position()));
            }
            WM_MOUSELEAVE => {
                self.tracks_mouse = false;
                self.mouse_at(None);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.mouse_at(Some(position()));
                let m = &mut self.memory;
                m.pressed = m.hot;
                m.focus = m.hot;
                m.show_focus = false;
                if msg == WM_LBUTTONDBLCLK {
                    m.doubled = m.hot;
                }
                self.dirty = true;
                // SAFETY: our own window; keeps reporting the mouse outside of it.
                unsafe { SetCapture(hwnd) };
            }
            WM_LBUTTONUP => {
                self.mouse_at(Some(position()));
                let m = &mut self.memory;
                if m.pressed != 0 && m.pressed == m.hot {
                    m.clicked = m.pressed;
                }
                m.pressed = 0;
                self.dirty = true;
            }
            WM_CAPTURECHANGED => {
                self.memory.pressed = 0;
                self.dirty = true;
            }
            WM_MOUSEWHEEL => {
                let turned = f32::from((wp.0 >> 16) as i16) / 120.0;
                self.memory.wheel += turned * 110.0;
                self.dirty = true;
            }
            WM_KEYDOWN => {
                // SAFETY: queries only.
                let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0.into()) } < 0;
                self.memory.keys.push(Key {
                    code: VIRTUAL_KEY(wp.0 as u16),
                    ctrl: down(VK_CONTROL),
                    shift: down(VK_SHIFT),
                });
                self.dirty = true;
            }
            WM_CHAR => {
                let unit = wp.0 as u16;
                if unit >= 0x20 && unit != 0x7f {
                    self.type_unit(unit);
                }
                self.dirty = true;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// Characters outside the first 65,536 arrive in two halves.
    fn type_unit(&mut self, unit: u16) {
        thread_local! {
            static HALF: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
        }
        let first = HALF.replace(0);
        if (0xd800..0xdc00).contains(&unit) {
            HALF.set(unit);
            return;
        }
        let units = if first != 0 {
            vec![first, unit]
        } else {
            vec![unit]
        };
        self.memory
            .typed
            .extend(char::decode_utf16(units).filter_map(std::result::Result::ok));
    }

    /// What Windows should think of this place.
    fn place_kind(&self, hwnd: HWND, lp: LPARAM) -> u32 {
        let mut at = POINT {
            x: i32::from(lp.0 as i16),
            y: i32::from((lp.0 >> 16) as i16),
        };
        // SAFETY: `at` is writable.
        unsafe {
            let _ = ScreenToClient(hwnd, &mut at);
        }
        if self.min_size.is_some() && !self.memory.maximized {
            let edge = (6.0 * scale_of(hwnd)) as i32;
            let (w, h) = (self.size.0 as i32, self.size.1 as i32);
            let (left, right) = (at.x < edge, at.x >= w - edge);
            let (top, bottom) = (at.y < edge, at.y >= h - edge);
            match (left, right, top, bottom) {
                (true, _, true, _) => return HTTOPLEFT,
                (_, true, true, _) => return HTTOPRIGHT,
                (true, _, _, true) => return HTBOTTOMLEFT,
                (_, true, _, true) => return HTBOTTOMRIGHT,
                (true, ..) => return HTLEFT,
                (_, true, ..) => return HTRIGHT,
                (_, _, true, _) => return HTTOP,
                (_, _, _, true) => return HTBOTTOM,
                _ => {}
            }
        }
        let scale = scale_of(hwnd);
        let hit = self.memory.top((at.x as f32 / scale, at.y as f32 / scale));
        match hit.map(|h| h.kind) {
            Some(Kind::Drag) => HTCAPTION,
            Some(Kind::Maximize) => HTMAXBUTTON,
            _ => HTCLIENT,
        }
    }
}

fn track_leaving(hwnd: HWND) {
    let mut event = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        ..Default::default()
    };
    // SAFETY: `event` is complete.
    unsafe {
        let _ = TrackMouseEvent(&mut event);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default handling, used in several places.
    let default = || unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    if let Some(answer) = with_shell(|s| s.input(hwnd, msg, wp, lp)).flatten() {
        if msg == WM_LBUTTONUP {
            // SAFETY: gives back what `WM_LBUTTONDOWN` has taken.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        return answer;
    }
    match msg {
        WM_NCCREATE => {
            WINDOW.set(hwnd.0 as isize);
            return default();
        }
        // The whole window is ours, including the place of the title bar.
        WM_NCCALCSIZE if wp.0 != 0 => {
            // SAFETY: for this message `lp` points to the structure.
            unsafe {
                if IsZoomed(hwnd).as_bool() {
                    // Maximized windows stick out of the screen by the width of their frame.
                    let area = &mut (*(lp.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                    let dpi = GetDpiForWindow(hwnd);
                    let frame = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    area.left += frame;
                    area.top += frame;
                    area.right -= frame;
                    area.bottom -= frame;
                }
            }
        }
        WM_NCHITTEST => {
            let kind = with_shell(|s| s.place_kind(hwnd, lp)).unwrap_or(HTCLIENT);
            return LRESULT(kind as isize);
        }
        // Windows treats our maximize button as its own, so we translate back.
        WM_NCMOUSEMOVE => {
            let kind = wp.0 as u32;
            with_shell(|s| {
                let at = (kind == HTMAXBUTTON).then(|| {
                    let mut at = POINT {
                        x: i32::from(lp.0 as i16),
                        y: i32::from((lp.0 >> 16) as i16),
                    };
                    // SAFETY: `at` is writable.
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut at);
                    }
                    let scale = scale_of(hwnd);
                    (at.x as f32 / scale, at.y as f32 / scale)
                });
                s.mouse_at(at);
            });
            return default();
        }
        WM_NCMOUSELEAVE => {
            with_shell(|s| s.mouse_at(None));
            return default();
        }
        WM_NCLBUTTONDOWN if wp.0 as u32 == HTMAXBUTTON => {}
        WM_NCLBUTTONUP if wp.0 as u32 == HTMAXBUTTON => toggle_maximized(hwnd),
        WM_GETMINMAXINFO => {
            let min = with_shell(|s| s.min_size).flatten();
            if let Some((w, h)) = min {
                let scale = scale_of(hwnd);
                // SAFETY: for this message `lp` points to the structure.
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize.x = (w * scale) as i32;
                info.ptMinTrackSize.y = (h * scale) as i32;
            }
        }
        WM_SIZE => {
            let size = ((lp.0 & 0xffff) as u32, (lp.0 >> 16 & 0xffff) as u32);
            with_shell(|s| {
                s.memory.maximized = wp.0 as u32 == SIZE_MAXIMIZED;
                if size.0 > 0 && size.1 > 0 {
                    s.size = size;
                    s.dirty = true;
                    if s.canvas.is_some() {
                        // While someone drags the edge, the main loop does not get its turn.
                        s.render(hwnd);
                    }
                }
            });
        }
        WM_ENTERSIZEMOVE => {
            // SAFETY: a timer of our own window.
            unsafe { SetTimer(Some(hwnd), FRAME_TIMER, 10, None) };
        }
        WM_EXITSIZEMOVE => {
            // SAFETY: a timer of our own window.
            unsafe {
                let _ = KillTimer(Some(hwnd), FRAME_TIMER);
            }
        }
        WM_TIMER if wp.0 == FRAME_TIMER => {
            with_shell(|s| {
                if s.due().is_some_and(|wait| wait <= 0.0) {
                    s.render(hwnd);
                }
            });
        }
        WM_DPICHANGED => {
            // SAFETY: for this message `lp` points to the suggested place.
            unsafe {
                let area = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        WM_ACTIVATE => {
            let active = wp.0 & 0xffff != 0;
            with_shell(|s| {
                s.memory.active = active;
                s.scene.event(Event::Active(active));
                s.dirty = true;
            });
            return default();
        }
        WM_SETTINGCHANGE => {
            with_shell(|s| s.memory.still = animations_off());
        }
        WM_DISPLAYCHANGE => {
            with_shell(|s| {
                s.scene.event(Event::Monitors);
                s.dirty = true;
            });
        }
        WM_ENGINE => {
            with_shell(|s| {
                s.scene.event(Event::Player);
                s.dirty = true;
            });
        }
        WM_SHOW => {
            // SAFETY: our own window.
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            with_shell(|s| {
                s.scene.event(Event::Show(wp.0));
                s.dirty = true;
            });
        }
        WM_DROPFILES => {
            let files = dropped_files(HDROP(wp.0 as *mut c_void));
            with_shell(|s| {
                s.scene.event(Event::Dropped(files));
                s.dirty = true;
            });
        }
        WM_WAKE => {}
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            with_shell(|s| s.dirty = true);
            return default();
        }
        // SAFETY: only ends our own message loop.
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        _ => return default(),
    }
    LRESULT(0)
}

pub fn toggle_maximized(hwnd: HWND) {
    // SAFETY: our own window.
    unsafe {
        let command = if IsZoomed(hwnd).as_bool() {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        let _ = ShowWindow(hwnd, command);
    }
}

fn dropped_files(drop: HDROP) -> Vec<PathBuf> {
    // SAFETY: Windows hands over `drop`, and we give it back at the end.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count).map(|i| {
            let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let len = DragQueryFileW(drop, i, Some(&mut name)) as usize;
            PathBuf::from(String::from_utf16_lossy(&name[..len]))
        });
        let files = files.collect();
        DragFinish(drop);
        files
    }
}

/// The text on the clipboard.
pub fn paste() -> Option<String> {
    // SAFETY: the clipboard is closed again; its memory is only read while it is open and locked.
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT.0.into())
            .ok()
            .and_then(|data| {
                let memory = HGLOBAL(data.0);
                let start = GlobalLock(memory).cast::<u16>();
                if start.is_null() {
                    return None;
                }
                let most = GlobalSize(memory) / 2;
                let len = (0..most).take_while(|&i| *start.add(i) != 0).count();
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(start, len));
                let _ = GlobalUnlock(memory);
                Some(text)
            });
        let _ = CloseClipboard();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_do_not_collide() {
        let mut ids: Vec<_> = ["card", "nav", "hover", "press", ""]
            .iter()
            .flat_map(|name| (0..2000).map(|i| id(name, i)))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 10_000);
    }

    #[test]
    fn the_keyboard_stays_in_front_of_the_wall() {
        let hit = |id, x, kind| Hit {
            id,
            area: R::new(x, 0.0, 10.0, 10.0),
            kind,
        };
        let mut m = Memory {
            last: vec![
                hit(1, 0.0, Kind::Button),
                hit(9, 0.0, Kind::Wall),
                hit(2, 0.0, Kind::Button),
                hit(3, 20.0, Kind::Button),
            ],
            ..Memory::default()
        };
        m.move_focus(false);
        assert_eq!(m.focus, 2);
        m.steer(1.0, 0.0);
        assert_eq!(m.focus, 3);
        m.steer(1.0, 0.0);
        assert_eq!(m.focus, 3);
        m.move_focus(false);
        assert_eq!(m.focus, 2);
        m.move_focus(true);
        assert_eq!(m.focus, 3);
        // Walls also stop the mouse.
        m.mouse = Some((5.0, 5.0));
        assert_eq!(m.find_hot(), 2);
        m.last.pop();
        m.last.pop();
        assert_eq!(m.find_hot(), 9);
    }
}
