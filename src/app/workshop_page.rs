//! Searching the Steam Workshop.

use std::collections::HashSet;

use super::draw::{Align, Color, Font, R, SEMIBOLD};
use super::motion::{QUICK, SMOOTH};
use super::pictures::Source;
use super::sheet::{Sheet, What};
use super::shell::{Kind, Ui, id};
use super::widgets::{Look, count_text, icon, size_text};
use super::{App, Grid, MARGIN, Page, Preview, TOP, open_link};
use crate::steam::{GENRES, Item, Order, PAGE_SIZE, Request, Search, Trouble};

const ORDERS: [(Order, &str); 4] = [
    (Order::Trending, "Trending"),
    (Order::Popular, "Popular"),
    (Order::TopRated, "Top rated"),
    (Order::Newest, "Newest"),
];
/// After the last letter, so not every letter causes a search.
const DEBOUNCE: f64 = 0.35;
/// Steam needs a moment to start.
const RETRY: f64 = 4.0;

#[derive(Default)]
pub struct Workshop {
    order: Order,
    genre: Option<&'static str>,
    items: Vec<Item>,
    known: HashSet<u64>,
    /// The number of the current search, and what it was for.
    number: u64,
    asked: Option<Search>,
    page: u32,
    loading: bool,
    total: u32,
    trouble: Option<(Trouble, f64)>,
    /// Someone is typing; search at this time.
    due: Option<f64>,
    /// The results on screen belong to an older search.
    stale: bool,
    /// The results are completely new.
    fresh: bool,
}

/// What to say, and what can be done about it.
pub fn explain(trouble: Trouble) -> (&'static str, &'static str) {
    match trouble {
        Trouble::Missing => (
            "Wallpaper Engine is not installed",
            "The Workshop belongs to it. FrameLite only needs it to be installed, not running.",
        ),
        Trouble::SteamOff => (
            "Steam is not running",
            "The Workshop needs Steam. This page continues by itself once you are signed in.",
        ),
        Trouble::NotOwned => (
            "Wallpaper Engine is not in this Steam account",
            "Its Workshop is only open to people who own it. Your own videos always work.",
        ),
        Trouble::Silent => (
            "Steam does not answer",
            "Please check your internet connection and try again.",
        ),
    }
}

impl Workshop {
    pub fn typed(&mut self, now: f64) {
        self.due = Some(now + DEBOUNCE);
    }

    /// Searches again from the beginning.
    pub fn restart(&mut self) {
        self.asked = None;
        self.trouble = None;
    }

    pub fn found(&mut self, number: u64, page: u32, total: u32, items: Vec<Item>) {
        if number != self.number {
            return;
        }
        if page == 1 {
            self.items.clear();
            self.known.clear();
            (self.fresh, self.stale) = (true, false);
        }
        (self.page, self.total, self.loading) = (page, total, false);
        self.trouble = None;
        // The order may change between two pages; nothing should appear twice.
        for item in items {
            if self.known.insert(item.id) {
                self.items.push(item);
            }
        }
    }

    pub fn failed(&mut self, number: u64, trouble: Trouble, now: f64) {
        if number == self.number {
            self.loading = false;
            self.trouble = Some((trouble, now));
            if self.stale {
                self.items.clear();
                self.known.clear();
            }
        }
    }

    fn is_complete(&self) -> bool {
        self.page as usize * PAGE_SIZE >= self.total as usize
    }
}

impl App {
    /// Asks Steam if the search has changed or the end of the list is near.
    fn search_workshop(&mut self, ui: &mut Ui, near_end: bool) {
        let w = &mut self.workshop;
        if let Some((Trouble::SteamOff, since)) = w.trouble {
            if ui.now - since > RETRY && ui.m.active {
                w.restart();
            } else {
                ui.wake(since + RETRY + 0.01);
            }
        }
        if let Some(due) = w.due {
            if ui.now < due {
                return ui.wake(due);
            }
            w.due = None;
        }
        let search = Search {
            text: self.search.text.trim().to_owned(),
            order: w.order,
            genre: w.genre,
            all_ratings: self.settings.all_ratings,
        };
        let page = if w.asked.as_ref() != Some(&search) {
            w.number += 1;
            w.asked = Some(search.clone());
            w.trouble = None;
            w.stale = true;
            1
        } else if near_end && !w.loading && w.trouble.is_none() && !w.is_complete() {
            w.page + 1
        } else {
            return;
        };
        w.loading = true;
        let number = w.number;
        self.ask_steam(Request::Find {
            number,
            search,
            page,
        });
    }

