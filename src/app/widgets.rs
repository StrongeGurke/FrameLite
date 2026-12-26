//! Buttons, switches and other controls. They all share the look of the island: pills and circles.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use super::draw::{Align, Color, Font, R, REGULAR, SEMIBOLD};
use super::motion::{LIVELY, QUICK, SMOOTH};
use super::shell::{Id, Kind, Ui, id, paste};

/// Characters of the Windows icon font.
pub mod icon {
    pub const SEARCH: char = '\u{e721}';
    pub const CLOSE: char = '\u{e711}';
    pub const PLAY: char = '\u{f5b0}';
    pub const PAUSE: char = '\u{f8ae}';
    pub const NEXT: char = '\u{f8ad}';
    pub const SOUND: char = '\u{e767}';
    pub const MUTE: char = '\u{e74f}';
    pub const HEART: char = '\u{eb51}';
    pub const HEART_FULL: char = '\u{eb52}';
    pub const DELETE: char = '\u{e74d}';
    pub const FOLDER: char = '\u{e838}';
    pub const ADD: char = '\u{e710}';
    pub const DOWNLOAD: char = '\u{e896}';
    pub const CHECK: char = '\u{e73e}';
    pub const OPEN: char = '\u{e8a7}';
    pub const FILM: char = '\u{e8b2}';
    pub const WARNING: char = '\u{e7ba}';
    pub const PEOPLE: char = '\u{e716}';
    pub const LIKE: char = '\u{e8e1}';
    pub const UPDATE: char = '\u{e895}';
    pub const MINIMIZE: char = '\u{e921}';
    pub const MAXIMIZE: char = '\u{e922}';
    pub const RESTORE: char = '\u{e923}';
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    /// White on black: the one thing to do here.
    Strong,
    Soft,
    Danger,
}

const LABEL: Font = Font(14.0, SEMIBOLD);

