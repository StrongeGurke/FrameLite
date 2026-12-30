//! YouTube, through yt-dlp.
//!
//! Neither yt-dlp nor Deno, which it needs for YouTube, is part of FrameLite. Both are downloaded
//! from their releases on GitHub when the user asks for it, and checked against the SHA-256 sums
//! published there.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::online::{self, Found, Site, Video};
use crate::{library, net, update};

const PAGE: u32 = 30;
/// YouTube changes often; an old yt-dlp stops working.
const OUTDATED: Duration = Duration::from_secs(7 * 24 * 3600);

const YTDLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const DENO: &str = "https://github.com/denoland/deno/releases/latest/download";
/// Longer videos are no wallpapers and take gigabytes; many on YouTube run for ten hours.
const LONGEST: u32 = 3600;
/// YouTube's own search filter for videos of a few minutes, encoded as its address wants it.
const SHORT_ONLY: &str = "EgIYAQ%253D%253D";
const DENO_ZIP: &str = "deno-x86_64-pc-windows-msvc.zip";

fn tools() -> PathBuf {
    library::tools_dir()
}

fn program() -> PathBuf {
    tools().join("yt-dlp.exe")
}

fn runtime() -> PathBuf {
    tools().join("deno.exe")
}

pub fn ready() -> bool {
    program().is_file() && runtime().is_file()
}

/// Downloads what is missing.
pub fn setup() -> Result<(), String> {
    fs::create_dir_all(tools()).map_err(|e| e.to_string())?;
    if !program().is_file() {
        fetch_program()?;
    }
    if !runtime().is_file() {
        fetch_runtime()?;
    }
    Ok(())
}

/// Loads a release file and compares it with the published sum.
fn verified(url: &str, sums: &str, name: Option<&str>) -> Result<Vec<u8>, String> {
    let sums = net::file(sums).map_err(|e| format!("Download failed. {e}"))?;
    let expected = sum_of(&String::from_utf8_lossy(&sums), name)
        .ok_or("GitHub sent an unexpected list of checksums.")?;
    let data = net::file(url).map_err(|e| format!("Download failed. {e}"))?;
    if update::sha256(&data) != Some(expected) {
        return Err("The file arrived damaged. Please try again.".to_owned());
    }
    Ok(data)
}

/// The sum in the line that ends with `name`, or the only sum in the text.
fn sum_of(text: &str, name: Option<&str>) -> Option<String> {
    let lines = text.lines().filter(|line| {
        name.is_none_or(|name| {
            line.split_whitespace()
                .last()
                .is_some_and(|last| last.trim_start_matches('*') == name)
        })
    });
    let mut words = lines.flat_map(str::split_whitespace);
    let sum = words.find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Some(sum.to_ascii_lowercase())
}

fn fetch_program() -> Result<(), String> {
    let data = verified(
        &format!("{YTDLP}/yt-dlp.exe"),
        &format!("{YTDLP}/SHA2-256SUMS"),
        Some("yt-dlp.exe"),
    )?;
    let new = tools().join("yt-dlp.new");
    fs::write(&new, data)
        .and_then(|()| fs::rename(&new, program()))
        .map_err(|e| format!("yt-dlp could not be saved. {e}"))
}

fn fetch_runtime() -> Result<(), String> {
    let data = verified(
        &format!("{DENO}/{DENO_ZIP}"),
        &format!("{DENO}/{DENO_ZIP}.sha256sum"),
        None,
    )?;
    let zip = tools().join(DENO_ZIP);
    fs::write(&zip, data).map_err(|e| format!("Deno could not be saved. {e}"))?;
    // Windows brings a tar that reads ZIP files.
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let status = Command::new(Path::new(&system).join("System32\\tar.exe"))
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(tools())
        .creation_flags(CREATE_NO_WINDOW.0)
        .status();
    let _ = fs::remove_file(zip);
    match status {
        Ok(status) if status.success() && runtime().is_file() => Ok(()),
        _ => Err("Deno could not be unpacked.".to_owned()),
    }
}

