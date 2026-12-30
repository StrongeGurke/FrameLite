//! Live wallpapers from the web: MotionBGs, the video library of NASA and YouTube.
//!
//! Downloads are ordinary files in `Videos\FrameLite`. The library shows whatever is in that
//! folder, and they stay there when FrameLite is uninstalled.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::library::{self, JsonText};
use crate::{net, ytdlp};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Site {
    #[default]
    MotionBgs,
    Nasa,
    YouTube,
}

pub const SITES: [(Site, &str); 3] = [
    (Site::MotionBgs, "MotionBGs"),
    (Site::Nasa, "NASA"),
    (Site::YouTube, "YouTube"),
];

/// One video that can be downloaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub site: Site,
    /// Identifies it within its site. For YouTube links from other places, the address.
    pub key: String,
    pub title: String,
    /// The address of the preview picture, if there is one.
    pub picture: String,
    /// One short line, such as the resolution or the length.
    pub info: String,
}

pub struct Found {
    pub videos: Vec<Video>,
    pub more: bool,
}

/// `page` starts at 1.
pub fn search(site: Site, words: &str, page: u32) -> Result<Found, String> {
    match site {
        Site::MotionBgs => motionbgs(words, page),
        Site::Nasa => nasa(words, page),
        Site::YouTube => ytdlp::search(words, page),
    }
}

/// Saves the video in the download folder. `height` is that of the largest monitor; `progress`
/// gets 0 to 1.
pub fn download(video: &Video, height: u32, progress: impl FnMut(f32)) -> Result<PathBuf, String> {
    let folder = folder().ok_or("Windows has no Videos folder.")?;
    fs::create_dir_all(folder).map_err(|e| format!("The folder could not be created. {e}"))?;
    match video.site {
        Site::YouTube => ytdlp::download(&video.key, folder, height, progress),
        Site::MotionBgs => {
            let url = |quality| format!("https://motionbgs.com/dl/{quality}/{}", video.key);
            let dest = folder.join(file_name(video));
            if height > 1080 && load(&url("4k"), &dest, progress).is_ok() {
                return Ok(dest);
            }
            load(&url("hd"), &dest, |_| {})?;
            Ok(dest)
        }
        Site::Nasa => {
            let url = nasa_file(&video.key)?;
            let dest = folder.join(file_name(video));
            load(&url, &dest, progress)?;
            Ok(dest)
        }
    }
}

fn load(url: &str, dest: &Path, mut progress: impl FnMut(f32)) -> Result<(), String> {
    let mut shown = 0;
    net::download(url, dest, |done, size| {
        // Once per percent is plenty.
        let percent = size.map_or(0, |size| done * 100 / size.max(1));
        if percent > shown {
            shown = percent;
            progress(percent as f32 / 100.0);
        }
    })
}

/// Asked for while drawing, so Windows is only asked once.
pub fn folder() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER.get_or_init(find_folder).as_deref()
}

fn find_folder() -> Option<PathBuf> {
    // SAFETY: the text belongs to us and is freed after copying.
    unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        Some(PathBuf::from(path?).join("FrameLite"))
    }
}

/// The mark at the end of the file name that tells which download it is. YouTube videos are named
/// by yt-dlp and carry their id.
fn mark(video: &Video) -> String {
    match video.site {
        Site::MotionBgs => format!("[mbg-{}]", video.key),
        Site::Nasa => format!("[nasa-{}]", safe(&video.key)),
        Site::YouTube => format!("[{}]", video.key),
    }
}

fn file_name(video: &Video) -> String {
    let title: String = safe(&video.title).chars().take(80).collect();
    format!("{} {}.mp4", title.trim(), mark(video))
}

/// Without the characters that Windows does not allow in file names.
fn safe(text: &str) -> String {
    let allowed = |c: char| {
        if c.is_control() || "<>:\"/\\|?*".contains(c) {
            '_'
        } else {
            c
        }
    };
    text.chars().map(allowed).collect()
}

/// The download of this video, if it is among `files`.
pub fn downloaded<'a>(video: &Video, files: impl Iterator<Item = &'a Path>) -> Option<&'a Path> {
    let mark = mark(video);
    let mut files = files;
    files.find(|path| {
        let name = path.file_stem().and_then(|n| n.to_str());
        name.is_some_and(|n| n.ends_with(&mark))
    })
}

