//! Everything that can be changed.

use super::draw::{Align, Font, R, REGULAR, SEMIBOLD};
use super::shell::{Ui, id};
use super::widgets::{Look, size_text};
use super::{App, MARGIN, TOP, Update, open_link};
use crate::settings::Fit;
use crate::{desktop, library, menus, spawn_self, tray, video};

const INTERVALS: [(u32, &str); 6] = [
    (0, "Off"),
    (10, "10 min"),
    (30, "30 min"),
    (60, "1 h"),
    (180, "3 h"),
    (1440, "Daily"),
];
const FITS: [(Fit, &str); 3] = [
    (Fit::Fill, "Fill"),
    (Fit::Whole, "Fit"),
    (Fit::Stretch, "Stretch"),
];
const ROW: f32 = 70.0;
const WIDEST: f32 = 760.0;

/// Where the next row goes.
struct Rows {
    x: f32,
    w: f32,
    y: f32,
    group: usize,
    show: f32,
}

impl Rows {
    fn right(&self) -> f32 {
        self.x + self.w - 22.0
    }
}

impl App {
    /// A title and the card for the next `count` rows.
    fn group(&mut self, ui: &mut Ui, rows: &mut Rows, title: &str, count: usize) {
        rows.group += 1;
        rows.show = self.arrival(ui, rows.group * 2);
        rows.y += 30.0;
        let fade = ui.t.faint.alpha(rows.show);
        let line = R::new(rows.x + 8.0, rows.y, rows.w, 20.0);
        ui.c.text(title, Font(13.0, SEMIBOLD), line, Align::Start, fade);
        rows.y += 28.0;
        let card = R::new(rows.x, rows.y, rows.w, ROW * count as f32);
        ui.c.round(card, 24.0, ui.t.card.alpha(rows.show));
        ui.c.outline(card, 24.0, 1.0, ui.t.line.alpha(rows.show));
        for i in 1..count {
            let y = rows.y + ROW * i as f32;
            let line = R::new(rows.x + 22.0, y, rows.w - 44.0, 1.0);
            ui.c.fill(line, ui.t.line.alpha(0.8 * rows.show));
        }
    }

    /// Name and explanation on the left. `room` stays free on the right. Returns the middle.
    fn row(ui: &mut Ui, rows: &mut Rows, name: &str, about: &str, room: f32) -> f32 {
        let (x, y) = (rows.x + 22.0, rows.y);
        let w = rows.w - 44.0 - room - 14.0;
        rows.y += ROW;
        let (start, show) = (Align::Start, rows.show);
        let line = R::new(x, y + 14.0, w, 22.0);
        let font = Font(14.0, SEMIBOLD);
        ui.c.text(name, font, line, start, ui.t.text.alpha(show));
        let line = R::new(x, y + 36.0, w, 19.0);
        let font = Font(12.5, REGULAR);
        ui.c.text(about, font, line, start, ui.t.dim.alpha(show));
        y + ROW / 2.0
    }

    fn switch(ui: &mut Ui, rows: &mut Rows, name: &str, about: &str, on: &mut bool) -> bool {
        let middle = Self::row(ui, rows, name, about, 48.0);
        let switched = ui.toggle(id("switch", id(name, 0)), rows.right(), middle, *on);
        *on ^= switched;
        switched
    }

    fn pick(
        ui: &mut Ui,
        rows: &mut Rows,
        (name, about): (&str, &str),
        choices: &[&str],
        selected: Option<usize>,
    ) -> Option<usize> {
        let room = ui.choice_width(choices, Font(13.0, SEMIBOLD), 14.0) + 6.0;
        let middle = Self::row(ui, rows, name, about, room);
        ui.choice_box(name, rows.right(), middle, choices, selected)
    }

    /// A row with one button.
    fn act(
        ui: &mut Ui,
        rows: &mut Rows,
        name: &str,
        about: &str,
        button: &str,
        look: Look,
    ) -> bool {
        let w = ui.button_width(button, None);
        let middle = Self::row(ui, rows, name, about, w);
        let area = R::new(rows.right() - w, middle - 18.0, w, 36.0);
        ui.button(id("act", id(name, 0)), area, button, None, look)
    }

