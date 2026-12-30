//! The black island at the top. It is navigation, search field, player and messages in one, and
//! changes its shape between them.

use std::path::PathBuf;

use super::draw::{Align, BOLD, Color, Font, R, REGULAR, SEMIBOLD};
use super::motion::{LIVELY, QUICK, SMOOTH};
use super::pictures::Source;
use super::shell::{Kind, Ui, id};
use super::widgets::{Look, icon};
use super::{App, PAGES, Page, open_link, theme};
use crate::engine::Flag;
use crate::library::{Selection, Wallpaper};
use crate::{WM_NEXT, WM_PAUSE, spawn_self, tell_player};

/// What the button of a message does.
#[derive(Clone)]
pub enum Undo {
    /// Back to these wallpapers.
    Selection(Selection),
    /// Bring this video back.
    Remove(PathBuf, Selection),
    Play(Wallpaper),
    /// Show what is new in this version.
    Notes,
    StartSteam,
}

/// A message, laid out like a call on a phone: picture, three lines, one button.
#[derive(Clone, Default)]
pub struct Toast {
    pub picture: Option<Source>,
    /// Without a picture.
    pub symbol: char,
    pub above: String,
    pub title: String,
    pub below: String,
    pub action: Option<(&'static str, Undo)>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Nav,
    Search,
    Player,
    Toast,
}

#[derive(Default)]
pub struct Island {
    searching: bool,
    /// The player part is open.
    open: bool,
    toast: Option<Toast>,
    /// Seconds it has been visible without the mouse on it, and when they were counted last.
    shown_for: f64,
    counted: f64,
    /// Stays until it has faded away.
    fading: Option<Toast>,
    select_text: bool,
}

const TOAST_SECONDS: f64 = 5.5;
/// Upper edge of the island.
const TOP: f32 = 12.0;
/// Width of the open player.
const PLAYER: f32 = 500.0;
const NAV_FONT: Font = Font(14.0, SEMIBOLD);
const NAV_PAD: f32 = 16.0;
const WHITE: Color = Color::hex(0xff_ffff);

impl Island {
    pub fn toast(&mut self, toast: Toast) {
        self.toast = Some(toast);
        self.shown_for = 0.0;
        self.open = false;
    }

