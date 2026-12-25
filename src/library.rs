//! Settings and the video wallpapers from the Steam Workshop.

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, w};

/// Prepared videos may take up this much space; beyond that the oldest are deleted.
const CACHE_LIMIT: u64 = 1 << 30;
const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv"];

fn env_dir(var: &str) -> PathBuf {
    let dir = PathBuf::from(std::env::var_os(var).unwrap_or_default()).join("frame-lite");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn cache_dir() -> PathBuf {
    let dir = env_dir("LOCALAPPDATA").join("cache");
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Deletes settings and prepared videos when uninstalling.
pub fn remove_data() {
    for var in ["LOCALAPPDATA", "APPDATA"] {
        let _ = fs::remove_dir_all(env_dir(var));
    }
}

/// Deletes the oldest prepared videos until the cache fits the limit again. `keep` always stays.
pub fn trim_cache(keep: &Path) {
    trim_dir(&cache_dir(), keep, CACHE_LIMIT);
}

/// Ends an unfinished conversion and deletes the half-written files it leaves behind.
pub fn cancel_conversion(mut converter: std::process::Child) {
    let _ = converter.kill();
    let _ = converter.wait();
    for entry in fs::read_dir(cache_dir()).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") || name.ends_with(".tmp.mp4") {
            let _ = fs::remove_file(entry.path());
        }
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

pub fn log_file() -> PathBuf {
    env_dir("LOCALAPPDATA").join("last-error.txt")
}

fn config_file() -> PathBuf {
    env_dir("APPDATA").join("wallpaper.txt")
}

/// The saved path: a video or a Workshop folder.
pub fn load_selection() -> Option<PathBuf> {
    let text = fs::read_to_string(config_file()).ok()?;
    let path = text.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

pub fn save_selection(path: &Path) -> std::io::Result<()> {
    fs::write(config_file(), path.to_string_lossy().as_bytes())
}

fn theme_file() -> PathBuf {
    env_dir("APPDATA").join("theme.txt")
}

/// Dark unless light mode was chosen.
pub fn load_dark_mode() -> bool {
    !fs::read_to_string(theme_file()).is_ok_and(|text| text.trim() == "light")
}

pub fn save_dark_mode(on: bool) -> std::io::Result<()> {
    fs::write(theme_file(), if on { "dark" } else { "light" })
}

fn updates_file() -> PathBuf {
    env_dir("APPDATA").join("updates.txt")
}

/// Updates are installed automatically unless this was switched off.
pub fn load_auto_update() -> bool {
    !fs::read_to_string(updates_file()).is_ok_and(|text| text.trim() == "manual")
}

pub fn save_auto_update(on: bool) -> std::io::Result<()> {
    fs::write(updates_file(), if on { "automatic" } else { "manual" })
}

/// Holds the downloaded setup until the next search. Does not exist by itself.
pub fn update_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("update")
}

pub struct Wallpaper {
    pub title: String,
    pub video: PathBuf,
}

/// The same file can arrive in different spellings: Steam reports its folder in lower case and with
/// forward slashes. Only for comparing.
pub fn normalized(path: &Path) -> String {
    path.to_string_lossy().to_lowercase().replace('/', "\\")
}

/// Resolves a video or a Wallpaper Engine folder to a playable file.
pub fn resolve(path: &Path) -> Option<Wallpaper> {
    if path.is_dir() {
        let json = fs::read_to_string(path.join("project.json")).ok()?;
        if !json_string(&json, "type")?.eq_ignore_ascii_case("video") {
            return None;
        }
        let video = path.join(json_string(&json, "file")?);
        let title = json_string(&json, "title").unwrap_or_else(|| file_title(&video));
        return video.is_file().then_some(Wallpaper { title, video });
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    (path.is_file() && VIDEO_EXTENSIONS.contains(&ext.as_str())).then(|| Wallpaper {
        title: file_title(path),
        video: path.to_owned(),
    })
}

fn file_title(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// All video wallpapers from all Steam libraries, sorted by title.
pub fn workshop_videos() -> Vec<Wallpaper> {
    let Some(steam) = steam_path() else {
        return Vec::new();
    };
    let mut roots = vec![steam.clone()];
    if let Ok(vdf) = fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")) {
        roots.extend(vdf_paths(&vdf));
    }
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for root in roots {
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
            found.extend(resolve(&entry.path()));
        }
    }
    found.sort_by_key(|w| w.title.to_lowercase());
    found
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
