//! Everything about one wallpaper. The sheet grows out of its card and shrinks back into it.

use super::draw::{Align, BOLD, Color, Font, R, REGULAR, SEMIBOLD};
use super::motion::{Feel, LIVELY, QUICK, SMOOTH};
use super::pictures::Source;
use super::shell::{Kind, Ui, id};
use super::widgets::{Look, count_text, icon, size_text};
use super::{App, Preview, open_link, show_in_folder};
use crate::desktop::Monitor;
use crate::library::Wallpaper;
use crate::steam::Item;

#[derive(Clone, PartialEq)]
pub enum What {
    Local(Wallpaper),
    Online(Item),
}

pub struct Sheet {
    pub what: What,
    /// The picture of the card it came from.
    pub origin: R,
    pub open: bool,
    /// Asks whether it should really be deleted.
    confirm: bool,
    /// The monitors it will be shown on.
    monitors: Vec<String>,
    new: bool,
}

impl Sheet {
    pub fn new(what: What, origin: R, monitors: &[Monitor]) -> Self {
        Self {
            what,
            origin,
            open: true,
            confirm: false,
            monitors: monitors.iter().map(|m| m.id.clone()).collect(),
            new: true,
        }
    }
}

const PAD: f32 = 20.0;
const OPENING: Feel = Feel {
    time: 0.42,
    damping: 0.86,
};

impl App {
    pub(super) fn draw_sheet(&mut self, ui: &mut Ui) {
        // Taken out while drawing, so everything else stays usable.
        let Some(mut sheet) = self.sheet.take() else {
            return;
        };
        let grow = id("sheet", 0);
        if std::mem::take(&mut sheet.new) {
            ui.jump(grow, 0.0);
            // Otherwise Enter would open the card behind it again.
            ui.m.focus = 0;
        }
        let feel = if sheet.open { OPENING } else { SMOOTH };
        let p = ui.spring(grow, f32::from(sheet.open), feel);
        if !sheet.open && p < 0.004 {
            return;
        }
        let around = id("sheet", 1);
        let all = R::new(0.0, 0.0, ui.w, ui.h);
        ui.passive = !sheet.open;
        ui.hit(around, all, Kind::Wall);
        if ui.clicked(around) {
            sheet.open = false;
        }
        let shade = Color::hex(0).alpha(0.74 * p.clamp(0.0, 1.0));
        ui.c.fill(all, shade);

        let online = matches!(sheet.what, What::Online(_));
        let height = 412.0;
        let picture_w = if online { height - 2.0 * PAD } else { 500.0 };
        let width = (picture_w + 3.0 * PAD + 340.0).min(ui.w - 60.0);
        let picture_w = picture_w.min(width - 3.0 * PAD - 320.0);
        let top = ((ui.h - height) / 2.0 + 24.0).max(84.0);
        let panel = R::new((ui.w - width) / 2.0, top, width, height);
        let hero = R::new(panel.x + PAD, panel.y + PAD, picture_w, height - 2.0 * PAD);
        // Behind the picture first, then around it.
        let now = sheet.origin.mix(panel, p);
        let picture = sheet.origin.mix(hero, p);
        let radius = 20.0 + 16.0 * p;
        let seen = (p * 3.0).clamp(0.0, 1.0);
        let old = ui.c.fade(seen);
        ui.c.shadow(now, radius, 40.0, 0.6);
        ui.c.round(now, radius, ui.t.card);
        ui.c.outline(now, radius, 1.0, ui.t.line);
        ui.c.unfade(old);
        ui.hit(id("sheet", 2), panel, Kind::Wall);

        let (source, moving) = match &sheet.what {
            What::Local(w) => (
                Source::Video(w.video.clone()),
                Preview::Video(w.video.clone()),
            ),
            What::Online(item) => (
                Source::Web(item.preview.clone()),
                Preview::Gif(item.preview.clone()),
            ),
        };
        if sheet.open {
            self.wanted = Some(moving.clone());
        }
        self.art(ui, &source, Some(&moving), picture, 20.0, 1.0);

        let show = ((p - 0.55) / 0.45).clamp(0.0, 1.0);
        if show > 0.0 {
            let old = ui.c.fade(show);
            let x = hero.right() + PAD + 4.0;
            let column = R::new(
                x + 18.0 * (1.0 - show),
                hero.y,
                panel.right() - PAD - x,
                hero.h,
            );
            // While it grows, nothing may stick out of it.
            let clip = (p < 0.99).then(|| ui.clip(now));
            self.sheet_contents(ui, &mut sheet, column);
            if let Some(clip) = clip {
                ui.unclip(clip);
            }
            ui.c.unfade(old);
        }
        ui.passive = false;
        // Actions may have opened another one in the meantime.
        if self.sheet.is_none() {
            self.sheet = Some(sheet);
        }
    }