    /// Gives the current message a button.
    pub fn offer(&mut self, action: (&'static str, Undo)) {
        if let Some(toast) = &mut self.toast {
            toast.action = Some(action);
        }
    }

    pub fn open_search(&mut self) {
        self.searching = true;
        self.select_text = true;
        self.toast = None;
        self.open = false;
    }

    /// Whether Esc belongs to the island.
    pub fn is_open(&self) -> bool {
        self.searching || self.open || self.toast.is_some()
    }

    fn mode(&self) -> Mode {
        if self.toast.is_some() {
            Mode::Toast
        } else if self.open {
            Mode::Player
        } else if self.searching {
            Mode::Search
        } else {
            Mode::Nav
        }
    }
}

impl App {
    pub(super) fn draw_island(&mut self, ui: &mut Ui) {
        let outside = ui.t;
        // The island is black in every theme.
        ui.t = &theme::AMOLED;

        let mode = self.island.mode();
        if mode == Mode::Player {
            // A click next to it closes it.
            let around = id("island", 1);
            ui.hit(around, R::new(0.0, 0.0, ui.w, ui.h), Kind::Wall);
            if ui.clicked(around) || ui.m.take_key(super::VK_ESCAPE) {
                self.island.open = false;
            }
        }
        let names: Vec<&str> = PAGES.iter().map(|p| p.1).collect();
        let pages = ui.choice_width(&names, NAV_FONT, NAV_PAD);
        let loading = !self.downloads.is_empty() || !self.discover.downloads.is_empty();
        let extra = ui.spring(id("island", 2), if loading { 42.0 } else { 0.0 }, SMOOTH);
        let many = self.monitors.len() > 1;
        let (w, h, radius) = match mode {
            Mode::Nav => (pages + 40.0 + 40.0 + 26.0 + extra, 52.0, 26.0),
            Mode::Search => (460.0, 52.0, 26.0),
            Mode::Player => (PLAYER, if many { 212.0 } else { 194.0 }, 38.0),
            Mode::Toast => (self.toast_width(ui), 116.0, 38.0),
        };
        let w = ui.spring(id("island", 3), w, LIVELY);
        let h = ui.spring(id("island", 4), h, LIVELY);
        let radius = ui.spring(id("island", 5), radius, SMOOTH);
        let area = R::new((ui.w - w) / 2.0, TOP, w, h);

        let strength = if self.settings.dark { 0.7 } else { 0.3 };
        ui.c.shadow(area, radius, 26.0, strength);
        ui.c.round(area, radius, Color::hex(0));
        ui.c.outline(area, radius, 1.0, WHITE.alpha(0.16));
        ui.hit(id("island", 0), area, Kind::Wall);

        let clip = ui.clip(area.inset(1.0));
        for this in [Mode::Nav, Mode::Search, Mode::Player, Mode::Toast] {
            let on = this == mode;
            let show = ui.spring(id("island mode", this as u64), f32::from(on), QUICK);
            if show < 0.01 {
                continue;
            }
            ui.passive = !on;
            let old = ui.c.fade(if on { show } else { show * show });
            let zoom = ui.c.zoom((ui.w / 2.0, TOP + 26.0), 0.94 + 0.06 * show);
            match this {
                Mode::Nav => self.island_nav(ui, &names, pages, extra),
                Mode::Search => self.island_search(ui),
                Mode::Player => self.island_player(ui),
                Mode::Toast => self.island_toast(ui),
            }
            ui.c.set_transform(zoom);
            ui.c.unfade(old);
        }
        ui.passive = false;
        ui.unclip(clip);
        ui.t = outside;
    }

    fn state_text(&self) -> &'static str {
        let is = |flag: Flag| flag.is_in(self.status);
        match () {
            () if !is(Flag::Running) => "FrameLite is not running",
            () if !is(Flag::Selected) => "No wallpaper yet",
            () if is(Flag::Preparing) => "Preparing for your screen…",
            () if is(Flag::Paused) => "Paused",
            () if is(Flag::Failed) => "This video cannot be played",
            () if is(Flag::Playing) => "Now playing",
            () if is(Flag::Covered) => "Resting behind your windows",
            () if is(Flag::EnergySaver) => "Resting to save energy",
            () if is(Flag::OnBattery) => "Resting on battery",
            () if is(Flag::Fullscreen) => "Resting during full screen",
            () => "Resting",
        }
    }

    fn is_playing(&self) -> bool {
        Flag::Playing.is_in(self.status)
    }

    /// The current wallpaper as a small picture.
    fn island_picture(&mut self, ui: &mut Ui, area: R, radius: f32) {
        match self.current.as_ref().map(|w| w.video.clone()) {
            Some(video) => self.art(ui, &Source::Video(video), None, area, radius, 1.0),
            None => {
                ui.c.round(area, radius, ui.t.raised);
                ui.c.icon(icon::FILM, area.h * 0.42, area.center(), ui.t.dim);
            }
        }
    }