impl Ui<'_> {
    fn button_colors(&self, look: Look) -> (Color, Color) {
        match look {
            Look::Strong => (self.t.strong, self.t.on_strong),
            Look::Soft => (self.t.raised, self.t.text),
            Look::Danger => (self.t.danger, Color::hex(0xff_ffff)),
        }
    }

    /// How wide a button with this label is.
    pub fn button_width(&self, text: &str, icon: Option<char>) -> f32 {
        let extra = if icon.is_some() { 22.0 } else { 0.0 };
        (self.c.measure(text, LABEL).0 + extra + 36.0).ceil()
    }

    pub fn button(&mut self, id: Id, area: R, text: &str, icon: Option<char>, look: Look) -> bool {
        self.hit(id, area, Kind::Button);
        let (hover, press) = (self.hover(id), self.press(id));
        let (back, front) = self.button_colors(look);
        let old = self
            .c
            .zoom(area.center(), 1.0 + 0.02 * hover - 0.05 * press);
        let radius = area.h / 2.0;
        self.c.round(area, radius, back.mix(front, 0.08 * hover));
        if look == Look::Soft {
            self.c.outline(area, radius, 1.0, self.t.line);
        }
        let (w, _) = self.c.measure(text, LABEL);
        let extra = if icon.is_some() { 22.0 } else { 0.0 };
        let left = area.x + (area.w - w - extra).max(0.0) / 2.0;
        if let Some(icon) = icon {
            self.c
                .icon(icon, 14.0, (left + 7.0, area.center().1), front);
        }
        let label = R::new(left + extra, area.y, area.right() - left - extra, area.h);
        self.c.text(text, LABEL, label, Align::Start, front);
        self.focus_ring(id, area, radius);
        self.c.set_transform(old);
        self.clicked(id)
    }

    /// A circle with a symbol.
    pub fn icon_button(
        &mut self,
        id: Id,
        center: (f32, f32),
        size: f32,
        icon: char,
        look: Look,
    ) -> bool {
        let area = R::around(center, size, size);
        self.hit(id, area, Kind::Button);
        let (hover, press) = (self.hover(id), self.press(id));
        let (back, front) = self.button_colors(look);
        let old = self.c.zoom(center, 1.0 + 0.05 * hover - 0.1 * press);
        self.c
            .round(area, size / 2.0, back.mix(front, 0.12 * hover));
        if look == Look::Soft {
            self.c.outline(area, size / 2.0, 1.0, self.t.line);
        }
        self.c.icon(icon, size * 0.4, center, front);
        self.focus_ring(id, area, size / 2.0);
        self.c.set_transform(old);
        self.clicked(id)
    }

    /// Only the symbol; a circle appears behind it while pointing at it.
    pub fn quiet_button(&mut self, id: Id, center: (f32, f32), size: f32, icon: char) -> bool {
        let area = R::around(center, size, size);
        self.hit(id, area, Kind::Button);
        let (hover, press) = (self.hover(id), self.press(id));
        let old = self.c.zoom(center, 1.0 - 0.1 * press);
        self.c
            .round(area, size / 2.0, self.t.text.alpha(0.12 * hover));
        let front = self.t.dim.mix(self.t.text, hover);
        self.c.icon(icon, size * 0.4, center, front);
        self.focus_ring(id, area, size / 2.0);
        self.c.set_transform(old);
        self.clicked(id)
    }

    /// Returns true when it was switched; `on` is the state before.
    pub fn toggle(&mut self, id: Id, right: f32, middle: f32, on: bool) -> bool {
        let area = R::new(right - 48.0, middle - 14.0, 48.0, 28.0);
        self.hit(id, area, Kind::Button);
        let at = self.spring(id, f32::from(on), LIVELY);
        let look = at.clamp(0.0, 1.0);
        let press = self.press(id);
        let hover = self.hover(id);
        let off = self.t.raised.mix(self.t.text, 0.06 + 0.08 * hover);
        self.c.round(area, 14.0, off.mix(self.t.strong, look));
        let wide = 22.0 + 4.0 * press;
        let x = area.x + 3.0 + at * (48.0 - 6.0 - wide);
        let knob = R::new(x, area.y + 3.0, wide, 22.0);
        self.c
            .round(knob, 11.0, self.t.dim.mix(self.t.on_strong, look));
        self.focus_ring(id, area, 14.0);
        self.clicked(id)
    }

    /// How wide `choices` are next to each other.
    pub fn choice_width(&self, choices: &[&str], font: Font, pad: f32) -> f32 {
        let widths = choices
            .iter()
            .map(|c| self.c.measure(c, font).0 + 2.0 * pad);
        widths.sum::<f32>().ceil()
    }

    /// Words next to each other in one pill, one of them selected. The highlight glides.
    /// `colors`: highlight and the text on it. Returns a new choice.
    pub fn choice(
        &mut self,
        name: &str,
        area: R,
        choices: &[&str],
        selected: Option<usize>,
        font: Font,
        pad: f32,
    ) -> Option<usize> {
        let widths: Vec<f32> = choices
            .iter()
            .map(|c| self.c.measure(c, font).0 + 2.0 * pad)
            .collect();
        let mut starts = vec![area.x];
        for w in &widths {
            starts.push(starts[starts.len() - 1] + w);
        }
        let radius = area.h / 2.0;
        let show = self.spring(id(name, 902), f32::from(selected.is_some()), QUICK);
        let known = selected.unwrap_or(0);
        let left = self.spring(id(name, 900), starts[known] - area.x, SMOOTH);
        let right = self.spring(
            id(name, 901),
            starts[known] + widths[known] - area.x,
            LIVELY,
        );
        let light = R::new(area.x + left, area.y, (right - left).max(area.h), area.h);
        self.c.round(light, radius, self.t.strong.alpha(show));
        let mut picked = None;
        for (i, text) in choices.iter().enumerate() {
            let part = R::new(starts[i], area.y, widths[i], area.h);
            let this = id(name, i as u64);
            self.hit(this, part, Kind::Button);
            let hover = self.hover(this);
            let on = self.spring(
                id(name, 1000 + i as u64),
                f32::from(selected == Some(i)),
                QUICK,
            );
            let front = self.t.dim.mix(self.t.text, hover).mix(self.t.on_strong, on);
            self.c.text(text, font, part, Align::Center, front);
            self.focus_ring(this, part, radius);
            if self.clicked(this) && selected != Some(i) {
                picked = Some(i);
            }
        }
        picked
    }

    /// Like `choice`, but with a pill of its own around it; ends at `right`.
    pub fn choice_box(
        &mut self,
        name: &str,
        right: f32,
        middle: f32,
        choices: &[&str],
        selected: Option<usize>,
    ) -> Option<usize> {
        const FONT: Font = Font(13.0, SEMIBOLD);
        let w = self.choice_width(choices, FONT, 14.0) + 6.0;
        let area = R::new(right - w, middle - 18.0, w, 36.0);
        self.c.round(area, 18.0, self.t.raised);
        self.c.outline(area, 18.0, 1.0, self.t.line);
        self.choice(name, area.inset(3.0), choices, selected, FONT, 14.0)
    }

    /// 0 to 1. Returns a new value while it is being moved.
    pub fn slider(&mut self, id: Id, area: R, value: f32) -> Option<f32> {
        let touch = R::new(area.x - 8.0, area.y, area.w + 16.0, area.h);
        self.hit(id, touch, Kind::Button);
        let dragged = self.m.pressed == id;
        let mut new = None;
        if dragged && let Some((x, _)) = self.m.mouse {
            new = Some(((x - area.x) / area.w).clamp(0.0, 1.0));
        }
        if self.focused(id) {
            // The arrow keys were already used for the focus, so the slider takes these.
            let step =
                f32::from(self.m.typed.contains('+')) - f32::from(self.m.typed.contains('-'));
            if step != 0.0 {
                new = Some((value + step * 0.05).clamp(0.0, 1.0));
            }
        }
        let shown = self.spring(self::id("slider", id), new.unwrap_or(value), QUICK);
        let big = f32::from(dragged || self.is_hot(id) || self.focused(id));
        let big = self.spring(self::id("slider size", id), big, LIVELY);
        let height = 6.0 + 4.0 * big;
        let track = R::new(area.x, area.center().1 - height / 2.0, area.w, height);
        self.c.round(track, height / 2.0, self.t.text.alpha(0.16));
        let full = R {
            w: (track.w * shown.clamp(0.0, 1.0)).max(if shown > 0.001 { height } else { 0.0 }),
            ..track
        };
        self.c.round(full, height / 2.0, self.t.strong);
        // Also shows at 0 that there is something to drag.
        let knob = (area.x + area.w * shown.clamp(0.0, 1.0), area.center().1);
        self.c.dot(knob, 7.0 + 2.0 * big, self.t.strong);
        self.focus_ring(id, track.inset(-4.0), 8.0);
        new.filter(|v| (v - value).abs() > 0.001)
    }

    /// A ring that fills up; `None` turns around.
    pub fn progress_ring(
        &mut self,
        id: Id,
        center: (f32, f32),
        radius: f32,
        width: f32,
        done: Option<f32>,
        with: Color,
    ) {
        self.c
            .arc(center, radius, 0.0, 1.0, width, with.alpha(0.22));
        match done {
            Some(done) => {
                let shown = self.spring_from(id, 0.0, done, SMOOTH);
                self.c
                    .arc(center, radius, 0.0, shown.max(0.02), width, with);
            }
            None => {
                self.ambient();
                self.moving();
                let turn = (self.now * 0.9).fract() as f32;
                let length = 0.28 + 0.12 * (self.now * 2.6).sin() as f32;
                self.c.arc(center, radius, turn, length, width, with);
            }
        }
    }

    /// Three bars that dance while a wallpaper plays.
    pub fn bars(&mut self, id: Id, center: (f32, f32), size: f32, playing: bool, with: Color) {
        let live = self.spring(id, f32::from(playing), SMOOTH);
        if playing {
            self.ambient();
        }
        let width = size * 0.2;
        for i in 0..3 {
            let speed = [5.1, 6.7, 4.3][i];
            let wave = 0.5 + 0.5 * (self.now * speed + i as f64 * 2.1).sin() as f32;
            let height = size * (0.25 + 0.7 * wave * live);
            let x = center.0 + (i as f32 - 1.0) * size * 0.36;
            let bar = R::around((x, center.1), width, height.max(width));
            self.c.round(bar, width / 2.0, with);
        }
    }

    /// A placeholder with a light that wanders across.
    pub fn skeleton(&mut self, area: R, radius: f32) {
        self.c.round(area, radius, self.t.card);
        self.ambient();
        let wave = 0.5 + 0.5 * (self.now * 3.2 - f64::from(area.x + area.y) * 0.004).sin() as f32;
        self.c
            .round(area, radius, self.t.text.alpha(0.02 + 0.04 * wave));
    }

    /// A text field without a frame. Returns true if the text has changed.
    pub fn field(&mut self, id: Id, area: R, text: &mut Field, hint: &str) -> bool {
        const FONT: Font = Font(15.0, REGULAR);
        self.hit(id, area, Kind::Field);
        let focused = self.m.focus == id;
        let mut changed = false;
        if focused {
            changed = text.edit(&mut self.m.keys, &self.m.typed);
        }
        let caret = self.c.caret(&text.text, FONT, text.units(text.at));
        // Long texts scroll along with the cursor.
        let shift = (caret - area.w + 4.0).max(0.0);
        if self.m.pressed == id
            && let Some((x, _)) = self.m.mouse
        {
            let index = self.c.index_at(&text.text, FONT, x - area.x + shift);
            text.at = text.byte_at(index);
            text.all = false;
        }
        let old = self.clip(area);
        if text.text.is_empty() {
            self.c.text(hint, FONT, area, Align::Start, self.t.faint);
        }
        let (w, _) = self.c.measure(&text.text, FONT);
        let line = R::new(area.x - shift, area.y, w + 1.0, area.h);
        if focused && text.all {
            let marked = R::new(line.x - 2.0, area.center().1 - 11.0, w + 4.0, 22.0);
            self.c.round(marked, 5.0, self.t.text.alpha(0.28));
        }
        self.c
            .text(&text.text, FONT, line, Align::Start, self.t.text);
        if focused {
            let x = line.x + caret;
            // Blinks like everywhere in Windows, starting visible after every key.
            if changed || !self.m.keys.is_empty() {
                text.since = self.now;
            }
            let phase = (self.now - text.since) % 1.06;
            if phase < 0.53 {
                let bar = R::new(x, area.center().1 - 9.0, 1.5, 18.0);
                self.c.fill(bar, self.t.text);
            }
            let next = if phase < 0.53 { 0.53 } else { 1.06 };
            self.wake(self.now + next - phase + 0.001);
            self.set_caret((x, area.center().1 - 9.0));
        }
        self.unclip(old);
        changed
    }
}