    pub(super) fn draw_workshop(&mut self, ui: &mut Ui) {
        const TEXT: f32 = 48.0;
        if std::mem::take(&mut self.workshop.fresh) {
            ui.scroll_reset("workshop");
            // The new results arrive one after the other.
            self.since = ui.now - 0.06;
        }
        let grid = Grid::new(ui.w - 2.0 * MARGIN, 176.0, 18.0, 1.0, TEXT);
        let chips = self.genre_rows(ui);
        let first = TOP + 76.0 + chips as f32 * 40.0 + 16.0;
        let have = self.workshop.items.len();
        let replacing = self.workshop.loading && self.workshop.stale;
        let more = self.workshop.loading || (have > 0 && !self.workshop.is_complete());
        let blank = match (have, more) {
            (0, true) => grid.columns * 4,
            // Fill the last row and show another one.
            (n, true) => grid.columns * 2 - n % grid.columns,
            _ => 0,
        };
        let trouble = self.workshop.trouble;
        let count = if trouble.is_some() && have == 0 {
            0
        } else {
            have + blank
        };
        let content = first + grid.height(count) + 20.0;
        let view = R::new(0.0, 0.0, ui.w, ui.h);
        let on = self.sheet.is_none();
        let scroll = ui.scroll("workshop", view, content, on);

        let near_end = have > 0 && ui.scroll_target("workshop") + 2.0 * ui.h > content;
        self.search_workshop(ui, near_end);

        self.workshop_heading(ui, TOP - scroll);

        let dim = ui.spring(id("workshop", 9), if replacing { 0.35 } else { 1.0 }, QUICK);
        let mut picked = None;
        for i in 0..count {
            let (x, y) = grid.cell(i);
            let (w, h) = grid.card;
            let y = y + first - scroll;
            if y > ui.h || y + h < 0.0 {
                continue;
            }
            let row = (i / grid.columns).saturating_sub((scroll / h) as usize);
            let show = self.arrival(ui, 2 + row * 2 + i % grid.columns);
            let area = R::new(x, y + 26.0 * (1.0 - show), w, h);
            if i >= have {
                let old = ui.c.fade(show);
                ui.skeleton(
                    R {
                        h: h - TEXT,
                        ..area
                    },
                    20.0,
                );
                let line = R::new(area.x + 6.0, area.bottom() - TEXT + 13.0, w * 0.6, 11.0);
                ui.skeleton(line, 5.5);
                ui.c.unfade(old);
                continue;
            }
            let old = ui.c.fade(show * dim);
            let item = self.workshop.items[i].clone();
            if self.workshop_card(ui, &item, area, h - TEXT) {
                picked = Some((
                    item,
                    R {
                        h: h - TEXT,
                        ..area
                    },
                ));
            }
            ui.c.unfade(old);
        }
        if let Some((item, origin)) = picked {
            self.sheet = Some(Sheet::new(What::Online(item), origin, &self.monitors));
        }
        if have == 0 {
            if let Some((trouble, _)) = trouble {
                self.workshop_trouble(ui, trouble);
            } else if !self.workshop.loading && self.workshop.asked.is_some() {
                let text = "Try fewer or different words, or another category.";
                let all = [("Show everything", icon::FILM)];
                if self
                    .notice(ui, icon::SEARCH, "Nothing found", text, &all)
                    .is_some()
                {
                    self.search.set("");
                    self.workshop.genre = None;
                }
            }
        }
    }