    fn island_nav(&mut self, ui: &mut Ui, names: &[&str], pages: f32, extra: f32) {
        let total = pages + 106.0 + extra;
        let left = (ui.w - total) / 2.0;
        let middle = TOP + 26.0;

        let picture = R::new(left + 7.0, middle - 19.0, 38.0, 38.0);
        let this = id("island", 10);
        ui.hit(this, picture, Kind::Button);
        let hover = ui.hover(this);
        let press = ui.press(this);
        let zoom =
            ui.c.zoom(picture.center(), 1.0 + 0.06 * hover - 0.1 * press);
        self.island_picture(ui, picture, 19.0);
        if self.current.is_some() {
            ui.c.round(picture, 19.0, Color::hex(0).alpha(0.38));
            if Flag::Preparing.is_in(self.status) {
                let ring = id("island", 11);
                ui.progress_ring(ring, picture.center(), 11.0, 2.5, None, WHITE);
            } else if Flag::Paused.is_in(self.status) {
                ui.c.icon(icon::PAUSE, 14.0, picture.center(), WHITE);
            } else {
                let playing = self.is_playing();
                ui.bars(id("island", 12), picture.center(), 14.0, playing, WHITE);
            }
        }
        ui.focus_ring(this, picture, 19.0);
        ui.c.set_transform(zoom);
        ui.tip(this, picture, self.state_text());
        if ui.clicked(this) {
            self.island.open = true;
        }

        let choice = R::new(left + 54.0, middle - 18.0, pages, 36.0);
        let selected = PAGES.iter().position(|p| p.0 == self.page);
        if let Some(i) = ui.choice("nav", choice, names, selected, NAV_FONT, NAV_PAD) {
            self.go(PAGES[i].0);
        }

        let mut x = choice.right() + 26.0;
        let search = id("island", 13);
        let look = !self.search.text.is_empty() && self.page != Page::Settings;
        if look {
            ui.c.dot((x, middle), 18.0, WHITE.alpha(0.18));
        }
        let here = R::around((x, middle), 38.0, 38.0);
        if ui.quiet_button(search, (x, middle), 38.0, icon::SEARCH) {
            if self.page == Page::Settings {
                self.go(Page::Library);
            }
            self.island.open_search();
        }
        ui.tip(search, here, "Search (Ctrl+F)");
        if extra > 1.0 {
            x += 42.0;
            let web = &self.discover.downloads;
            let count = self.downloads.len() + web.len();
            let sum = self.downloads.values().sum::<f32>() + web.values().sum::<f32>();
            let done = sum / count.max(1) as f32;
            let old = ui.c.fade(extra / 42.0);
            let ring = id("island", 14);
            ui.hit(ring, R::around((x, middle), 34.0, 34.0), Kind::Button);
            ui.progress_ring(id("island", 15), (x, middle), 11.0, 2.5, Some(done), WHITE);
            let text = match count {
                1 => "Downloading 1 wallpaper".to_owned(),
                n => format!("Downloading {n} wallpapers"),
            };
            ui.tip(ring, R::around((x, middle), 34.0, 34.0), &text);
            if ui.clicked(ring) {
                self.go(if self.downloads.is_empty() {
                    Page::Discover
                } else {
                    Page::Workshop
                });
            }
            ui.c.unfade(old);
        }
    }

    fn island_search(&mut self, ui: &mut Ui) {
        let area = R::new(ui.w / 2.0 - 230.0, TOP, 460.0, 52.0);
        let middle = area.center().1;
        ui.c.icon(icon::SEARCH, 16.0, (area.x + 28.0, middle), ui.t.dim);
        let field = id("search field", 0);
        if !ui.passive {
            if std::mem::take(&mut self.island.select_text) {
                ui.m.focus = field;
                ui.m.show_focus = false;
                self.search.select_all();
            }
            if ui.m.take_key(super::VK_ESCAPE) {
                self.search.set("");
                self.island.searching = false;
            }
            // Enter or a click elsewhere keeps the text and shows the pages again.
            if ui.m.take_key(super::VK_RETURN) || ui.m.focus != field {
                self.island.searching = false;
            }
        }
        let hint = match self.page {
            Page::Workshop => "Search the Workshop",
            Page::Discover => self.discover.hint(),
            _ => "Search your library",
        };
        let text = R::new(area.x + 50.0, area.y, area.w - 104.0, area.h);
        if ui.field(field, text, &mut self.search, hint) {
            self.search_changed();
        }
        let close = id("island", 20);
        let at = (area.right() - 27.0, middle);
        if ui.icon_button(close, at, 34.0, icon::CLOSE, Look::Soft) {
            self.search.set("");
            self.search_changed();
            self.island.searching = false;
        }
    }