/// The title of a downloaded file, without the mark.
pub fn title_of(name: &str) -> &str {
    match name.rsplit_once(" [") {
        Some((title, mark)) if mark.ends_with(']') && !title.is_empty() => title,
        _ => name,
    }
}

/// Encodes text for an address.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out += &format!("%{byte:02X}");
        }
    }
    out
}

fn page_text(url: &str) -> Result<(u32, String), String> {
    let answer = net::get(url, None)?;
    Ok((
        answer.status,
        String::from_utf8_lossy(&answer.body).into_owned(),
    ))
}

// ---------------------------------------------------------------- MotionBGs

/// MotionBGs has no interface for programs, so this reads its pages. A search for one of its
/// categories leads to the category, which has further pages; other searches have only one.
fn motionbgs(words: &str, page: u32) -> Result<Found, String> {
    let words = words.trim().to_lowercase();
    let base = "https://motionbgs.com";
    let url = match (words.is_empty(), page) {
        (true, 1) => format!("{base}/"),
        (true, _) => format!("{base}/{page}/"),
        (false, 1) => format!("{base}/search?q={}", encode(&words)),
        (false, _) => {
            let tag: Vec<_> = words.split_whitespace().map(encode).collect();
            format!("{base}/tag:{}/{page}/", tag.join("-"))
        }
    };
    let (status, html) = page_text(&url)?;
    match status {
        200 => Ok(Found {
            videos: motionbgs_cards(&html),
            more: html.contains("rel=next") || html.contains("rel=\"next\""),
        }),
        404 if page > 1 => Ok(Found {
            videos: Vec::new(),
            more: false,
        }),
        status => Err(format!("MotionBGs answered with error {status}.")),
    }
}

