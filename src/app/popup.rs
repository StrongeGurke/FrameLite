//! Setup, uninstaller and messages: an island that floats on the desktop.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use super::Event;
use super::draw::{Align, BOLD, Color, Font, Picture, R, REGULAR, SEMIBOLD};
use super::motion::{Feel, LIVELY, QUICK, SMOOTH, ease_out};
use super::pictures;
use super::shell::{self, Kind, Later, Options, Scene, Teller, Ui, id};
use super::widgets::{Look, icon};
use crate::settings::Settings;
use crate::{setup, tray};

/// The last resort, if nothing can be drawn.
pub fn plain_message(text: &str) {
    // SAFETY: the text lives through the call.
    unsafe {
        let text = HSTRING::from(text);
        MessageBoxW(None, &text, w!("FrameLite"), MB_ICONINFORMATION);
    }
}

/// Shows a message and waits. Returns whether the first button was clicked.
pub fn message(title: &str, text: &str, buttons: &[&'static str]) -> bool {
    let task = Task::Message {
        title: title.to_owned(),
        text: text.to_owned(),
        buttons: buttons.to_vec(),
    };
    show(task).unwrap_or_else(|| {
        plain_message(&format!("{title}\n\n{text}"));
        false
    })
}

/// Leads through the installation.
pub fn setup() {
    let update = setup::installed();
    let task = Task::Setup {
        update,
        // An update keeps the current settings.
        autostart: !update || tray::autostart(),
        updates: Settings::load().auto_update,
    };
    if show(task).is_none() {
        plain_message("Setup could not open its window. Please update your graphics driver.");
    }
}

/// Asks, and removes everything. Returns whether it was removed.
pub fn uninstall() -> bool {
    show(Task::Uninstall).unwrap_or(false)
}

/// `None` if there is no usable graphics device.
fn show(task: Task) -> Option<bool> {
    // SAFETY: once per thread is enough; more often does no harm.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let answer = Rc::new(Cell::new(false));
    let options = Options {
        class: w!("frame-lite-popup"),
        title: "FrameLite",
        size: WINDOW,
        min_size: None,
    };
    let result = answer.clone();
    let scene = |teller| {
        Box::new(Popup {
            step: match task {
                Task::Message { .. } => Step::Message,
                Task::Setup { .. } => Step::Welcome,
                Task::Uninstall => Step::Sure,
            },
            task,
            teller,
            result,
            before: None,
            since: 0.0,
            done: None,
            closing: false,
            logo: None,
            later: Vec::new(),
        }) as Box<dyn Scene>
    };
    shell::run(&options, scene).ok()?;
    Some(answer.get())
}

const WINDOW: (f32, f32) = (540.0, 600.0);
const WIDTH: f32 = 420.0;
const PAD: f32 = 32.0;

enum Task {
    Message {
        title: String,
        text: String,
        buttons: Vec<&'static str>,
    },
    Setup {
        update: bool,
        autostart: bool,
        updates: bool,
    },
    Uninstall,
}

#[derive(Clone, PartialEq)]
enum Step {
    Message,
    Welcome,
    Installing,
    Ready,
    Sure,
    Removing,
    Gone,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Symbol {
    Logo,
    Busy,
    Check,
    Warning,
}

struct View {
    symbol: Symbol,
    title: String,
    text: String,
    options: bool,
    buttons: Vec<(&'static str, Look)>,
}

struct Popup {
    task: Task,
    step: Step,
    teller: Teller,
    result: Rc<Cell<bool>>,
    /// The step that is fading away.
    before: Option<Step>,
    since: f64,
    done: Option<Result<(), String>>,
    closing: bool,
    logo: Option<Picture>,
    later: Vec<Later>,
}

impl Popup {
    fn view(&self, step: &Step) -> View {
        let update = matches!(self.task, Task::Setup { update: true, .. });
        let (symbol, title, text, buttons) = match step {
            Step::Message => {
                let Task::Message {
                    title,
                    text,
                    buttons,
                } = &self.task
                else {
                    unreachable!("only messages have this step");
                };
                let looks = [Look::Strong, Look::Soft].into_iter();
                let buttons = buttons.iter().copied().zip(looks).collect();
                (Symbol::Logo, title.as_str(), text.as_str(), buttons)
            }
            Step::Welcome if update => (
                Symbol::Logo,
                "Update FrameLite",
                "FrameLite is already on this PC. This brings it up to date and keeps your \
                 wallpapers and settings.",
                vec![("Update", Look::Strong), ("Cancel", Look::Soft)],
            ),
            Step::Welcome => (
                Symbol::Logo,
                "Welcome to FrameLite",
                "Video wallpapers that need next to no CPU and memory. Installed just for you, without \
                 administrator rights.",
                vec![("Install", Look::Strong), ("Cancel", Look::Soft)],
            ),
            Step::Installing => (Symbol::Busy, "Installing…", "This takes a moment.", vec![]),
            Step::Ready => (
                Symbol::Check,
                "FrameLite is ready",
                "Pick your first wallpaper now. Later, open FrameLite from the Start menu or with \
                 its icon next to the clock.",
                vec![("Open FrameLite", Look::Strong)],
            ),
            Step::Sure => (
                Symbol::Logo,
                "Remove FrameLite?",
                "Its settings and prepared copies are deleted too. Your own videos and your \
                 Workshop library stay.",
                vec![("Remove", Look::Danger), ("Keep it", Look::Soft)],
            ),
            Step::Removing => (Symbol::Busy, "Removing…", "This takes a moment.", vec![]),
            Step::Gone => (
                Symbol::Check,
                "FrameLite was removed",
                "Thanks for trying it. You can come back at any time.",
                vec![("Close", Look::Strong)],
            ),
            Step::Failed(e) => (
                Symbol::Warning,
                "That did not work",
                e.as_str(),
                vec![("Try again", Look::Strong), ("Close", Look::Soft)],
            ),
        };
        View {
            symbol,
            title: title.to_owned(),
            text: text.to_owned(),
            options: *step == Step::Welcome,
            buttons,
        }
    }

    fn height(ui: &Ui, view: &View) -> f32 {
        let text =
            ui.c.paragraph_height(&view.text, TEXT, WIDTH - 2.0 * PAD, 8);
        let options = if view.options {
            2.0 * OPTION + 18.0
        } else {
            0.0
        };
        let buttons = if view.buttons.is_empty() { 0.0 } else { 72.0 };
        PAD + 72.0 + 20.0 + 32.0 + 6.0 + text + options + buttons + PAD - 4.0
    }

    fn step(&mut self, step: Step, now: f64) {
        self.before = Some(std::mem::replace(&mut self.step, step));
        self.since = now;
    }

    fn work(&mut self, now: f64) {
        self.done = None;
        let teller = self.teller.clone();
        if let Task::Setup {
            autostart, updates, ..
        } = self.task
        {
            self.step(Step::Installing, now);
            thread::spawn(move || {
                let mut settings = Settings::load();
                settings.auto_update = updates;
                let saved = settings.save();
                let result = saved.and_then(|()| setup::install(autostart, &[]));
                let result = result.map_err(|e| format!("FrameLite could not be installed. {e}"));
                teller.tell(Event::Done(result));
            });
        } else {
            self.step(Step::Removing, now);
            thread::spawn(move || {
                setup::remove();
                teller.tell(Event::Done(Ok(())));
            });
        }
    }

    fn clicked(&mut self, button: usize, now: f64) {
        match (&self.step, button) {
            (Step::Welcome | Step::Sure | Step::Failed(_), 0) => self.work(now),
            (Step::Ready, 0) => {
                setup::start_installed(&["--open"]).ok();
                self.closing = true;
            }
            _ => {
                if self.step == Step::Message {
                    self.result.set(button == 0);
                }
                self.closing = true;
            }
        }
    }

    fn contents(&mut self, ui: &mut Ui, step: &Step, area: R) {
        let view = self.view(step);
        let inner = R::new(area.x + PAD, area.y + PAD, WIDTH - 2.0 * PAD, area.h);
        let middle = (area.center().0, inner.y + 36.0);
        let white = ui.t.text;
        match view.symbol {
            Symbol::Logo => {
                let place = R::around(middle, 72.0, 72.0);
                if self.logo.is_none() {
                    let pixels = pictures::app_icon((72.0 * ui.c.scale()) as i32);
                    self.logo = pixels.and_then(|p| ui.c.upload(&p).ok());
                }
                if let Some(logo) = &self.logo {
                    ui.c.picture(logo, place, 0.0, 1.0, 1.0);
                }
            }
            Symbol::Busy => {
                ui.progress_ring(id("popup", 1), middle, 26.0, 5.0, None, white);
            }
            Symbol::Check => {
                let grow = ui.spring_from(id("popup", 2), 0.4, 1.0, LIVELY);
                ui.c.dot(middle, 34.0 * grow, white);
                ui.c.icon(icon::CHECK, 30.0 * grow, middle, ui.t.on_strong);
            }
            Symbol::Warning => {
                ui.c.dot(middle, 34.0, ui.t.raised);
                ui.c.icon(icon::WARNING, 28.0, middle, white);
            }
        }
        let mut y = inner.y + 72.0 + 20.0;
        let line = R::new(inner.x - 16.0, y, inner.w + 32.0, 32.0);
        ui.c.text(&view.title, Font(23.0, BOLD), line, Align::Center, white);
        y += 38.0;
        let room = R::new(inner.x, y, inner.w, 200.0);
        y += ui.c.paragraph_centered(&view.text, TEXT, room, 8, ui.t.dim);

        if view.options {
            y += 18.0;
            if let Task::Setup {
                autostart, updates, ..
            } = &mut self.task
            {
                let rows = [
                    ("Start with Windows", autostart),
                    ("Install updates automatically", updates),
                ];
                for (i, (text, on)) in rows.into_iter().enumerate() {
                    let row = R::new(inner.x, y, inner.w, OPTION);
                    let line = R::new(inner.x, y, inner.w, 1.0);
                    ui.c.fill(line, ui.t.line);
                    let font = Font(14.0, SEMIBOLD);
                    ui.c.text(text, font, row, Align::Start, white);
                    let this = id("popup option", i as u64);
                    *on ^= ui.toggle(this, row.right(), row.center().1, *on);
                    y += OPTION;
                }
            }
        }
        if view.buttons.is_empty() {
            return;
        }
        y += 28.0;
        let gap = 10.0;
        let count = view.buttons.len() as f32;
        // The important button is wider.
        let small = if count > 1.0 { 128.0 } else { 0.0 };
        let mut x = inner.x;
        let mut picked = None;
        for (i, (text, look)) in view.buttons.iter().enumerate() {
            let w = match i {
                0 if count > 1.0 => inner.w - small - gap,
                0 => inner.w,
                _ => small,
            };
            let button = R::new(x, y, w, 44.0);
            if ui.button(id("popup button", i as u64), button, text, None, *look) {
                picked = Some(i);
            }
            x += w + gap;
        }
        if !ui.passive && !self.closing {
            let last = view.buttons.len() - 1;
            if ui.m.take_key(VK_RETURN) {
                picked = Some(0);
            } else if ui.m.take_key(VK_ESCAPE) && *step != Step::Ready {
                picked = Some(last);
            }
        }
        if let Some(i) = picked {
            self.clicked(i, ui.now);
        }
    }
}

const TEXT: Font = Font(14.0, REGULAR);
const OPTION: f32 = 52.0;
const APPEAR: Feel = Feel {
    time: 0.55,
    damping: 0.78,
};

impl Scene for Popup {
    fn draw(&mut self, ui: &mut Ui) {
        /// Shorter than this, a step would only be a flicker.
        const AT_LEAST: f64 = 1.1;
        if matches!(self.step, Step::Installing | Step::Removing) {
            let ready = self.since + AT_LEAST;
            if self.done.is_some() && ui.now < ready {
                ui.wake(ready);
            } else if let Some(result) = self.done.take() {
                let next = match (result, &self.step) {
                    (Err(e), _) => Step::Failed(e),
                    (_, Step::Installing) => Step::Ready,
                    _ => Step::Gone,
                };
                self.result.set(!matches!(next, Step::Failed(_)));
                self.step(next, ui.now);
            }
        }
        let view = self.view(&self.step);
        let (w, h) = if self.closing {
            (150.0, 44.0)
        } else {
            (WIDTH, Self::height(ui, &view))
        };
        let feel = if self.closing { SMOOTH } else { APPEAR };
        let w = ui.spring_from(id("popup", 3), 150.0, w, feel);
        let h = ui.spring_from(id("popup", 4), 44.0, h, feel);
        let visible = f32::from(!self.closing);
        let show = ui.spring_from(id("popup", 5), 0.0, visible, QUICK);
        if self.closing && show < 0.01 {
            self.later.push(Box::new(|hwnd: HWND| {
                // SAFETY: our own window.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }));
            return;
        }
        let area = R::around((ui.w / 2.0, ui.h / 2.0), w, h);
        let radius = (h / 2.0).min(44.0);
        let old = ui.c.fade(show);
        ui.c.shadow(area, radius, 36.0, 0.75);
        ui.c.round(area, radius, Color::hex(0));
        ui.c.outline(area, radius, 1.0, Color::hex(0xff_ffff).alpha(0.16));
        ui.hit(id("popup", 0), area, Kind::Drag);

        let clip = ui.clip(area.inset(1.0));
        let t = (ui.now - self.since) as f32;
        let place = R::new(ui.w / 2.0 - WIDTH / 2.0, area.y, WIDTH, h);
        if let Some(before) = self.before.clone() {
            let fade = 1.0 - ease_out(t / 0.16);
            if fade > 0.01 {
                ui.passive = true;
                let old = ui.c.fade(fade);
                self.contents(ui, &before, place);
                ui.c.unfade(old);
                ui.passive = false;
                ui.moving();
            } else {
                self.before = None;
            }
        }
        let enter = ease_out((t - 0.08) / 0.5);
        if enter < 1.0 {
            ui.moving();
        }
        let fade = ui.c.fade(if ui.is_still() { 1.0 } else { enter });
        let step = self.step.clone();
        self.contents(ui, &step, place.moved(0.0, 14.0 * (1.0 - enter)));
        ui.c.unfade(fade);
        ui.unclip(clip);
        ui.c.unfade(old);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Done(result) => self.done = Some(result),
            Event::NewCanvas => self.logo = None,
            _ => {}
        }
    }

    fn back(&self) -> Color {
        Color::hex(0).alpha(0.0)
    }

    fn later(&mut self) -> Vec<Later> {
        std::mem::take(&mut self.later)
    }
}
