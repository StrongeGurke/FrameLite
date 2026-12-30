//! The files of FrameLite, the wallpapers on this PC, and which of them is shown where.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, w};

use crate::online;
use crate::settings::Settings;

/// Prepared videos may take up this much space; beyond that the oldest are deleted.
const CACHE_LIMIT: u64 = 2 << 30;
const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv"];

// ---------------------------------------------------------------- Our own files

fn env_dir(var: &str) -> PathBuf {
    let dir = PathBuf::from(std::env::var_os(var).unwrap_or_default()).join("frame-lite");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn config_dir() -> PathBuf {
    env_dir("APPDATA")
}

pub fn cache_dir() -> PathBuf {
    let dir = env_dir("LOCALAPPDATA").join("cache");
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Holds yt-dlp and Deno once the user has asked for YouTube.
pub fn tools_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("tools")
}

/// Holds the downloaded setup until the next search. Does not exist by itself.
pub fn update_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("update")
}

pub fn log_file() -> PathBuf {
    env_dir("LOCALAPPDATA").join("last-error.txt")
}

/// Deletes settings and prepared videos when uninstalling.
pub fn remove_data() {
    for var in ["LOCALAPPDATA", "APPDATA"] {
        let _ = fs::remove_dir_all(env_dir(var));
    }
}

/// Replaces a file in one go: readers in other processes never see half of it.
pub fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&new, text)?;
    fs::rename(&new, path).inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })
}

/// Deletes the oldest prepared videos until the cache fits the limit again. `keep` always stays.
pub fn trim_cache(keep: &Path) {
    trim_dir(&cache_dir(), keep, CACHE_LIMIT);
}

fn prepared_videos() -> impl Iterator<Item = fs::DirEntry> {
    let files = fs::read_dir(cache_dir()).into_iter().flatten().flatten();
    files.filter(|e| e.path().extension().is_some_and(|x| x == "flite"))
}

/// How many bytes the prepared videos take up.
pub fn cache_size() -> u64 {
    let sizes = prepared_videos().filter_map(|e| Some(e.metadata().ok()?.len()));
    sizes.sum()
}

/// Deletes all prepared videos except the ones in `keep`.
pub fn clear_cache(keep: &[PathBuf]) {
    for file in prepared_videos().filter(|e| !keep.contains(&e.path())) {
        let _ = fs::remove_file(file.path());
    }
}

/// Ends an unfinished conversion to `dest` and deletes the half-written files it leaves behind.
pub fn cancel_conversion(mut converter: std::process::Child, dest: &Path) {
    let _ = converter.kill();
    let _ = converter.wait();
    for half in ["tmp", "tmp.mp4"] {
        let _ = fs::remove_file(dest.with_extension(half));
    }
}

fn trim_dir(dir: &Path, keep: &Path, limit: u64) {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "flite"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        // A file that is still playing stays readable until the player closes it.
        if path != keep && fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

// ---------------------------------------------------------------- What is shown where

/// Which wallpaper is on which monitor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    /// For all monitors without a wallpaper of their own: a video or a Workshop folder.
    pub everywhere: Option<PathBuf>,
    /// Monitor (see `desktop::Monitor::id`) and wallpaper.
    pub single: Vec<(String, PathBuf)>,
}

fn selection_file() -> PathBuf {
    config_dir().join("wallpaper.txt")
}

impl Selection {
    pub fn load() -> Self {
        fs::read_to_string(selection_file())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        write_whole(&selection_file(), &self.text())
    }

    /// When the wallpaper was last changed.
    pub fn changed() -> Option<SystemTime> {
        fs::metadata(selection_file()).ok()?.modified().ok()
    }

    /// The first line is for all monitors, then one line per monitor: ID, tab, path.
    fn parse(text: &str) -> Self {
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("").trim();
        let single = lines.filter_map(|line| {
            let (id, path) = line.split_once('\t')?;
            Some((id.to_owned(), PathBuf::from(path.trim())))
        });
        Self {
            everywhere: (!first.is_empty()).then(|| PathBuf::from(first)),
            single: single.collect(),
        }
    }

    fn text(&self) -> String {
        let everywhere = self.everywhere.as_deref().unwrap_or(Path::new(""));
        let mut text = format!("{}\n", everywhere.display());
        for (id, path) in &self.single {
            text += &format!("{id}\t{}\n", path.display());
        }
        text
    }