    fn sheet_contents(&mut self, ui: &mut Ui, sheet: &mut Sheet, area: R) {
        let wallpaper = match &sheet.what {
            What::Local(w) => Some(w.clone()),
            What::Online(item) => self.installed(item.id).cloned(),
        };
        let title = match &sheet.what {
            What::Local(w) => w.title.clone(),
            What::Online(item) => item.title.clone(),
        };
        let start = Align::Start;
        let close = (area.right() - 17.0, area.y + 17.0);
        if ui.icon_button(id("sheet", 3), close, 34.0, icon::CLOSE, Look::Soft) {
            sheet.open = false;
        }

        let head = R::new(area.x, area.y, area.w - 46.0, 70.0);
        let h =
            ui.c.paragraph(&title, Font(22.0, BOLD), head, 2, ui.t.text)
                .min(64.0);
        let mut y = area.y + h.max(30.0) + 8.0;

        let mut facts = Vec::new();
        match &sheet.what {
            What::Local(w) => {
                facts.push(size_text(w.bytes));
                let from = if w.workshop.is_some() {
                    "Steam Workshop"
                } else if crate::library::is_download(&w.video) {
                    "Downloaded"
                } else {
                    "Your own video"
                };
                facts.push(from.to_owned());
            }
            What::Online(item) => {
                facts.push(size_text(item.bytes));
                facts.extend(item.resolution.clone().map(|r| r.replace(" x ", " × ")));
                facts.extend(item.genre.clone());
            }
        }
        let line = R::new(area.x, y, area.w, 20.0);
        let font = Font(13.0, SEMIBOLD);
        ui.c.text(&facts.join("  ·  "), font, line, start, ui.t.dim);
        y += 26.0;

        // From the bottom up: actions, monitors, and the rest is for the description.
        let mut bottom = area.bottom();
        self.sheet_actions(
            ui,
            sheet,
            wallpaper.as_ref(),
            R::new(area.x, bottom - 100.0, area.w, 100.0),
        );
        bottom -= 116.0;
        if self.monitors.len() > 1 && wallpaper.is_some() {
            self.sheet_monitors(ui, sheet, R::new(area.x, bottom - 92.0, area.w, 92.0));
            bottom -= 104.0;
        }

        if let What::Online(item) = &sheet.what {
            let line = R::new(area.x, y, area.w, 20.0);
            let middle = line.center().1;
            ui.c.icon(icon::PEOPLE, 13.0, (line.x + 7.0, middle), ui.t.faint);
            let text = count_text(item.subscribers);
            let part = line.moved(20.0, 0.0);
            ui.c.text(&text, font, part, start, ui.t.dim);
            let x = 20.0 + ui.c.measure(&text, font).0 + 18.0;
            ui.c.icon(icon::LIKE, 13.0, (line.x + x + 7.0, middle), ui.t.faint);
            let text = format!("{:.0} %", item.score * 100.0);
            ui.c.text(&text, font, line.moved(x + 20.0, 0.0), start, ui.t.dim);
            y += 28.0;
        }
        let text = match (&sheet.what, &wallpaper) {
            (What::Online(item), _) => item.description.clone(),
            (What::Local(w), _) if w.workshop.is_none() => {
                w.video.to_string_lossy().replace('/', "\\")
            }
            _ => String::new(),
        };
        let lines = ((bottom - y) / 18.0) as u32;
        if lines >= 1 && !text.is_empty() {
            let room = R::new(area.x, y, area.w, bottom - y);
            ui.c.paragraph(&text, Font(13.0, REGULAR), room, lines, ui.t.faint);
        }
    }