    fn island_player(&mut self, ui: &mut Ui) {
        let many = self.monitors.len() > 1;
        let area = R::new((ui.w - PLAYER) / 2.0, TOP, PLAYER, 194.0);
        let picture = R::new(area.x + 18.0, area.y + 18.0, 142.0, 86.0);
        self.island_picture(ui, picture, 20.0);

        let x = picture.right() + 16.0;
        let w = area.right() - 60.0 - x;
        let white = ui.t.text;
        if self.is_playing() {
            let at = (x + 6.0, area.y + 32.0);
            ui.bars(id("island", 30), at, 11.0, true, ui.t.good);
        }
        let shift = if self.is_playing() { 20.0 } else { 0.0 };
        let line = |y: f32, h: f32, shift: f32| R::new(x + shift, area.y + y, w - shift, h);
        let state = self.state_text();
        ui.c.text(
            state,
            Font(12.0, SEMIBOLD),
            line(23.0, 18.0, shift),
            Align::Start,
            ui.t.dim,
        );
        let title = self
            .current
            .as_ref()
            .map_or("Choose a wallpaper", |w| w.title.as_str())
            .to_owned();
        ui.c.text(
            &title,
            Font(19.0, BOLD),
            line(42.0, 28.0, 0.0),
            Align::Start,
            white,
        );
        if many && self.current.is_some() {
            let mut shown: Vec<_> = self
                .monitors
                .iter()
                .filter_map(|m| self.selection.for_monitor(&m.id))
                .map(crate::library::normalized)
                .collect();
            shown.sort_unstable();
            shown.dedup();
            let text = match shown.len() {
                0 | 1 => format!("On {} displays", self.monitors.len()),
                n => format!("{n} wallpapers on {} displays", self.monitors.len()),
            };
            let font = Font(13.0, REGULAR);
            ui.c.text(&text, font, line(70.0, 20.0, 0.0), Align::Start, ui.t.dim);
        }

        let close = (area.right() - 34.0, area.y + 34.0);
        if ui.icon_button(id("island", 31), close, 34.0, icon::CLOSE, Look::Soft) {
            self.island.open = false;
        }

        let y = area.y + if many { 152.0 } else { 146.0 };
        let paused = Flag::Paused.is_in(self.status);
        let (glyph, tip) = if paused {
            (icon::PLAY, "Continue")
        } else {
            (icon::PAUSE, "Pause")
        };
        let at = (area.x + 44.0, y);
        let pause = id("island", 32);
        if ui.icon_button(pause, at, 48.0, glyph, Look::Strong) {
            if Flag::Running.is_in(self.status) {
                tell_player(WM_PAUSE, usize::from(!paused));
                // The answer arrives soon; until then, show what it will be.
                self.status ^= 1 << Flag::Paused as isize;
            } else {
                spawn_self(&[]);
            }
        }
        ui.tip(pause, R::around(at, 48.0, 48.0), tip);
        let at = (at.0 + 56.0, y);
        let next = id("island", 33);
        if ui.icon_button(next, at, 44.0, icon::NEXT, Look::Soft) {
            tell_player(WM_NEXT, 0);
        }
        ui.tip(next, R::around(at, 44.0, 44.0), "Next wallpaper");

        let x = at.0 + 48.0;
        let sound = id("island", 34);
        let volume = self.settings.volume;
        let glyph = if volume == 0 { icon::MUTE } else { icon::SOUND };
        if ui.quiet_button(sound, (x, y), 40.0, glyph) {
            self.settings.volume = if volume == 0 { 50 } else { 0 };
            self.touch(0.0);
        }
        ui.tip(
            sound,
            R::around((x, y), 40.0, 40.0),
            if volume == 0 { "Sound on" } else { "Mute" },
        );
        let slider = R::new(x + 32.0, y - 14.0, area.right() - 32.0 - x - 32.0, 28.0);
        if let Some(v) = ui.slider(id("volume", 1), slider, volume as f32 / 100.0) {
            self.settings.volume = (v * 100.0).round() as u32;
            self.touch(0.12);
        }
    }

