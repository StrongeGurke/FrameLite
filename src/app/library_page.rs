//! The wallpapers on this PC.

use super::draw::{Align, Color, Font, R, REGULAR, SEMIBOLD};
use super::motion::{QUICK, SMOOTH};
use super::pictures::Source;
use super::sheet::{Sheet, What};
use super::shell::{Kind, Ui, id, id_of};
use super::widgets::{Look, icon, size_text};
use super::{App, Grid, MARGIN, Page, Preview, Sort, TOP};
use crate::engine::Flag;
use crate::library::Wallpaper;

const SORTS: [(Sort, &str); 3] = [
    (Sort::Newest, "Newest"),
    (Sort::Name, "Name"),
    (Sort::Size, "Size"),
];
const WHITE: Color = Color::hex(0xff_ffff);

impl App {
    fn visible_wallpapers(&self) -> Vec<Wallpaper> {
        let wanted = self.search.text.trim().to_lowercase();
        let mut list: Vec<_> = self
            .library
            .wallpapers
            .iter()
            .filter(|w| wanted.is_empty() || w.title.to_lowercase().contains(&wanted))
            .filter(|w| !self.favorites_only || self.settings.favorites.contains(&w.key()))
            .cloned()
            .collect();
        match self.sort {
            // They come that way.
            Sort::Newest => {}
            Sort::Name => list.sort_by_key(|w| w.title.to_lowercase()),
            Sort::Size => list.sort_by_key(|w| std::cmp::Reverse(w.bytes)),
        }
        list
    }

    pub(super) fn draw_library(&mut self, ui: &mut Ui) {
        const TEXT: f32 = 48.0;
        let list = self.visible_wallpapers();
        if std::mem::take(&mut self.scroll_up) {
            ui.scroll_to("library", 0.0);
        }
        let grid = Grid::new(ui.w - 2.0 * MARGIN, 250.0, 20.0, 9.0 / 16.0, TEXT);
        let first = TOP + 88.0;
        let note = if self.library.unsupported > 0 {
            60.0
        } else {
            20.0
        };
        let content = first + grid.height(list.len()) + note;
        let view = R::new(0.0, 0.0, ui.w, ui.h);
        let on = self.sheet.is_none();
        let scroll = ui.scroll("library", view, content, on);

        let bytes = list.iter().map(|w| w.bytes).sum();
        self.library_heading(ui, TOP - scroll, list.len(), bytes);

        if self.loaded && list.is_empty() {
            self.library_empty(ui);
        }
        for (i, wallpaper) in list.iter().enumerate() {
            let key = wallpaper.key();
            let (x, y) = grid.cell(i);
            let (w, h) = grid.card;
            // Skip what is far outside, but not what is just gliding in from there.
            if y + first - scroll > ui.h + h || y + first + h - scroll < -h {
                continue;
            }
            let x = ui.spring(id_of("card x", &key), x, SMOOTH);
            let y = ui.spring(id_of("card y", &key), y, SMOOTH);
            let row = (i / grid.columns).saturating_sub((scroll / grid.card.1) as usize);
            let show = self.arrival(ui, 1 + row * 2 + i % grid.columns);
            let area = R::new(x, y + first - scroll + 26.0 * (1.0 - show), w, h);
            let old = ui.c.fade(show);
            self.library_card(ui, wallpaper, &key, area, h - TEXT);
            ui.c.unfade(old);
        }
        if self.library.unsupported > 0 && self.search.text.is_empty() {
            let text = match self.library.unsupported {
                1 => "1 scene or web wallpaper from your Workshop is not shown.".to_owned(),
                n => format!("{n} scene and web wallpapers from your Workshop are not shown."),
            };
            let text = format!("{text} FrameLite plays videos.");
            let y = first + grid.height(list.len()) - scroll;
            let area = R::new(
                MARGIN,
                y.max(TOP + 100.0 - scroll),
                ui.w - 2.0 * MARGIN,
                30.0,
            );
            let area = if list.is_empty() {
                R {
                    y: ui.h - 56.0,
                    ..area
                }
            } else {
                area
            };
            let font = Font(13.0, REGULAR);
            ui.c.text(&text, font, area, Align::Center, ui.t.faint);
        }
    }