/// What someone types.
#[derive(Default)]
pub struct Field {
    pub text: String,
    /// Position of the cursor in bytes.
    pub at: usize,
    /// Everything is selected.
    all: bool,
    since: f64,
}

impl Field {
    pub fn set(&mut self, text: &str) {
        self.text = text.to_owned();
        self.at = text.len();
        self.all = false;
    }

    pub fn select_all(&mut self) {
        self.at = self.text.len();
        self.all = !self.text.is_empty();
    }

    /// Windows counts in UTF-16 units.
    fn units(&self, byte: usize) -> usize {
        self.text[..byte].encode_utf16().count()
    }

    fn byte_at(&self, unit: usize) -> usize {
        let mut units = 0;
        for (at, c) in self.text.char_indices() {
            if units >= unit {
                return at;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }

    fn before(&self) -> usize {
        let last = self.text[..self.at].chars().next_back();
        self.at - last.map_or(0, char::len_utf8)
    }

    fn after(&self) -> usize {
        let next = self.text[self.at..].chars().next();
        self.at + next.map_or(0, char::len_utf8)
    }

    fn word_before(&self) -> usize {
        let head = self.text[..self.at].trim_end();
        head.rfind(' ').map_or(0, |i| i + 1)
    }

    fn remove(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
    }

    fn insert(&mut self, new: &str) {
        const LONGEST: usize = 200;
        if self.all {
            self.text.clear();
            (self.at, self.all) = (0, false);
        }
        for c in new.chars().filter(|c| !c.is_control()) {
            if self.text.len() < LONGEST {
                self.text.insert(self.at, c);
                self.at += c.len_utf8();
            }
        }
    }

    fn edit(&mut self, keys: &mut Vec<super::shell::Key>, typed: &str) -> bool {
        let before = self.text.clone();
        keys.retain(|key| {
            let all = self.all;
            match (key.code, key.ctrl) {
                (VK_BACK | VK_DELETE, _) if all => self.remove(0, self.text.len()),
                (VK_BACK, false) => self.remove(self.before(), self.at),
                (VK_BACK, true) => self.remove(self.word_before(), self.at),
                (VK_DELETE, _) => {
                    let at = self.at;
                    self.remove(at, self.after());
                }
                (VK_LEFT, false) => self.at = if all { 0 } else { self.before() },
                (VK_LEFT, true) => self.at = self.word_before(),
                (VK_RIGHT, _) => self.at = self.after(),
                (VK_HOME, _) => self.at = 0,
                (VK_END, _) => self.at = self.text.len(),
                (VK_A, true) => {
                    self.select_all();
                    return false;
                }
                (VK_V, true) => {
                    if let Some(text) = paste() {
                        self.insert(&text.replace(['\r', '\n', '\t'], " "));
                    }
                }
                _ => return true,
            }
            self.all = false;
            false
        });
        if !typed.is_empty() {
            self.insert(typed);
        }
        self.text != before
    }
}

/// "160 MB", "1.2 GB".
pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    match mb {
        _ if mb >= 1024.0 => format!("{:.1} GB", mb / 1024.0),
        _ if mb >= 10.0 => format!("{mb:.0} MB"),
        _ => format!("{mb:.1} MB"),
    }
}

/// "853K", "3.1M".
pub fn count_text(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..10_000 => format!("{:.1}K", count as f64 / 1e3),
        10_000..1_000_000 => format!("{}K", count / 1000),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::super::shell::Key;
    use super::*;

    #[test]
    fn numbers_are_short() {
        assert_eq!(size_text(5_911_926), "5.6 MB");
        assert_eq!(size_text(167_068_701), "159 MB");
        assert_eq!(size_text(3 << 30), "3.0 GB");
        let counts = [812, 2249, 853_814, 3_060_802].map(count_text);
        assert_eq!(counts, ["812", "2.2K", "853K", "3.1M"]);
    }

    #[test]
    fn typing_works_with_every_alphabet() {
        let press = |f: &mut Field, code, ctrl| {
            let shift = false;
            f.edit(&mut vec![Key { code, ctrl, shift }], "")
        };
        let mut f = Field::default();
        assert!(f.edit(&mut Vec::new(), "雑魚 é😀"));
        assert_eq!(f.units(f.at), 6);
        assert_eq!(f.byte_at(4), 9);
        assert!(!press(&mut f, VK_LEFT, false));
        assert!(press(&mut f, VK_BACK, false));
        assert_eq!(f.text, "雑魚 😀");
        press(&mut f, VK_END, false);
        press(&mut f, VK_BACK, true);
        assert_eq!(f.text, "雑魚 ");
        press(&mut f, VK_A, true);
        assert!(f.edit(&mut Vec::new(), "x\n"));
        assert_eq!(f.text, "x");
        press(&mut f, VK_HOME, false);
        press(&mut f, VK_DELETE, false);
        press(&mut f, VK_DELETE, false);
        press(&mut f, VK_LEFT, false);
        assert_eq!((f.text.as_str(), f.at), ("", 0));
    }
}