/// `<a title="Rain live wallpaper" href=/rain> … <img … src=/i/c/364x205/media/3510/rain.jpg …>`
fn motionbgs_cards(html: &str) -> Vec<Video> {
    let cards = html.split("<a title=\"").skip(1);
    cards
        .filter_map(|card| {
            let card = card.split("</a>").next()?;
            let (title, rest) = card.split_once('"')?;
            let image = rest.split_once("<img")?.1;
            let picture = image.split_once("src=")?.1;
            let picture = picture.trim_start_matches('"');
            let picture = picture.split([' ', '"', '>']).next()?;
            let id = picture.split_once("/media/")?.1.split('/').next()?;
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let title = unescape(title);
            let title = title.strip_suffix(" live wallpaper").unwrap_or(&title);
            let quality = rest.split_once("class=frm>");
            let quality = quality.and_then(|q| q.1.split('<').next());
            Some(Video {
                site: Site::MotionBgs,
                key: id.to_owned(),
                title: title.to_owned(),
                picture: format!("https://motionbgs.com{picture}"),
                info: quality.map_or("HD", str::trim).to_owned(),
            })
        })
        .collect()
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

// ---------------------------------------------------------------- NASA

const NASA_FILES: &str = "https://images-assets.nasa.gov/video";

fn nasa(words: &str, page: u32) -> Result<Found, String> {
    let words = words.trim();
    let words = if words.is_empty() { "timelapse" } else { words };
    let url = format!(
        "https://images-api.nasa.gov/search?media_type=video&page_size=40&page={page}&q={}",
        encode(words)
    );
    let (status, json) = page_text(&url)?;
    if status != 200 {
        return Err(format!("NASA answered with error {status}."));
    }
    Ok(nasa_results(&json))
}

fn nasa_results(json: &str) -> Found {
    let texts = library::json_texts(json);
    let of = |id: &JsonText, key: &str| {
        let same = |t: &&JsonText| t.object == id.object && t.key == key;
        texts.iter().find(same).map(|t| t.value.clone())
    };
    let videos = texts.iter().filter(|t| t.key == "nasa_id").map(|id| Video {
        site: Site::Nasa,
        key: id.value.clone(),
        title: of(id, "title").unwrap_or_else(|| id.value.clone()),
        picture: {
            let name = encode(&id.value);
            format!("{NASA_FILES}/{name}/{name}~medium.jpg")
        },
        info: of(id, "date_created")
            .and_then(|date| date.get(..4).map(str::to_owned))
            .unwrap_or_default(),
    });
    Found {
        videos: videos.collect(),
        more: texts.iter().any(|t| t.key == "rel" && t.value == "next"),
    }
}

fn nasa_file(id: &str) -> Result<String, String> {
    let list = format!("{NASA_FILES}/{}/collection.json", encode(id));
    let (status, json) = page_text(&list)?;
    if status != 200 {
        return Err(format!("NASA answered with error {status}."));
    }
    nasa_pick(&json).ok_or_else(|| "NASA has no MP4 file of this video.".to_owned())
}

/// The list holds only addresses. The originals are often many gigabytes, so they come last.
fn nasa_pick(json: &str) -> Option<String> {
    let files: Vec<_> = json.split('"').filter(|f| f.ends_with(".mp4")).collect();
    let file = ["~large.mp4", "~medium.mp4", "~orig.mp4"]
        .iter()
        .find_map(|end| files.iter().find(|f| f.ends_with(end)))?;
    let file = file.split_once("://")?.1;
    Some(format!("https://{}", file.replace(' ', "%20")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motionbgs_pages_are_read() {
        let html = r#"<a href=/4k/> <a title="Tom &amp; Rain live wallpaper" href=/tom-rain>
            <figure><picture><img alt="x" src=/i/c/364x205/media/3510/tom.jpg width=364></picture>
            </figure> <span class=ttl>Tom</span> <span class=frm> 4K </span> </a>
            <a title="Not a card" href=/x>text</a>"#;
        let cards = motionbgs_cards(html);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title, "Tom & Rain");
        assert_eq!(cards[0].key, "3510");
        assert_eq!(cards[0].info, "4K");
        assert_eq!(
            cards[0].picture,
            "https://motionbgs.com/i/c/364x205/media/3510/tom.jpg"
        );
    }

    #[test]
    fn nasa_answers_are_read() {
        let json = r#"{"collection":{"items":[{"data":[{"center":"x","date_created":"2018-03-14T0",
            "nasa_id":"A 1","title":"Aurora"}],"links":[{"href":"h","rel":"alternate"}]}],
            "links":[{"rel":"next","href":"h"}]}}"#;
        let found = nasa_results(json);
        assert!(found.more);
        let [video] = &found.videos[..] else {
            panic!("one video")
        };
        assert_eq!(
            (&*video.title, &*video.info, &*video.key),
            ("Aurora", "2018", "A 1")
        );
        assert!(video.picture.ends_with("/A%201/A%201~medium.jpg"));

        let files = r#"["http://a/x~orig.mp4", "http://a/x y~large.mp4", "http://a/x.vtt"]"#;
        assert_eq!(nasa_pick(files).unwrap(), "https://a/x%20y~large.mp4");
        assert_eq!(nasa_pick("[]"), None);
    }

    #[test]
    fn downloads_are_recognized_by_their_name() {
        let video = Video {
            site: Site::MotionBgs,
            key: "7".into(),
            title: "A: B?".into(),
            picture: String::new(),
            info: String::new(),
        };
        let name = file_name(&video);
        assert_eq!(name, "A_ B_ [mbg-7].mp4");
        let path = PathBuf::from("C:\\v").join(&name);
        let files = [Path::new("C:\\v\\other.mp4"), &path];
        assert_eq!(downloaded(&video, files.into_iter()), Some(&*path));
        assert_eq!(title_of("A_ B_ [mbg-7]"), "A_ B_");
        assert_eq!(title_of("Holiday [2024"), "Holiday [2024");
        assert_eq!(title_of("[x]"), "[x]");
        assert_eq!(encode("a b&c/é"), "a%20b%26c%2F%C3%A9");
    }

    /// Needs the internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn the_sites_answer_and_a_download_arrives() {
        for (site, words) in [(Site::MotionBgs, ""), (Site::MotionBgs, "rain")] {
            assert!(!search(site, words, 1).unwrap().videos.is_empty());
        }
        assert!(search(Site::MotionBgs, "rain", 2).unwrap().videos.len() > 1);
        assert!(!search(Site::Nasa, "aurora", 1).unwrap().videos.is_empty());
        let dest = std::env::temp_dir().join(format!("frame-lite-{}.mp4", std::process::id()));
        let mut last = 0.0;
        load("https://motionbgs.com/dl/hd/3510", &dest, |p| last = p).unwrap();
        assert!(dest.metadata().unwrap().len() > 100_000 && last == 1.0);
        fs::remove_file(dest).unwrap();
        let aurora = &search(Site::Nasa, "aurora", 1).unwrap().videos[0];
        assert!(nasa_file(&aurora.key).unwrap().ends_with(".mp4"));
    }
}