    fn library_heading(&mut self, ui: &mut Ui, y: f32, count: usize, bytes: u64) {
        let words = self.search.text.trim().to_owned();
        let below = if !self.loaded {
            "Looking for your wallpapers…".to_owned()
        } else if !words.is_empty() {
            format!("{count} found for “{words}”")
        } else {
            let word = if count == 1 { "video" } else { "videos" };
            format!("{count} {word} · {}", size_text(bytes))
        };
        self.heading(ui, MARGIN, y, "Library", &below);

        let show = self.arrival(ui, 1);
        let old = ui.c.fade(show);
        let middle = y + 30.0 + 16.0 * (1.0 - show);
        let mut right = ui.w - MARGIN;
        let w = ui.button_width("Add video", Some(icon::ADD));
        let area = R::new(right - w, middle - 20.0, w, 40.0);
        let add = id("library", 0);
        if ui.button(add, area, "Add video", Some(icon::ADD), Look::Strong) {
            self.pick_videos();
        }
        right -= w + 12.0;
        let names = SORTS.map(|s| s.1);
        let selected = SORTS.iter().position(|s| s.0 == self.sort);
        if let Some(i) = ui.choice_box("sort", right, middle, &names, selected) {
            self.sort = SORTS[i].0;
            self.scroll_up = true;
        }
        right -= ui.choice_width(&names, Font(13.0, SEMIBOLD), 14.0) + 6.0 + 12.0;
        let hearts = id("library", 1);
        let (glyph, look) = if self.favorites_only {
            (icon::HEART_FULL, Look::Strong)
        } else {
            (icon::HEART, Look::Soft)
        };
        let at = (right - 18.0, middle);
        if ui.icon_button(hearts, at, 36.0, glyph, look) {
            self.favorites_only = !self.favorites_only;
            self.scroll_up = true;
        }
        ui.tip(hearts, R::around(at, 36.0, 36.0), "Favorites only");
        ui.c.unfade(old);
    }

    fn library_empty(&mut self, ui: &mut Ui) {
        if !self.search.text.is_empty() {
            let search = ("Search the Workshop", icon::SEARCH);
            let text = "Nothing in your library has this name.";
            if self
                .notice(ui, icon::SEARCH, "Nothing found", text, &[search])
                .is_some()
            {
                let words = self.search.text.clone();
                self.go(Page::Workshop);
                self.search.set(&words);
                self.workshop.typed(self.now - 1.0);
            }
            return;
        }
        if self.favorites_only {
            let text = "Point at a wallpaper and click its heart.";
            let all = ("Show all", icon::FILM);
            if self
                .notice(ui, icon::HEART, "No favorites yet", text, &[all])
                .is_some()
            {
                self.favorites_only = false;
            }
            return;
        }
        let buttons = [
            ("Browse the Workshop", icon::SEARCH),
            ("Add a video", icon::ADD),
        ];
        let text = "Get one from the Steam Workshop, or drop any video into this window.";
        match self.notice(ui, icon::FILM, "No wallpapers yet", text, &buttons) {
            Some(0) => self.go(Page::Workshop),
            Some(_) => self.pick_videos(),
            None => {}
        }
    }