    pub fn for_monitor(&self, id: &str) -> Option<&Path> {
        let own = self.single.iter().find(|(monitor, _)| monitor == id);
        own.map(|(_, path)| path)
            .or(self.everywhere.as_ref())
            .map(PathBuf::as_path)
    }

    /// Shows `path` on these monitors; `all` are the ones connected right now.
    pub fn set(&mut self, path: &Path, monitors: &[String], all: &[String]) {
        if all.iter().all(|id| monitors.contains(id)) {
            // Also for monitors that are connected later.
            self.everywhere = Some(path.to_owned());
            self.single.clear();
            return;
        }
        self.single.retain(|(id, _)| !monitors.contains(id));
        let new = monitors.iter().map(|id| (id.clone(), path.to_owned()));
        self.single.extend(new);
    }

    /// Takes a wallpaper that no longer exists off all monitors.
    pub fn forget(&mut self, video: &Path) -> bool {
        let gone = |path: &Path| {
            let shown = resolve(path).map_or(path.to_owned(), |w| w.video);
            normalized(&shown) == normalized(video)
        };
        let before = self.clone();
        self.single.retain(|(_, path)| !gone(path));
        if self.everywhere.as_deref().is_some_and(gone) {
            self.everywhere = None;
        }
        *self != before
    }
}

// ---------------------------------------------------------------- Wallpapers on this PC

#[derive(Clone, Debug, PartialEq)]
pub struct Wallpaper {
    pub title: String,
    pub video: PathBuf,
    /// Its number in the Steam Workshop.
    pub workshop: Option<u64>,
    pub bytes: u64,
    pub added: SystemTime,
}

impl Wallpaper {
    /// Identifies the wallpaper, no matter how its path is spelled.
    pub fn key(&self) -> String {
        normalized(&self.video)
    }
}

/// The same file can arrive in different spellings: Steam reports its folder in lower case and with
/// forward slashes. Only for comparing.
pub fn normalized(path: &Path) -> String {
    path.to_string_lossy().to_lowercase().replace('/', "\\")
}

fn is_video(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str());
    ext.is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Resolves a video or a Wallpaper Engine folder to a playable file.
pub fn resolve(path: &Path) -> Option<Wallpaper> {
    let wallpaper = |title: Option<String>, video: PathBuf, workshop, added: &fs::Metadata| {
        let meta = video.metadata().ok().filter(fs::Metadata::is_file)?;
        let title = title.filter(|t| !t.trim().is_empty());
        Some(Wallpaper {
            title: title.unwrap_or_else(|| file_title(&video)),
            video,
            workshop,
            bytes: meta.len(),
            added: added.created().unwrap_or(SystemTime::UNIX_EPOCH),
        })
    };
    let meta = path.metadata().ok()?;
    if meta.is_dir() {
        let json = fs::read_to_string(path.join("project.json")).ok()?;
        if !json_string(&json, "type")?.eq_ignore_ascii_case("video") {
            return None;
        }
        let video = path.join(json_string(&json, "file")?);
        let id = path.file_name()?.to_str()?.parse().ok();
        return wallpaper(json_string(&json, "title"), video, id, &meta);
    }
    if !is_video(path) {
        return None;
    }
    // Selections remember the video itself, but its title is in the folder.
    if path.parent()?.parent().is_some_and(is_workshop)
        && let Some(found) = path.parent().and_then(resolve)
        && normalized(&found.video) == normalized(path)
    {
        return Some(found);
    }
    wallpaper(None, path.to_owned(), None, &meta)
}

fn is_workshop(folder: &Path) -> bool {
    normalized(folder).ends_with("\\workshop\\content\\431960")
}

/// Whether this video is one that FrameLite has downloaded from the web.
pub fn is_download(path: &Path) -> bool {
    let (Some(parent), Some(folder)) = (path.parent(), online::folder()) else {
        return false;
    };
    normalized(parent) == normalized(folder)
}

fn file_title(path: &Path) -> String {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    if is_download(path) {
        return online::title_of(&name).to_owned();
    }
    name.into_owned()
}

pub struct Library {
    pub wallpapers: Vec<Wallpaper>,
    /// Workshop wallpapers of other kinds, which FrameLite cannot play.
    pub unsupported: usize,
}