/// Replaces an old yt-dlp. If that fails, the old one stays.
fn keep_fresh() {
    let age = program().metadata().and_then(|m| m.modified());
    let old = age.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > OUTDATED));
    if old {
        let _ = fetch_program();
    }
}

fn command() -> Command {
    let mut command = Command::new(program());
    command
        .args(["--ignore-config", "--encoding", "utf-8", "--no-js-runtimes"])
        .arg("--js-runtimes")
        .arg(format!("deno:{}", runtime().display()))
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Runs yt-dlp and hands every line of its output to `line`.
fn run(mut command: Command, mut line: impl FnMut(&str)) -> Result<(), String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("yt-dlp could not be started. {e}"))?;
    let errors = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut text = Vec::new();
            let _ = pipe.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        })
    });
    if let Some(pipe) = child.stdout.take() {
        for text in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
            line(String::from_utf8_lossy(&text).trim_end());
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let errors = errors.and_then(|t| t.join().ok()).unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(explain(&errors))
    }
}

/// yt-dlp's messages are long; say what matters.
fn explain(errors: &str) -> String {
    if errors.contains("not a bot") {
        return "YouTube asks for a sign-in. Try again later or without a VPN.".to_owned();
    }
    let error = errors.lines().rev().find(|l| l.starts_with("ERROR:"));
    let error = error.map_or("yt-dlp stopped with an error.", |l| l[6..].trim());
    error.chars().take(160).collect()
}

fn is_link(words: &str) -> bool {
    words.starts_with("https://") && !words.contains(char::is_whitespace)
}

/// Searches YouTube, or looks up a pasted address of any site yt-dlp knows.
pub fn search(words: &str, page: u32) -> Result<Found, String> {
    keep_fresh();
    let words = words.trim();
    let link = is_link(words);
    let mut command = command();
    command.args([
        "--flat-playlist",
        "--print",
        "%(id)s\t%(duration)s\t%(title)s",
    ]);
    let (first, last) = ((page - 1) * PAGE + 1, page * PAGE);
    if link {
        command.args(["--no-playlist", "--", words]);
    } else {
        command.arg("-I").arg(format!("{first}:{last}"));
        command.args(["--", &search_url(words)]);
    }
    let mut videos = Vec::new();
    let mut count = 0;
    run(command, |line| {
        if let Some(video) = parse(line, link.then_some(words)) {
            count += 1;
            // Without a length it is a live stream, which cannot be downloaded.
            if link || !video.info.is_empty() {
                videos.push(video);
            }
        }
    })?;
    let more = !link && count == PAGE;
    Ok(Found { videos, more })
}

fn search_url(words: &str) -> String {
    let words = if words.is_empty() { "4k" } else { words };
    let words = online::encode(&format!("{words} live wallpaper"));
    format!("https://www.youtube.com/results?search_query={words}&sp={SHORT_ONLY}")
}

/// `id <tab> seconds <tab> title`
fn parse(line: &str, link: Option<&str>) -> Option<Video> {
    let mut parts = line.splitn(3, '\t');
    let (id, seconds, title) = (parts.next()?, parts.next()?, parts.next()?);
    let youtube =
        id.len() == 11 && link.is_none_or(|l| l.contains("youtu")) && !id.contains(['/', '.', ' ']);
    let length = seconds.parse::<f64>().ok().map(|s| {
        let s = s as u64;
        if s >= 3600 {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    });
    Some(Video {
        site: Site::YouTube,
        key: match link {
            Some(link) if !youtube => link.to_owned(),
            _ => id.to_owned(),
        },
        title: title.to_owned(),
        picture: if youtube {
            format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
        } else {
            String::new()
        },
        info: length.unwrap_or_default(),
    })
}

/// Sound is kept only if ffmpeg is installed: joining it with the picture needs it.
fn formats(height: u32, ffmpeg: bool) -> String {
    let best = format!("bv*[vcodec^=avc1][height<={height}]");
    let sound = if ffmpeg {
        format!("{best}+ba[acodec^=mp4a]/")
    } else {
        String::new()
    };
    format!("{sound}{best}/bv*[vcodec^=avc1]/b[vcodec^=avc1]/b[ext=mp4]/b")
}

fn has_ffmpeg() -> bool {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths).any(|dir| dir.join("ffmpeg.exe").is_file())
}