    fn library_card(&mut self, ui: &mut Ui, wallpaper: &Wallpaper, key: &str, area: R, tall: f32) {
        const RADIUS: f32 = 20.0;
        let this = id_of("card", key);
        let what = What::Local(wallpaper.clone());
        let source = Source::Video(wallpaper.video.clone());
        let picture = R { h: tall, ..area };
        // It has flown over to the sheet.
        if let Some(sheet) = &mut self.sheet
            && sheet.what == what
        {
            sheet.origin = picture;
            return self.card_text(
                ui,
                area,
                tall,
                &wallpaper.title,
                &size_text(wallpaper.bytes),
            );
        }
        ui.hit(this, area, Kind::Button);
        let (play, heart) = (id_of("card play", key), id_of("card heart", key));
        let inside = [this, play, heart]
            .iter()
            .any(|&i| ui.is_hot(i) || ui.focused(i));
        let hover = ui.spring(id_of("card hover", key), f32::from(inside), SMOOTH);
        let press = ui.press(this);
        let old =
            ui.c.zoom(picture.center(), 1.0 + 0.015 * hover - 0.025 * press);
        if inside {
            self.wanted = Some(Preview::Video(wallpaper.video.clone()));
        }
        let moving = Preview::Video(wallpaper.video.clone());
        self.art(
            ui,
            &source,
            Some(&moving),
            picture,
            RADIUS,
            1.0 + 0.04 * hover,
        );
        ui.c.outline(picture, RADIUS, 1.0, ui.t.text.alpha(0.22 * hover));

        let on = self.shown_on(key).len();
        let shown = on > 0;
        let favorite = self.settings.favorites.iter().any(|f| f == key);
        let badge = ui.spring(id_of("card badge", key), f32::from(shown), QUICK);
        if badge > 0.01 {
            let paused = Flag::Paused.is_in(self.status);
            let text = if paused { "Paused" } else { "On your desktop" };
            let font = Font(12.0, SEMIBOLD);
            let w = ui.c.measure(text, font).0 + 42.0;
            let pill = R::new(picture.x + 12.0, picture.y + 12.0, w, 28.0);
            let fade = ui.c.fade(badge);
            ui.c.round(pill, 14.0, Color::hex(0).alpha(0.82));
            ui.c.outline(pill, 14.0, 1.0, WHITE.alpha(0.16));
            let at = (pill.x + 17.0, pill.center().1);
            let playing = Flag::Playing.is_in(self.status);
            ui.bars(id_of("card bars", key), at, 11.0, playing, WHITE);
            let label = R::new(pill.x + 30.0, pill.y, w - 30.0, pill.h);
            ui.c.text(text, font, label, Align::Start, WHITE);
            ui.c.unfade(fade);
        }
        // Buttons on a picture are black or white in every theme.
        let theme = std::mem::replace(&mut ui.t, &super::theme::AMOLED);
        let at = (picture.right() - 28.0, picture.y + 28.0);
        let fade = ui.c.fade(if favorite { 1.0 } else { hover });
        let glyph = if favorite {
            icon::HEART_FULL
        } else {
            icon::HEART
        };
        if ui.icon_button(heart, at, 34.0, glyph, Look::Soft) {
            self.toggle_favorite(key);
        }
        ui.c.unfade(fade);
        let at = (
            picture.right() - 30.0,
            picture.bottom() - 30.0 + 6.0 * (1.0 - hover),
        );
        let everywhere = on == self.monitors.len();
        let fade = ui.c.fade(if everywhere { 0.0 } else { hover });
        if !everywhere && ui.icon_button(play, at, 40.0, icon::PLAY, Look::Strong) {
            let all: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
            self.set_wallpaper(wallpaper, &all);
        }
        ui.tip(play, R::around(at, 40.0, 40.0), "Set wallpaper");
        ui.c.unfade(fade);
        ui.t = theme;

        ui.focus_ring(this, picture, RADIUS);
        ui.c.set_transform(old);
        self.card_text(
            ui,
            area,
            tall,
            &wallpaper.title,
            &size_text(wallpaper.bytes),
        );
        if ui.clicked(this) {
            self.sheet = Some(Sheet::new(what, picture, &self.monitors));
        }
    }

    /// Title and one more line below a picture.
    pub(super) fn card_text(&self, ui: &Ui, area: R, tall: f32, title: &str, below: &str) {
        let line = |y: f32, h: f32| R::new(area.x + 6.0, area.y + tall + y, area.w - 12.0, h);
        let start = Align::Start;
        ui.c.text(
            title,
            Font(14.0, SEMIBOLD),
            line(8.0, 20.0),
            start,
            ui.t.text,
        );
        ui.c.text(
            below,
            Font(12.0, REGULAR),
            line(28.0, 17.0),
            start,
            ui.t.faint,
        );
    }
}