    /// The monitors as they stand on the desk. Those that are lit get the wallpaper.
    fn sheet_monitors(&mut self, ui: &mut Ui, sheet: &mut Sheet, area: R) {
        let bounds = crate::desktop::bounding(&self.monitors);
        let text = if sheet.monitors.len() == self.monitors.len() {
            "All displays"
        } else {
            "Chosen displays"
        };
        let line = R::new(area.x, area.y, area.w, 18.0);
        let font = Font(12.0, SEMIBOLD);
        ui.c.text(text, font, line, Align::Start, ui.t.faint);
        let room = R::new(area.x, area.y + 24.0, area.w, area.h - 24.0);
        let scale = (room.w / bounds.w as f32).min(room.h / bounds.h as f32);
        let key = |path: &std::path::Path| crate::library::normalized(path);
        let this_video = match &sheet.what {
            What::Local(w) => Some(w.key()),
            What::Online(item) => self.installed(item.id).map(Wallpaper::key),
        };
        for (i, monitor) in self.monitors.iter().enumerate() {
            let b = monitor.bounds;
            let screen = R::new(
                room.x + (b.x - bounds.x) as f32 * scale,
                room.y + (b.y - bounds.y) as f32 * scale,
                b.w as f32 * scale,
                b.h as f32 * scale,
            )
            .inset(2.0);
            let this = id("monitor", i as u64);
            ui.hit(this, screen, Kind::Button);
            let chosen = sheet.monitors.contains(&monitor.id);
            let on = ui.spring(id("monitor on", i as u64), f32::from(chosen), QUICK);
            let (hover, press) = (ui.hover(this), ui.press(this));
            let old = ui.c.zoom(screen.center(), 1.0 - 0.05 * press);
            let back = ui.t.raised.mix(ui.t.text, 0.08 * hover);
            ui.c.round(screen, 9.0, back.mix(ui.t.strong, on));
            ui.c.outline(screen, 9.0, 1.0, ui.t.line);
            let front = ui.t.dim.mix(ui.t.on_strong, on);
            let shown = self.selection.for_monitor(&monitor.id).map(key);
            if shown.is_some() && shown == this_video {
                ui.c.icon(icon::CHECK, 13.0, screen.center(), front);
            } else {
                let number = (i + 1).to_string();
                ui.c.text(&number, Font(13.0, BOLD), screen, Align::Center, front);
            }
            ui.focus_ring(this, screen, 9.0);
            ui.c.set_transform(old);
            if ui.clicked(this) {
                if !chosen {
                    sheet.monitors.push(monitor.id.clone());
                } else if sheet.monitors.len() > 1 {
                    sheet.monitors.retain(|m| *m != monitor.id);
                }
            }
        }
    }