    pub(super) fn draw_settings(&mut self, ui: &mut Ui) {
        let w = (ui.w - 2.0 * MARGIN).min(WIDEST);
        let view = R::new(0.0, 0.0, ui.w, ui.h);
        let height = self.settings_height;
        let scroll = ui.scroll("settings", view, height, true);
        let about = format!("FrameLite {}", env!("CARGO_PKG_VERSION"));
        let left = (ui.w - w) / 2.0 + 8.0;
        self.heading(ui, left, TOP - scroll, "Settings", &about);
        let start = TOP + 56.0;
        let mut rows = Rows {
            x: (ui.w - w) / 2.0,
            w,
            y: start - scroll,
            group: 0,
            show: 1.0,
        };
        self.settings_look(ui, &mut rows);
        self.settings_play(ui, &mut rows);
        self.settings_system(ui, &mut rows);
        self.settings_height = rows.y + scroll + 40.0;
    }

    fn settings_look(&mut self, ui: &mut Ui, rows: &mut Rows) {
        self.group(ui, rows, "Appearance", 1);
        let selected = Some(usize::from(!self.settings.dark));
        let text = (
            "Theme",
            "Real black keeps the pixels of an OLED display off.",
        );
        if let Some(i) = Self::pick(ui, rows, text, &["AMOLED", "Light"], selected) {
            self.settings.dark = i == 0;
            menus::color(self.settings.dark);
            self.touch(0.0);
        }

        self.group(ui, rows, "Slideshow", 2);
        let names = INTERVALS.map(|i| i.1);
        let selected = INTERVALS.iter().position(|i| i.0 == self.settings.shuffle);
        let text = (
            "Change wallpaper",
            "A different one from your library each time.",
        );
        if let Some(i) = Self::pick(ui, rows, text, &names, selected) {
            self.settings.shuffle = INTERVALS[i].0;
            self.touch(0.0);
        }
        let mut on = self.settings.shuffle_favorites;
        let about = "Only wallpapers with a heart take part.";
        if Self::switch(ui, rows, "Favorites only", about, &mut on) {
            self.settings.shuffle_favorites = on;
            self.touch(0.0);
        }
    }

    fn settings_play(&mut self, ui: &mut Ui, rows: &mut Rows) {
        self.group(ui, rows, "Playback", 3);
        let names = FITS.map(|f| f.1);
        let selected = FITS.iter().position(|f| f.0 == self.settings.fit);
        let about = match self.settings.fit {
            Fit::Fill => "Fills the display; whatever sticks out is cropped.",
            Fit::Whole => "Shows the whole picture, with black bars if necessary.",
            Fit::Stretch => "Fills the display by changing the proportions.",
        };
        if let Some(i) = Self::pick(ui, rows, ("Size", about), &names, selected) {
            self.settings.fit = FITS[i].0;
            self.touch(0.0);
        }
        let about = if self.settings.max_fps == 60 {
            "Smoother, but needs about twice the energy."
        } else {
            "Best for saving energy. Most wallpapers have 30 anyway."
        };
        let selected = Some(usize::from(self.settings.max_fps == 60));
        let text = ("Frame rate", about);
        if let Some(i) = Self::pick(ui, rows, text, &["30 FPS", "60 FPS"], selected) {
            self.settings.max_fps = if i == 1 { 60 } else { 30 };
            self.touch(0.0);
        }
        let volume = self.settings.volume;
        let about = match volume {
            0 => "Muted. Without sound, FrameLite needs a little less memory.".to_owned(),
            v => format!("{v} %"),
        };
        let middle = Self::row(ui, rows, "Volume", &about, 200.0);
        let slider = R::new(rows.right() - 196.0, middle - 14.0, 190.0, 28.0);
        if let Some(v) = ui.slider(id("volume", 2), slider, volume as f32 / 100.0) {
            self.settings.volume = (v * 100.0).round() as u32;
            self.touch(0.12);
        }

        self.group(ui, rows, "Pause automatically", 3);
        let about = "Behind windows, when locked, with the display off and in energy saver.";
        let middle = Self::row(ui, rows, "When nobody can see it", about, 70.0);
        let area = R::new(rows.right() - 70.0, middle - 10.0, 70.0, 20.0);
        let font = Font(13.0, SEMIBOLD);
        ui.c.text("Always", font, area, Align::End, ui.t.dim);
        let mut on = self.settings.pause_on_battery;
        let about = "Continues as soon as the PC is plugged in.";
        if Self::switch(ui, rows, "On battery", about, &mut on) {
            self.settings.pause_on_battery = on;
            self.touch(0.0);
        }
        let mut on = self.settings.pause_on_fullscreen;
        let about = "On all displays while a game or movie fills one of them.";
        if Self::switch(ui, rows, "During full screen", about, &mut on) {
            self.settings.pause_on_fullscreen = on;
            self.touch(0.0);
        }
    }

