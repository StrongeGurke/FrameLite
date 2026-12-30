//! Live wallpapers from the web, see `online`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::thread;

use super::draw::{Align, Color, Font, R, SEMIBOLD};
use super::island::{Toast, Undo};
use super::motion::SMOOTH;
use super::pictures::Source;
use super::shell::{Kind, Ui, id_of};
use super::widgets::{Look, icon, size_text};
use super::{App, Event, Grid, MARGIN, TOP};
use crate::library::{self, Wallpaper};
use crate::online::{self, SITES, Site, Video};
use crate::ytdlp;

/// After the last letter, so not every letter causes a search. YouTube takes a few seconds.
const DEBOUNCE: f64 = 0.7;

#[derive(Default)]
pub struct Discover {
    site: Site,
    videos: Vec<Video>,
    known: HashSet<String>,
    /// The number of the current search, and what it was for.
    number: u64,
    asked: Option<(Site, String)>,
    page: u32,
    loading: bool,
    more: bool,
    trouble: Option<String>,
    due: Option<f64>,
    fresh: bool,
    /// By site and key, 0 to 1.
    pub downloads: HashMap<String, f32>,
    /// yt-dlp and Deno are being downloaded.
    installing: bool,
}

fn key(video: &Video) -> String {
    format!("{:?} {}", video.site, video.key)
}

impl Discover {
    pub fn typed(&mut self, now: f64) {
        self.due = Some(now + DEBOUNCE);
    }

    pub fn restart(&mut self) {
        self.asked = None;
        self.trouble = None;
    }

    pub fn hint(&self) -> &'static str {
        match self.site {
            Site::MotionBgs => "Search MotionBGs",
            Site::Nasa => "Search NASA videos",
            Site::YouTube => "Search YouTube or paste a link",
        }
    }

    pub fn found(&mut self, number: u64, page: u32, result: Result<online::Found, String>) {
        if number != self.number {
            return;
        }
        self.loading = false;
        match result {
            Ok(found) => {
                if page == 1 {
                    self.videos.clear();
                    self.known.clear();
                    self.fresh = true;
                }
                (self.page, self.more, self.trouble) = (page, found.more, None);
                for video in found.videos {
                    if self.known.insert(video.key.clone()) {
                        self.videos.push(video);
                    }
                }
            }
            Err(e) => self.trouble = Some(e),
        }
    }

    pub fn progress(&mut self, video: &Video, done: f32) {
        if let Some(known) = self.downloads.get_mut(&key(video)) {
            *known = done;
        }
    }
}

impl App {
    fn search_web(&mut self, ui: &mut Ui, near_end: bool) {
        let d = &mut self.discover;
        if let Some(due) = d.due {
            if ui.now < due {
                return ui.wake(due);
            }
            d.due = None;
        }
        let search = (d.site, self.search.text.trim().to_owned());
        let page = if d.asked.as_ref() != Some(&search) {
            d.number += 1;
            d.asked = Some(search.clone());
            d.videos.clear();
            d.known.clear();
            (d.trouble, d.more) = (None, false);
            1
        } else if near_end && d.more && !d.loading && d.trouble.is_none() {
            d.page + 1
        } else {
            return;
        };
        d.loading = true;
        let (number, teller) = (d.number, self.teller.clone());
        thread::spawn(move || {
            let (site, words) = search;
            let found = online::search(site, &words, page);
            teller.tell(Event::Found(number, page, found));
        });
    }

    fn fetch(&mut self, video: &Video) {
        let slot = key(video);
        if self.discover.downloads.contains_key(&slot) {
            return;
        }
        self.discover.downloads.insert(slot, 0.0);
        let height = self.monitors.iter().map(|m| m.bounds.h).max();
        let height = height.map_or(1080, |h| h.max(720) as u32);
        let (video, teller) = (video.clone(), self.teller.clone());
        thread::spawn(move || {
            let result = online::download(&video, height, |done| {
                teller.tell(Event::Progress(video.clone(), done));
            });
            teller.tell(Event::Downloaded(video, result));
        });
    }

    pub(super) fn downloaded(&mut self, video: Video, result: Result<PathBuf, String>) {
        self.discover.downloads.remove(&key(&video));
        let new = result.and_then(|path| {
            library::resolve(&path).ok_or_else(|| "The file is not a video.".to_owned())
        });
        match new {
            Ok(new) => {
                self.library.wallpapers.retain(|w| w.key() != new.key());
                self.library.wallpapers.insert(0, new.clone());
                self.island.toast(Toast {
                    picture: Some(Source::Video(new.video.clone())),
                    above: "Download finished".into(),
                    title: new.title.clone(),
                    below: size_text(new.bytes),
                    action: Some(("Set wallpaper", Undo::Play(new))),
                    ..Toast::default()
                });
            }
            Err(e) => self.failed(&video.title, &e),
        }
    }