    fn sheet_actions(
        &mut self,
        ui: &mut Ui,
        sheet: &mut Sheet,
        wallpaper: Option<&Wallpaper>,
        area: R,
    ) {
        let main = R::new(area.x, area.y, area.w, 46.0);
        let asking = ui.spring(id("sheet", 5), f32::from(sheet.confirm), LIVELY);
        if sheet.confirm {
            let old = ui.c.fade(asking);
            let text = if wallpaper.is_some_and(|w| w.workshop.is_some()) {
                "Unsubscribe and delete the files?"
            } else if wallpaper.is_some_and(|w| crate::library::is_download(&w.video)) {
                "Move the download to the recycle bin?"
            } else {
                "Remove it from the library? The file stays."
            };
            let line = R::new(area.x, area.y, area.w, 46.0);
            let font = Font(14.0, SEMIBOLD);
            ui.c.text(text, font, line, Align::Start, ui.t.text);
            let half = (area.w - 10.0) / 2.0;
            let y = area.bottom() - 42.0;
            let yes = R::new(area.x, y, half, 42.0);
            let word = if wallpaper.is_some_and(|w| w.workshop.is_some()) {
                "Delete"
            } else {
                "Remove"
            };
            let delete = Some(icon::DELETE);
            if ui.button(id("sheet", 6), yes, word, delete, Look::Danger) {
                sheet.open = false;
                sheet.confirm = false;
                if let Some(w) = wallpaper {
                    self.remove(w);
                }
            }
            let no = R::new(area.x + half + 10.0, y, half, 42.0);
            if ui.button(id("sheet", 7), no, "Keep", None, Look::Soft) {
                sheet.confirm = false;
            }
            ui.c.unfade(old);
            return;
        }

        let main_id = id("sheet", 8);
        if let Some(w) = wallpaper {
            let shown = self.shown_on(&w.key());
            let complete = sheet.monitors.iter().all(|m| shown.contains(m));
            if complete && !shown.is_empty() {
                ui.button(
                    main_id,
                    main,
                    "On your desktop",
                    Some(icon::CHECK),
                    Look::Soft,
                );
            } else if ui.button(
                main_id,
                main,
                "Set wallpaper",
                Some(icon::PLAY),
                Look::Strong,
            ) {
                self.set_wallpaper(w, &sheet.monitors.clone());
                sheet.open = false;
            }
        } else if let What::Online(item) = &sheet.what {
            if let Some(&done) = self.downloads.get(&item.id) {
                let shown = ui.spring_from(id("sheet", 9), 0.0, done, SMOOTH);
                let radius = main.h / 2.0;
                ui.c.round(main, radius, ui.t.raised);
                let part = R {
                    w: main.h + (main.w - main.h) * shown.clamp(0.0, 1.0),
                    ..main
                };
                ui.c.round(part, radius, ui.t.strong.alpha(0.26));
                let text = if done > 0.0 {
                    format!("Downloading… {:.0} %", done * 100.0)
                } else {
                    "Waiting for Steam…".to_owned()
                };
                let font = Font(14.0, SEMIBOLD);
                ui.c.text(&text, font, main, Align::Center, ui.t.text);
            } else {
                let text = format!("Get · {}", size_text(item.bytes));
                let load = Some(icon::DOWNLOAD);
                if ui.button(main_id, main, &text, load, Look::Strong) {
                    self.get(item.id);
                }
            }
        }

        let y = area.bottom() - 21.0;
        let mut x = area.x + 21.0;
        let mut round = |ui: &mut Ui, n: u64, glyph: char, tip: &str| {
            let this = id("sheet action", n);
            let at = (x, y);
            x += 52.0;
            let clicked = ui.icon_button(this, at, 42.0, glyph, Look::Soft);
            ui.tip(this, R::around(at, 42.0, 42.0), tip);
            clicked
        };
        if let Some(w) = wallpaper {
            let key = w.key();
            let favorite = self.settings.favorites.contains(&key);
            let (glyph, tip) = if favorite {
                (icon::HEART_FULL, "Remove from favorites")
            } else {
                (icon::HEART, "Add to favorites")
            };
            if round(ui, 0, glyph, tip) {
                self.toggle_favorite(&key);
            }
            if round(ui, 1, icon::FOLDER, "Show in folder") {
                show_in_folder(&w.video);
            }
        }
        let number = match &sheet.what {
            What::Local(w) => w.workshop,
            What::Online(item) => Some(item.id),
        };
        if let Some(number) = number
            && round(ui, 2, icon::OPEN, "Open in Steam")
        {
            open_link(&format!("steam://url/CommunityFilePage/{number}"));
        }
        if let Some(w) = wallpaper {
            let tip = if w.workshop.is_some() {
                "Delete"
            } else {
                "Remove from library"
            };
            if round(ui, 3, icon::DELETE, tip) {
                sheet.confirm = true;
            }
        }
    }
}