/// Everything from all Steam libraries and the user's own videos, newest first.
pub fn scan(settings: &Settings) -> Library {
    let mut seen = Vec::new();
    let mut wallpapers = Vec::new();
    let mut unsupported = 0;
    for root in steam_libraries() {
        let dir = root.join("steamapps/workshop/content/431960");
        // Steam often lists its own folder twice, spelled differently.
        let Ok(real) = fs::canonicalize(&dir) else {
            continue;
        };
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            match resolve(&entry.path()) {
                Some(w) if w.workshop.is_some_and(|id| settings.removed.contains(&id)) => {}
                Some(w) => wallpapers.push(w),
                None => unsupported += usize::from(entry.path().join("project.json").is_file()),
            }
        }
    }
    let added = settings.videos.iter().filter(|v| !is_download(v));
    wallpapers.extend(added.filter_map(|v| resolve(v)));
    let downloads = online::folder().and_then(|folder| fs::read_dir(folder).ok());
    let downloads = downloads.into_iter().flatten().flatten();
    wallpapers.extend(downloads.filter_map(|entry| {
        let path = entry.path();
        // Unfinished downloads have other endings; yt-dlp keeps parts as `name.f137.mp4`.
        let part = path.file_stem().and_then(|n| Path::new(n).extension());
        let part = part.and_then(|e| e.to_str()).is_some_and(|e| {
            e == "temp"
                || e.strip_prefix('f')
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        });
        (!part && is_video(&path)).then(|| resolve(&path)).flatten()
    }));
    wallpapers.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.title.cmp(&b.title)));
    Library {
        wallpapers,
        unsupported,
    }
}

/// Whether Steam still has files of this Workshop wallpaper.
pub fn workshop_folder(id: u64) -> Option<PathBuf> {
    let mut folders = steam_libraries()
        .into_iter()
        .map(|root| root.join(format!("steamapps/workshop/content/431960/{id}")));
    folders.find(|f| f.is_dir())
}

/// The folders in which Steam installs games.
pub fn steam_libraries() -> Vec<PathBuf> {
    let Some(steam) = steam_path() else {
        return Vec::new();
    };
    let mut roots = vec![steam.clone()];
    if let Ok(vdf) = fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")) {
        roots.extend(vdf_paths(&vdf));
    }
    roots
}

fn steam_path() -> Option<PathBuf> {
    let mut buf = [0u16; 512];
    let mut bytes = size_of_val(&buf) as u32;
    // SAFETY: `buf` is writable and `bytes` long.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    let len = buf.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(
        String::from_utf16_lossy(&buf[..len]).replace('/', "\\"),
    ))
}

/// The `"path"` entries of Steam's `libraryfolders.vdf`.
fn vdf_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let mut parts = line.trim().split('"').filter(|p| !p.trim().is_empty());
            (parts.next()? == "path").then(|| parts.next())?
        })
        .map(|p| PathBuf::from(p.replace("\\\\", "\\")))
        .collect()
}

// ---------------------------------------------------------------- JSON

/// Reads a text value from the top level. Deeper levels contain keys of the same name
/// (`"type" : "color"`).
fn json_string(json: &str, key: &str) -> Option<String> {
    json_texts(json)
        .into_iter()
        .find(|t| t.depth == 1 && t.key == key)
        .map(|t| t.value)
}

/// A text value from a JSON file and where it was found.
pub struct JsonText {
    /// 1 is the top level; both objects and lists count.
    pub depth: usize,
    /// The same for all values that belong to the same object.
    pub object: usize,
    pub key: String,
    pub value: String,
}

/// All text values with a key. Numbers and texts in lists are skipped, damaged files are read as far
/// as possible.
pub fn json_texts(json: &str) -> Vec<JsonText> {
    let mut chars = json.chars();
    let mut texts = Vec::new();
    // The objects and lists around the current position, each with its own number.
    let mut open = Vec::new();
    let mut count = 0;
    let mut key = String::new();
    let mut is_value = false;
    while let Some(c) = chars.next() {
        match c {
            '{' | '[' => {
                count += 1;
                open.push(count);
                key.clear();
                is_value = false;
            }
            '}' | ']' => {
                open.pop();
            }
            ':' => is_value = true,
            ',' => is_value = false,
            '"' => {
                let Some(text) = json_text(&mut chars) else {
                    break;
                };
                if !is_value {
                    key = text;
                } else if let Some(&object) = open.last() {
                    texts.push(JsonText {
                        depth: open.len(),
                        object,
                        key: std::mem::take(&mut key),
                        value: text,
                    });
                }
            }
            _ => {}
        }
    }
    texts
}