    pub(super) fn tools_ready(&mut self, result: Result<(), String>) {
        self.discover.installing = false;
        match result {
            Ok(()) => self.discover.restart(),
            Err(e) => self.failed("YouTube could not be set up", &e),
        }
    }

    fn set_up_youtube(&mut self) {
        self.discover.installing = true;
        let teller = self.teller.clone();
        thread::spawn(move || teller.tell(Event::Tools(ytdlp::setup())));
    }

    fn saved(&self, video: &Video) -> Option<Wallpaper> {
        let files = self.library.wallpapers.iter();
        let files = files.filter(|w| w.workshop.is_none() && library::is_download(&w.video));
        let found = online::downloaded(video, files.map(|w| w.video.as_path()))?;
        let mut all = self.library.wallpapers.iter();
        all.find(|w| w.video == found).cloned()
    }

    pub(super) fn draw_discover(&mut self, ui: &mut Ui) {
        const TEXT: f32 = 48.0;
        if std::mem::take(&mut self.discover.fresh) {
            ui.scroll_reset("discover");
            self.since = ui.now - 0.06;
        }
        let setup = self.discover.site == Site::YouTube && !ytdlp::ready();
        let grid = Grid::new(ui.w - 2.0 * MARGIN, 250.0, 20.0, 9.0 / 16.0, TEXT);
        let first = TOP + 88.0;
        let have = if setup { 0 } else { self.discover.videos.len() };
        let blank = match (setup, self.discover.loading) {
            (false, true) if have == 0 => grid.columns * 3,
            (false, true) => grid.columns,
            _ => 0,
        };
        let content = first + grid.height(have + blank) + 20.0;
        let view = R::new(0.0, 0.0, ui.w, ui.h);
        let scroll = ui.scroll("discover", view, content, self.sheet.is_none());

        if !setup {
            let near_end = have > 0 && ui.scroll_target("discover") + 2.0 * ui.h > content;
            self.search_web(ui, near_end);
        }
        self.discover_heading(ui, TOP - scroll);

        for i in 0..have + blank {
            let (x, y) = grid.cell(i);
            let (w, h) = grid.card;
            let y = y + first - scroll;
            if y > ui.h || y + h < 0.0 {
                continue;
            }
            let row = (i / grid.columns).saturating_sub((scroll / h) as usize);
            let show = self.arrival(ui, 2 + row * 2 + i % grid.columns);
            let area = R::new(x, y + 26.0 * (1.0 - show), w, h);
            let old = ui.c.fade(show);
            if i < self.discover.videos.len() && i < have {
                let video = self.discover.videos[i].clone();
                self.web_card(ui, &video, area, h - TEXT);
            } else {
                let picture = R {
                    h: h - TEXT,
                    ..area
                };
                ui.skeleton(picture, 20.0);
            }
            ui.c.unfade(old);
        }

        if setup {
            self.youtube_setup(ui);
        } else if have == 0 && !self.discover.loading {
            if let Some(trouble) = self.discover.trouble.clone() {
                let again = [("Try again", icon::UPDATE)];
                let title = "Not available right now";
                if self
                    .notice(ui, icon::WARNING, title, &trouble, &again)
                    .is_some()
                {
                    self.discover.restart();
                }
            } else if self.discover.asked.is_some() {
                let text = "Try fewer or different words.";
                let all = [("Show everything", icon::FILM)];
                if self
                    .notice(ui, icon::SEARCH, "Nothing found", text, &all)
                    .is_some()
                {
                    self.search.set("");
                }
            }
        }
    }

    fn youtube_setup(&mut self, ui: &mut Ui) {
        let (title, button) = if self.discover.installing {
            ("Setting up YouTube…", "Downloading…")
        } else {
            ("YouTube needs two more programs", "Set up")
        };
        let text = "yt-dlp and Deno, about 60 MB from their releases on GitHub.";
        let buttons = [(button, icon::DOWNLOAD)];
        if self
            .notice(ui, icon::DOWNLOAD, title, text, &buttons)
            .is_some()
            && !self.discover.installing
        {
            self.set_up_youtube();
        }
    }

    fn discover_heading(&mut self, ui: &mut Ui, y: f32) {
        let d = &self.discover;
        let below = if d.loading && d.videos.is_empty() {
            "Searching…".to_owned()
        } else if d.trouble.is_some() && !d.videos.is_empty() {
            "No more results right now".to_owned()
        } else {
            match d.site {
                Site::MotionBgs => "Live wallpapers from motionbgs.com",
                Site::Nasa => "Videos from images.nasa.gov",
                Site::YouTube => "Videos from YouTube; search or paste a link",
            }
            .to_owned()
        };
        self.heading(ui, MARGIN, y, "Discover", &below);

        let show = self.arrival(ui, 1);
        let old = ui.c.fade(show);
        let names = SITES.map(|s| s.1);
        let selected = SITES.iter().position(|s| s.0 == self.discover.site);
        let middle = y + 30.0 + 16.0 * (1.0 - show);
        if let Some(i) = ui.choice_box("site", ui.w - MARGIN, middle, &names, selected) {
            self.discover.site = SITES[i].0;
            self.discover.due = None;
        }
        ui.c.unfade(old);
    }