    fn workshop_trouble(&mut self, ui: &mut Ui, trouble: Trouble) {
        let (title, text) = explain(trouble);
        let again = ("Try again", icon::UPDATE);
        let buttons = match trouble {
            Trouble::Missing => vec![("Install in Steam", icon::DOWNLOAD), again],
            Trouble::SteamOff => vec![("Start Steam", icon::PLAY), again],
            Trouble::NotOwned => vec![("Open the store page", icon::OPEN), again],
            Trouble::Silent => vec![again],
        };
        let Some(i) = self.notice(ui, icon::WARNING, title, text, &buttons) else {
            return;
        };
        if buttons[i] == again {
            return self.workshop.restart();
        }
        match trouble {
            Trouble::Missing => open_link("steam://install/431960"),
            Trouble::SteamOff => open_link("steam://open/main"),
            _ => self.open_store(),
        }
    }

    fn workshop_heading(&mut self, ui: &mut Ui, y: f32) {
        let words = self.search.text.trim().to_owned();
        let w = &self.workshop;
        let below = match (w.trouble.is_some(), w.items.len(), words.is_empty()) {
            (true, 0, _) => "Not available right now".to_owned(),
            (_, 0, _) if w.loading => "Asking Steam…".to_owned(),
            (_, _, true) => format!("{} videos", count_text(u64::from(w.total))),
            _ => format!("{} found for “{words}”", count_text(u64::from(w.total))),
        };
        self.heading(ui, MARGIN, y, "Workshop", &below);

        let show = self.arrival(ui, 1);
        let old = ui.c.fade(show);
        let names = ORDERS.map(|o| o.1);
        let selected = ORDERS.iter().position(|o| o.0 == self.workshop.order);
        let middle = y + 30.0 + 16.0 * (1.0 - show);
        if let Some(i) = ui.choice_box("order", ui.w - MARGIN, middle, &names, selected) {
            self.workshop.order = ORDERS[i].0;
        }
        self.genre_chips(ui, y + 78.0 + 16.0 * (1.0 - show));
        ui.c.unfade(old);
    }

    /// Places the categories in rows; `None` stands for all of them.
    fn genre_places(&self, ui: &Ui) -> Vec<(Option<&'static str>, f32, usize, f32)> {
        const GAP: f32 = 8.0;
        let (mut x, mut row) = (MARGIN, 0);
        let all = std::iter::once(None).chain(GENRES.iter().map(|&g| Some(g)));
        let mut places = Vec::new();
        for genre in all {
            let w = ui.c.measure(genre.unwrap_or("All"), CHIP).0 + 28.0;
            if x + w > ui.w - MARGIN {
                (x, row) = (MARGIN, row + 1);
            }
            places.push((genre, x, row, w));
            x += w + GAP;
        }
        places
    }

    fn genre_rows(&self, ui: &Ui) -> usize {
        self.genre_places(ui).last().map_or(0, |p| p.2 + 1)
    }

    fn genre_chips(&mut self, ui: &mut Ui, y: f32) {
        for (i, (genre, x, row, w)) in self.genre_places(ui).into_iter().enumerate() {
            let this = id("genre", i as u64);
            let area = R::new(x, y + row as f32 * 40.0, w, 32.0);
            ui.hit(this, area, Kind::Button);
            let chosen = self.workshop.genre == genre;
            let on = ui.spring(id("genre on", i as u64), f32::from(chosen), QUICK);
            let (hover, press) = (ui.hover(this), ui.press(this));
            let old = ui.c.zoom(area.center(), 1.0 - 0.05 * press);
            let back = ui.t.card.mix(ui.t.raised, 0.5 + 0.5 * hover);
            ui.c.round(area, 16.0, back.mix(ui.t.strong, on));
            ui.c.outline(area, 16.0, 1.0, ui.t.line.alpha(1.0 - on));
            let front = ui.t.dim.mix(ui.t.text, hover).mix(ui.t.on_strong, on);
            let name = genre.unwrap_or("All");
            ui.c.text(name, CHIP, area, Align::Center, front);
            ui.focus_ring(this, area, 16.0);
            ui.c.set_transform(old);
            if ui.clicked(this) {
                self.workshop.genre = if chosen { None } else { genre };
            }
        }
    }