pub fn download(
    key: &str,
    folder: &Path,
    height: u32,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf, String> {
    keep_fresh();
    let url = if is_link(key) {
        key.to_owned()
    } else {
        format!("https://www.youtube.com/watch?v={key}")
    };
    let mut command = command();
    command
        .args(["--no-playlist", "--match-filters"])
        .arg(format!("!is_live & duration<=?{LONGEST}"))
        .args(["--newline", "--progress", "--progress-template"])
        .arg("download:P %(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s")
        .args(["-f", &formats(height, has_ffmpeg())])
        .args(["--windows-filenames", "-o", "%(title).80B [%(id)s].%(ext)s", "-P"])
        .arg(folder)
        .args(["--print", "after_move:F %(filepath)s", "--no-simulate", "--", &url]);
    let mut file = None;
    run(command, |line| {
        if let Some(path) = line.strip_prefix("F ") {
            file = Some(PathBuf::from(path));
        } else if let Some(done) = done_of(line) {
            progress(done);
        }
    })?;
    file.filter(|f| f.is_file())
        .ok_or_else(|| "Live streams and videos over an hour cannot be downloaded.".to_owned())
}

/// `P downloaded total`
fn done_of(line: &str) -> Option<f32> {
    let (done, total) = line.strip_prefix("P ")?.split_once(' ')?;
    let done = done.parse::<f64>().ok()?;
    let total = total.parse::<f64>().ok().filter(|&t| t > 0.0)?;
    Some((done / total).min(1.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_files_of_both_kinds_are_read() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let list = format!("{a}  yt-dlp.exe_more\n{b} *yt-dlp.exe\n");
        assert_eq!(sum_of(&list, Some("yt-dlp.exe")), Some("b".repeat(64)));
        let table = format!("\r\nAlgorithm : SHA256\r\nHash      : {b}\r\nPath : C:\\x.zip\r\n");
        assert_eq!(sum_of(&table, None), Some("b".repeat(64)));
        assert_eq!(sum_of("Not Found", None), None);
    }

    #[test]
    fn output_lines_are_understood() {
        let video = parse("9OZ1n06C6So\t3725.0\tRain\tand more", None).unwrap();
        assert_eq!(video.key, "9OZ1n06C6So");
        assert_eq!(video.info, "1:02:05");
        assert_eq!(video.title, "Rain\tand more");
        assert!(video.picture.contains("/vi/9OZ1n06C6So/"));
        let other = parse("clip\tNA\tClip", Some("https://a.b/clip.mp4")).unwrap();
        assert_eq!((&*other.key, &*other.picture), ("https://a.b/clip.mp4", ""));
        assert!(parse("WARNING: something", None).is_none());

        assert_eq!(done_of("P 50 200"), Some(0.25));
        assert_eq!(done_of("P 50 NA"), None);
        assert!(formats(1080, false).starts_with("bv*[vcodec^=avc1][height<=1080]/"));
        assert!(formats(1080, true).contains("+ba"));
        assert!(!formats(1080, false).contains("+ba"));
        assert!(is_link("https://youtu.be/x") && !is_link("https rain") && !is_link("--exec x"));
        assert!(explain("ERROR: Sign in to confirm you're not a bot").contains("sign-in"));
        assert_eq!(explain("WARNING: a\nERROR: no video"), "no video");
    }

    /// Needs the internet and downloads about 60 MB: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn the_tools_can_be_installed_and_search_youtube() {
        setup().unwrap();
        assert!(ready());
        assert!(!search("rain", 1).unwrap().videos.is_empty());
        // A link to a file: YouTube itself refuses some internet addresses.
        let link = "https://motionbgs.com/media/3510/rainy-forest.960x540.mp4";
        let mut last = 0.0;
        let file = download(link, &std::env::temp_dir(), 1080, |p| last = p).unwrap();
        assert!(file.metadata().unwrap().len() > 100_000 && last == 1.0);
        fs::remove_file(file).unwrap();
    }
}
