//! What the user can change, as `name = value` lines in one text file.

use std::fs;
use std::path::PathBuf;

use crate::library::{self, config_dir};

/// How a video fills a monitor of a different shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// No bars; whatever sticks out is cropped.
    #[default]
    Fill,
    /// The whole picture, with black bars.
    Whole,
    Stretch,
}

const FITS: [(Fit, &str); 3] = [
    (Fit::Fill, "fill"),
    (Fit::Whole, "fit"),
    (Fit::Stretch, "stretch"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub dark: bool,
    pub auto_update: bool,
    pub fit: Fit,
    /// 30 or 60.
    pub max_fps: u32,
    /// 0 to 100; 0 plays no sound at all.
    pub volume: u32,
    /// Minutes until the next wallpaper; 0 never changes it.
    pub shuffle: u32,
    pub shuffle_favorites: bool,
    pub pause_on_battery: bool,
    pub pause_on_fullscreen: bool,
    /// Also find Workshop wallpapers that are not rated for everyone.
    pub all_ratings: bool,
    /// Videos from outside the Workshop.
    pub videos: Vec<PathBuf>,
    /// Normalized paths, see `library::normalized`.
    pub favorites: Vec<String>,
    /// Workshop wallpapers whose files Steam has yet to delete.
    pub removed: Vec<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: true,
            auto_update: true,
            fit: Fit::Fill,
            max_fps: 30,
            volume: 0,
            shuffle: 0,
            shuffle_favorites: false,
            pause_on_battery: false,
            pause_on_fullscreen: false,
            all_ratings: false,
            videos: Vec::new(),
            favorites: Vec::new(),
            removed: Vec::new(),
        }
    }
}

fn file() -> PathBuf {
    config_dir().join("settings.txt")
}

impl Settings {
    pub fn load() -> Self {
        if let Ok(text) = fs::read_to_string(file()) {
            return Self::parse(&text);
        }
        // Up to version 0.4.0 there was one file per setting.
        let old = |name: &str, value: &str| {
            fs::read_to_string(config_dir().join(name)).is_ok_and(|text| text.trim() == value)
        };
        Self {
            dark: !old("theme.txt", "light"),
            auto_update: !old("updates.txt", "manual"),
            ..Self::default()
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        library::write_whole(&file(), &self.text())
    }

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            let on = value == "yes";
            let number = value.parse::<u32>().ok();
            match name {
                "theme" => s.dark = value != "light",
                "update automatically" => s.auto_update = on,
                "fit" => s.fit = FITS.iter().find(|f| f.1 == value).map_or(s.fit, |f| f.0),
                "frames per second" => s.max_fps = if number == Some(60) { 60 } else { 30 },
                "volume" => s.volume = number.unwrap_or(0).min(100),
                "change every minutes" => s.shuffle = number.unwrap_or(0),
                "change favorites only" => s.shuffle_favorites = on,
                "pause on battery" => s.pause_on_battery = on,
                "pause on fullscreen" => s.pause_on_fullscreen = on,
                "all ratings" => s.all_ratings = on,
                "video" => s.videos.push(PathBuf::from(value)),
                "favorite" => s.favorites.push(value.to_owned()),
                "removed" => s.removed.extend(value.parse::<u64>().ok()),
                _ => {}
            }
        }
        s
    }

    fn text(&self) -> String {
        let yes = |on: bool| if on { "yes" } else { "no" }.to_owned();
        let fit = FITS.iter().find(|f| f.0 == self.fit).map_or("", |f| f.1);
        let mut lines = vec![
            (
                "theme",
                if self.dark { "amoled" } else { "light" }.to_owned(),
            ),
            ("update automatically", yes(self.auto_update)),
            ("fit", fit.to_owned()),
            ("frames per second", self.max_fps.to_string()),
            ("volume", self.volume.to_string()),
            ("change every minutes", self.shuffle.to_string()),
            ("change favorites only", yes(self.shuffle_favorites)),
            ("pause on battery", yes(self.pause_on_battery)),
            ("pause on fullscreen", yes(self.pause_on_fullscreen)),
            ("all ratings", yes(self.all_ratings)),
        ];
        let videos = self.videos.iter().map(|v| v.to_string_lossy().into_owned());
        lines.extend(videos.map(|v| ("video", v)));
        lines.extend(self.favorites.iter().map(|f| ("favorite", f.clone())));
        lines.extend(self.removed.iter().map(|id| ("removed", id.to_string())));
        lines
            .iter()
            .map(|(name, value)| format!("{name} = {value}\n"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_survives_saving() {
        let all = Settings {
            dark: false,
            auto_update: false,
            fit: Fit::Stretch,
            max_fps: 60,
            volume: 35,
            shuffle: 60,
            shuffle_favorites: true,
            pause_on_battery: true,
            pause_on_fullscreen: true,
            all_ratings: true,
            videos: vec!["C:\\a = b\\雑魚.mp4".into(), "D:\\x.webm".into()],
            favorites: vec!["c:\\a = b\\雑魚.mp4".into()],
            removed: vec![3_859_055_179],
        };
        assert_eq!(Settings::parse(&all.text()), all);
        assert_eq!(Settings::parse(""), Settings::default());
    }

    #[test]
    fn nonsense_falls_back_to_the_defaults() {
        let s = Settings::parse("fit = round\nvolume = 900\nframes per second = 7\nvideo\nx = y");
        assert_eq!(
            s,
            Settings {
                volume: 100,
                ..Settings::default()
            }
        );
    }
}