    /// Returns true if it was opened.
    fn workshop_card(&mut self, ui: &mut Ui, item: &Item, area: R, tall: f32) -> bool {
        const RADIUS: f32 = 20.0;
        let below = format!(
            "{} · {}",
            size_text(item.bytes),
            count_text(item.subscribers)
        );
        let picture = R { h: tall, ..area };
        if let Some(sheet) = &mut self.sheet
            && matches!(&sheet.what, What::Online(open) if open.id == item.id)
        {
            sheet.origin = picture;
            self.card_text(ui, area, tall, &item.title, &below);
            return false;
        }
        let this = id("item", item.id);
        ui.hit(this, area, Kind::Button);
        let get = id("item get", item.id);
        let inside = [this, get].iter().any(|&i| ui.is_hot(i) || ui.focused(i));
        let hover = ui.spring(id("item hover", item.id), f32::from(inside), SMOOTH);
        let press = ui.press(this);
        let old =
            ui.c.zoom(picture.center(), 1.0 + 0.02 * hover - 0.03 * press);
        let moving = Preview::Gif(item.preview.clone());
        if inside {
            self.wanted = Some(moving.clone());
        }
        let source = Source::Web(item.preview.clone());
        self.art(
            ui,
            &source,
            Some(&moving),
            picture,
            RADIUS,
            1.0 + 0.04 * hover,
        );
        ui.c.outline(picture, RADIUS, 1.0, ui.t.text.alpha(0.22 * hover));

        let at = (picture.right() - 28.0, picture.bottom() - 28.0);
        let done = self.downloads.get(&item.id).copied();
        let installed = self.installed(item.id).cloned();
        let theme = std::mem::replace(&mut ui.t, &super::theme::AMOLED);
        let place = R::around(at, 38.0, 38.0);
        if done.is_some() {
            ui.c.dot(at, 19.0, Color::hex(0).alpha(0.85));
            let white = Color::hex(0xff_ffff);
            ui.progress_ring(id("item ring", item.id), at, 11.0, 2.5, done, white);
        } else if let Some(wallpaper) = installed {
            let shown = !self.shown_on(&wallpaper.key()).is_empty();
            let glyph = if shown || hover < 0.5 {
                icon::CHECK
            } else {
                icon::PLAY
            };
            let look = if hover < 0.5 {
                Look::Soft
            } else {
                Look::Strong
            };
            if ui.icon_button(get, at, 38.0, glyph, look) && !shown {
                let all: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
                self.set_wallpaper(&wallpaper, &all);
            }
            let tip = if shown {
                "On your desktop"
            } else {
                "Set wallpaper"
            };
            ui.tip(get, place, tip);
        } else {
            let fade = ui.c.fade(hover);
            if ui.icon_button(get, at, 38.0, icon::DOWNLOAD, Look::Strong) {
                self.get(item.id);
            }
            ui.tip(get, place, "Get this wallpaper");
            ui.c.unfade(fade);
        }
        ui.t = theme;
        ui.focus_ring(this, picture, RADIUS);
        ui.c.set_transform(old);
        self.card_text(ui, area, tall, &item.title, &below);
        ui.clicked(this) && self.page == Page::Workshop
    }
}

const CHIP: Font = Font(13.0, SEMIBOLD);

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u64) -> Item {
        Item {
            id,
            title: String::new(),
            description: String::new(),
            preview: String::new(),
            bytes: 0,
            subscribers: 0,
            score: 0.0,
            resolution: None,
            genre: None,
        }
    }

    #[test]
    fn late_and_repeated_results_do_not_mix() {
        let mut w = Workshop {
            number: 2,
            loading: true,
            ..Workshop::default()
        };
        w.found(1, 1, 500, vec![item(9)]);
        assert!(w.items.is_empty() && w.loading);
        w.found(2, 1, 70, vec![item(1), item(2)]);
        w.found(2, 2, 70, vec![item(2), item(3)]);
        let ids: Vec<_> = w.items.iter().map(|i| i.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert!(w.is_complete());
        w.found(2, 1, 70, vec![item(4)]);
        assert_eq!(w.items.len(), 1);
        assert!(!w.is_complete());
    }
}