    /// Room for the whole title, within reason.
    fn toast_width(&self, ui: &Ui) -> f32 {
        let toast = self.island.toast.as_ref().or(self.island.fading.as_ref());
        let Some(toast) = toast else {
            return 420.0;
        };
        let title = ui.c.measure(&toast.title, Font(19.0, BOLD)).0;
        let below = ui.c.measure(&toast.below, Font(13.0, REGULAR)).0;
        let button = toast
            .action
            .as_ref()
            .map_or(0.0, |(text, _)| ui.button_width(text, None) + 12.0);
        (100.0 + title.max(below) + 14.0 + button + 66.0).clamp(400.0, 640.0)
    }

    fn island_toast(&mut self, ui: &mut Ui) {
        if !ui.passive {
            self.island.fading = self.island.toast.clone();
        }
        let Some(toast) = self.island.fading.clone() else {
            return;
        };
        let w = self.toast_width(ui);
        let area = R::new((ui.w - w) / 2.0, TOP, w, 116.0);
        let picture = R::new(area.x + 14.0, area.y + 14.0, 70.0, 88.0);
        match &toast.picture {
            Some(source) => self.art(ui, source, None, picture, 24.0, 1.0),
            None => {
                ui.c.round(picture, 24.0, ui.t.raised);
                if toast.symbol == char::default() {
                    ui.c.icon(icon::CHECK, 26.0, picture.center(), WHITE);
                } else {
                    ui.c.icon(toast.symbol, 26.0, picture.center(), WHITE);
                }
            }
        }
        let close = (area.right() - 36.0, area.center().1);
        let mut right = area.right() - 66.0;
        if let Some((text, action)) = &toast.action {
            let w = ui.button_width(text, None);
            let button = R::new(right - w, area.center().1 - 20.0, w, 40.0);
            if ui.button(id("toast", 0), button, text, None, Look::Strong) {
                self.island.toast = None;
                self.undo(action.clone());
            }
            right -= w + 12.0;
        }
        let x = picture.right() + 16.0;
        let line = |y: f32, h: f32| R::new(x, area.y + y, right - x, h);
        let (small, large) = (Font(12.0, SEMIBOLD), Font(19.0, BOLD));
        let start = Align::Start;
        ui.c.text(&toast.above, small, line(24.0, 18.0), start, WHITE);
        ui.c.text(&toast.title, large, line(42.0, 28.0), start, WHITE);
        let small = Font(13.0, REGULAR);
        ui.c.text(&toast.below, small, line(71.0, 20.0), start, ui.t.dim);
        if ui.icon_button(id("toast", 1), close, 38.0, icon::CLOSE, Look::Soft) {
            self.island.toast = None;
        }
        if ui.passive {
            return;
        }
        // Who goes on with something else has seen it.
        let elsewhere = ui.m.clicked != 0 && !ui.m.mouse.is_some_and(|at| area.has(at));
        let old_enough = self.island.shown_for > 0.0;
        if ui.m.take_key(super::VK_ESCAPE) || (elsewhere && old_enough) {
            self.island.toast = None;
        }
        // Counts only while nobody is reading or about to click.
        let reading = ui.m.mouse.is_some_and(|at| area.has(at)) || !ui.m.active;
        const TICK: f64 = 0.25;
        let passed = (ui.now - self.island.counted).min(2.0 * TICK);
        self.island.counted = ui.now;
        if !reading {
            self.island.shown_for += passed;
            if self.island.shown_for >= TOAST_SECONDS {
                self.island.toast = None;
            }
            ui.wake(ui.now + TICK);
        }
    }

    fn search_changed(&mut self) {
        match self.page {
            Page::Workshop => self.workshop.typed(self.now),
            Page::Discover => self.discover.typed(self.now),
            _ => self.scroll_up = true,
        }
    }

    pub(super) fn open_store(&self) {
        open_link("https://store.steampowered.com/app/431960/");
    }
}