    fn web_card(&mut self, ui: &mut Ui, video: &Video, area: R, tall: f32) {
        const RADIUS: f32 = 20.0;
        let slot = key(video);
        let picture = R { h: tall, ..area };
        let this = id_of("web", &slot);
        let get = id_of("web get", &slot);
        ui.hit(this, area, Kind::Button);
        let inside = [this, get].iter().any(|&i| ui.is_hot(i) || ui.focused(i));
        let hover = ui.spring(id_of("web hover", &slot), f32::from(inside), SMOOTH);
        let press = ui.press(this);
        let old =
            ui.c.zoom(picture.center(), 1.0 + 0.015 * hover - 0.025 * press);
        if video.picture.is_empty() {
            ui.c.round(picture, RADIUS, ui.t.card);
            ui.c.icon(icon::FILM, 28.0, picture.center(), ui.t.faint);
        } else {
            let source = Source::Web(video.picture.clone());
            self.art(ui, &source, None, picture, RADIUS, 1.0 + 0.04 * hover);
        }
        ui.c.outline(picture, RADIUS, 1.0, ui.t.text.alpha(0.22 * hover));

        let at = (picture.right() - 30.0, picture.bottom() - 30.0);
        let place = R::around(at, 40.0, 40.0);
        let done = self.discover.downloads.get(&slot).copied();
        let saved = self.saved(video);
        // Buttons on a picture are black or white in every theme.
        let theme = std::mem::replace(&mut ui.t, &super::theme::AMOLED);
        let mut wanted = false;
        if let Some(done) = done {
            ui.c.dot(at, 19.0, Color::hex(0).alpha(0.85));
            let white = Color::hex(0xff_ffff);
            let known = (done > 0.0).then_some(done);
            ui.progress_ring(id_of("web ring", &slot), at, 11.0, 2.5, known, white);
        } else if let Some(wallpaper) = &saved {
            let shown = !self.shown_on(&wallpaper.key()).is_empty();
            let (glyph, look, tip) = if shown {
                (icon::CHECK, Look::Soft, "On your desktop")
            } else {
                (icon::PLAY, Look::Strong, "Set wallpaper")
            };
            if ui.icon_button(get, at, 40.0, glyph, look) && !shown {
                let all: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
                self.set_wallpaper(wallpaper, &all);
            }
            ui.tip(get, place, tip);
        } else {
            let fade = ui.c.fade(hover);
            wanted = ui.icon_button(get, at, 40.0, icon::DOWNLOAD, Look::Strong);
            ui.tip(get, place, "Download");
            ui.c.unfade(fade);
        }
        ui.t = theme;
        ui.focus_ring(this, picture, RADIUS);
        ui.c.set_transform(old);
        self.card_text(ui, area, tall, &video.title, &video.info);
        // A click on the card itself downloads too.
        if wanted || (done.is_none() && saved.is_none() && ui.clicked(this)) {
            self.fetch(video);
        }
        let line = R::new(picture.x + 12.0, picture.y + 12.0, 80.0, 24.0);
        if saved.is_some() {
            ui.c.round(line, 12.0, Color::hex(0).alpha(0.82));
            let white = Color::hex(0xff_ffff);
            ui.c.text("Saved", Font(12.0, SEMIBOLD), line, Align::Center, white);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(key: &str) -> Video {
        Video {
            site: Site::Nasa,
            key: key.into(),
            title: String::new(),
            picture: String::new(),
            info: String::new(),
        }
    }

    #[test]
    fn late_and_repeated_results_do_not_mix() {
        let found = |keys: &[&str], more| {
            Ok(online::Found {
                videos: keys.iter().map(|k| video(k)).collect(),
                more,
            })
        };
        let mut d = Discover {
            number: 2,
            loading: true,
            ..Discover::default()
        };
        d.found(1, 1, found(&["old"], true));
        assert!(d.videos.is_empty() && d.loading);
        d.found(2, 1, found(&["a", "b"], true));
        d.found(2, 2, found(&["b", "c"], false));
        let keys: Vec<_> = d.videos.iter().map(|v| v.key.as_str()).collect();
        assert_eq!(keys, ["a", "b", "c"]);
        assert!(!d.more && !d.loading);
        d.found(2, 3, Err("x".into()));
        assert_eq!(d.videos.len(), 3);
        assert_eq!(d.trouble.as_deref(), Some("x"));
    }
}