    fn settings_system(&mut self, ui: &mut Ui, rows: &mut Rows) {
        self.group(ui, rows, "System", 3);
        let mut on = self.autostart;
        if Self::switch(
            ui,
            rows,
            "Start with Windows",
            "Your wallpaper is there right after signing in.",
            &mut on,
        ) {
            let exe = std::env::current_exe().ok().filter(|_| on);
            tray::set_autostart(exe.as_deref());
            // Shows what is really the case.
            self.autostart = tray::autostart();
        }
        let mut on = self.settings.auto_update;
        let about = "In the background, while this window is closed.";
        if Self::switch(ui, rows, "Install updates automatically", about, &mut on) {
            self.settings.auto_update = on;
            self.touch(0.0);
        }
        self.update_row(ui, rows);

        self.group(ui, rows, "Workshop", 1);
        let mut on = self.settings.all_ratings;
        let about = "Also finds wallpapers that are not suitable for everyone.";
        if Self::switch(ui, rows, "All age ratings", about, &mut on) {
            self.settings.all_ratings = on;
            self.touch(0.0);
        }

        self.group(ui, rows, "Storage", 1);
        let about = match self.cache {
            None => "Adding up…".to_owned(),
            Some(bytes) => format!(
                "{} · copies in the size of your display, at most 2 GB.",
                size_text(bytes)
            ),
        };
        if Self::act(ui, rows, "Prepared videos", &about, "Clean up", Look::Soft) {
            library::clear_cache(&self.prepared_in_use());
            self.measure_cache();
        }

        self.group(ui, rows, "About", 3);
        let about = "Free and open source, made by StrongeGurke.";
        if Self::act(ui, rows, "Project page", about, "Open GitHub", Look::Soft) {
            open_link(env!("CARGO_PKG_REPOSITORY"));
        }
        let about = "Ends the wallpaper too, until you open FrameLite again.";
        if Self::act(ui, rows, "Quit FrameLite", about, "Quit", Look::Soft) {
            self.later.push(Box::new(|_| crate::quit()));
        }
        let about = "Your own videos and your Workshop library stay.";
        if Self::act(ui, rows, "Uninstall", about, "Uninstall…", Look::Soft) {
            spawn_self(&["--uninstall"]);
        }
    }

    fn update_row(&mut self, ui: &mut Ui, rows: &mut Rows) {
        let version = env!("CARGO_PKG_VERSION");
        let (about, button) = match &self.update {
            Update::Unknown => (format!("Installed: {version}"), "Check now"),
            Update::Checking => ("Looking for a newer version…".to_owned(), ""),
            Update::Current => (format!("{version} is the newest version."), "Check again"),
            Update::Available(r) => (format!("Version {} is ready.", r.name()), "Install"),
            Update::Loading => ("Downloading. FrameLite restarts by itself.".to_owned(), ""),
            Update::Failed(e) => (e.clone(), "Try again"),
        };
        if button.is_empty() {
            let middle = Self::row(ui, rows, "Updates", &about, 40.0);
            let at = (rows.right() - 14.0, middle);
            let color = ui.t.text;
            ui.progress_ring(id("update", 0), at, 10.0, 2.5, None, color);
            return;
        }
        let ready = matches!(self.update, Update::Available(_));
        let look = if ready { Look::Strong } else { Look::Soft };
        if Self::act(ui, rows, "Updates", &about, button, look) {
            if ready {
                self.install_update();
            } else {
                self.look_for_updates();
            }
        }
    }

    /// The prepared copies of everything on screen right now.
    fn prepared_in_use(&self) -> Vec<std::path::PathBuf> {
        let bounds: Vec<desktop::Rect> = self.monitors.iter().map(|m| m.bounds).collect();
        let mut files = Vec::new();
        let mut paths: Vec<_> = self
            .monitors
            .iter()
            .filter_map(|m| self.selection.for_monitor(&m.id))
            .collect();
        paths.dedup();
        for path in paths {
            let Some(wallpaper) = library::resolve(path) else {
                continue;
            };
            files.extend(video::cached_path(
                &wallpaper.video,
                &bounds,
                self.settings.max_fps,
            ));
        }
        files
    }
}