/// The rest of a JSON string after its opening quote.
fn json_text(chars: &mut impl Iterator<Item = char>) -> Option<String> {
    let mut units: Vec<u16> = Vec::new();
    loop {
        let c = match chars.next()? {
            '"' => return Some(String::from_utf16_lossy(&units)),
            '\\' => match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    units.push(u16::from_str_radix(&hex, 16).ok()?);
                    continue;
                }
                other => other,
            },
            c => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = r#"{
        "file" : "Cozy \"Winter\".mp4",
        "general" : { "properties" : { "c" : { "type" : "color", "title": "x" } } },
        "tags" : [ "type", "Cartoon" ],
        "title" : "Pok\u00e9mon \ud83d\ude00 雑魚", "type" : "video", "version" : 0 }"#;

    #[test]
    fn json_reads_only_the_top_level() {
        assert_eq!(json_string(PROJECT, "type").as_deref(), Some("video"));
        assert_eq!(
            json_string(PROJECT, "file").as_deref(),
            Some("Cozy \"Winter\".mp4")
        );
        assert_eq!(
            json_string(PROJECT, "title").as_deref(),
            Some("Pokémon 😀 雑魚")
        );
        assert_eq!(json_string(PROJECT, "c"), None);
        assert_eq!(json_string(PROJECT, "version"), None);
        assert_eq!(json_string("{ \"file\" : \"abge", "file"), None);
    }

    #[test]
    fn selections_survive_saving_and_prefer_the_single_monitor() {
        let all = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let mut s = Selection::default();
        assert_eq!(s.for_monitor("a"), None);
        s.set(Path::new("C:\\1.mp4"), &all, &all);
        s.set(Path::new("C:\\2.mp4"), &all[1..2], &all);
        s.set(Path::new("C:\\3.mp4"), &all[1..], &all);
        assert_eq!(Selection::parse(&s.text()), s);
        let shown =
            |s: &Selection| ["a", "b", "c", "new"].map(|id| s.for_monitor(id).map(Path::to_owned));
        let path = |n: u32| Some(PathBuf::from(format!("C:\\{n}.mp4")));
        assert_eq!(shown(&s), [path(1), path(3), path(3), path(1)]);
        assert!(s.forget(Path::new("c:/1.MP4")));
        assert_eq!(shown(&s), [None, path(3), path(3), None]);
        assert!(!s.forget(Path::new("c:/1.MP4")));
        s.set(Path::new("C:\\2.mp4"), &all, &all);
        assert_eq!(shown(&s), [path(2), path(2), path(2), path(2)]);
        // Version 0.4.0 wrote one line without an end.
        assert_eq!(Selection::parse("C:\\1.mp4").everywhere, path(1));
        assert_eq!(Selection::parse(""), Selection::default());
    }

    #[test]
    fn vdf_lists_every_library() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\Steam\"\n\t}\n}";
        assert_eq!(
            vdf_paths(vdf),
            [
                PathBuf::from("C:\\Program Files (x86)\\Steam"),
                PathBuf::from("D:\\Steam")
            ]
        );
    }

    #[test]
    fn cache_drops_the_oldest_but_never_the_current_file() {
        let dir = std::env::temp_dir().join(format!("frame-lite-{}-cache", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for (age, name) in [
            (4, "a.flite"),
            (3, "b.flite"),
            (2, "c.flite"),
            (9, "other.txt"),
        ] {
            let file = fs::File::create(dir.join(name)).unwrap();
            file.set_len(100).unwrap();
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(age * 60);
            file.set_modified(time).unwrap();
        }
        trim_dir(&dir, &dir.join("a.flite"), 200);
        let left = |name: &str| dir.join(name).exists();
        assert_eq!(
            ["a.flite", "b.flite", "c.flite", "other.txt"].map(left),
            [true, false, true, true]
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
