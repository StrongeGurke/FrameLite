//! Updates from the GitHub releases.
//!
//! Runs in its own short-lived process: the player only starts it, so searching costs it nothing.
//! The downloaded setup then installs itself (`setup::install_update`), so every version brings its
//! own installation steps.

use std::ffi::c_void;
use std::fmt::Write;
use std::fs;
use std::process::Command;

use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

use crate::{library, ui};

const API: PCWSTR = w!("api.github.com");
const DOWNLOADS: PCWSTR = w!("github.com");
const REPOSITORY: &str = "StrongeGurke/FrameLite";
const SETUP: &str = "frame-lite-setup.exe";
/// Without an answer for this long, the attempt is over.
const TIMEOUT_MS: i32 = 15_000;
/// Many times the real size; only stops an endless answer.
const SIZE_LIMIT: usize = 32 << 20;

type Version = [u32; 3];

struct Release {
    version: Version,
    /// Lower-case hexadecimal digits.
    sha256: String,
}

/// Looks for a new version and installs it. `quiet`: without asking and without any message.
pub fn check(quiet: bool) {
    let say = |text: &str| {
        if !quiet {
            ui::message(None, text, &["OK"]);
        }
    };
    let current = env!("CARGO_PKG_VERSION");
    let release = match latest() {
        Ok(release) => release,
        Err(e) => {
            return say(&format!(
                "Could not check for updates.\n\nPlease check your internet connection and try \
                 again later.\n\n{e}"
            ));
        }
    };
    if Some(release.version) <= parse_version(current) {
        return say(&format!(
            "FrameLite is up to date.\n\nInstalled version: {current}"
        ));
    }
    let version = version_text(release.version);
    let question = format!(
        "FrameLite {version} is available. You have {current}.\n\nInstalling it takes a few seconds \
         and keeps your settings."
    );
    if !quiet && !ui::message(None, &question, &["&Install", "Later"]) {
        return;
    }
    if let Err(e) = download(&release, &version, quiet) {
        say(&format!("The update could not be downloaded.\n\n{e}"));
    }
}

fn latest() -> std::result::Result<Release, String> {
    let json = get(API, &format!("/repos/{REPOSITORY}/releases/latest"))?;
    parse_release(&String::from_utf8_lossy(&json))
        .ok_or_else(|| "GitHub sent an unexpected answer.".to_owned())
}

fn download(release: &Release, version: &str, quiet: bool) -> std::result::Result<(), String> {
    let path = format!("/{REPOSITORY}/releases/download/v{version}/{SETUP}");
    let program = get(DOWNLOADS, &path)?;
    if sha256(&program).as_ref() != Some(&release.sha256) {
        return Err("The file arrived damaged.".to_owned());
    }
    let dir = library::update_dir();
    let file = dir.join(SETUP);
    let start = || {
        fs::create_dir_all(&dir)?;
        fs::write(&file, &program)?;
        Command::new(&file)
            .args(["--install-update", version])
            .args(quiet.then_some("--quiet"))
            .current_dir(std::env::temp_dir())
            .spawn()
    };
    start().map(drop).map_err(|e| e.to_string())
}

/// "v1.2.3" or "1.2.3"; anything else is not one of our releases.
fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn version_text([major, minor, patch]: Version) -> String {
    format!("{major}.{minor}.{patch}")
}

fn parse_release(json: &str) -> Option<Release> {
    let texts = library::json_texts(json);
    let tag = texts.iter().find(|t| t.depth == 1 && t.key == "tag_name")?;
    // { "assets": [ { "name": …, "digest": "sha256:…" } ] }
    let setup = texts
        .iter()
        .find(|t| t.depth == 3 && t.key == "name" && t.value == SETUP)?;
    let digest = texts
        .iter()
        .find(|t| t.object == setup.object && t.key == "digest")?;
    Some(Release {
        version: parse_version(&tag.value)?,
        sha256: digest.value.strip_prefix("sha256:")?.to_lowercase(),
    })
}

fn sha256(data: &[u8]) -> Option<String> {
    let mut hash = [0; 32];
    // SAFETY: both buffers live through the call and have the right size.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) };
    status.is_ok().then(|| {
        hash.iter().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
    })
}

struct Handle(*mut c_void);

impl Handle {
    /// Must be called right after the function that returned `raw`.
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a valid handle that only we own.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Loads a file over HTTPS. WinHTTP checks the certificate, uses the proxy settings of Windows and
/// follows redirects, but never to an unencrypted address.
fn get(host: PCWSTR, path: &str) -> std::result::Result<Vec<u8>, String> {
    let (status, body) = request(host, path).map_err(|e| {
        let code = e.code().0 & 0xffff;
        format!("Connection error {code}")
    })?;
    match status {
        200 => Ok(body),
        _ => Err(format!("GitHub answered with error {status}.")),
    }
}

fn request(host: PCWSTR, path: &str) -> Result<(u32, Vec<u8>)> {
    const HTTPS: u16 = 443;
    // SAFETY: all texts and buffers live through the calls; the handles close in reverse order.
    unsafe {
        let none = PCWSTR::null();
        let session = Handle::new(WinHttpOpen(
            w!("FrameLite"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            none,
            none,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)?;
        let connection = Handle::new(WinHttpConnect(session.0, host, HTTPS, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &HSTRING::from(path),
            none,
            none,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;

        let mut status = 0u32;
        let mut size = size_of_val(&status) as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            none,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;

        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 << 10];
        while body.len() < SIZE_LIMIT {
            let mut read = 0;
            let room = buffer.len() as u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), room, &mut read)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok((status, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("v0.10.2"), Some([0, 10, 2]));
        assert!(parse_version("0.10.0") > parse_version("v0.9.9"));
        for wrong in ["", "v1.2", "1.2.3.4", "1.2.3-beta", "v1.2.x", "../../x"] {
            assert_eq!(parse_version(wrong), None, "{wrong}");
        }
        assert!(parse_version(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn the_release_answer_is_understood() {
        // Other files and the description must not be mistaken for the setup.
        let json = r#"{ "author": { "login": "x", "name": "frame-lite-setup.exe" },
            "tag_name": "v1.2.3", "name": "FrameLite 1.2.3",
            "assets": [
                { "name": "other.zip", "uploader": { "login": "x" }, "digest": "sha256:00" },
                { "digest": "sha256:ABCD", "uploader": { "digest": "sha256:11" },
                  "name": "frame-lite-setup.exe", "size": 5 } ],
            "body": "\"digest\":\"sha256:22\", \"tag_name\":\"v9.9.9\"" }"#;
        let release = parse_release(json).unwrap();
        assert_eq!(release.version, [1, 2, 3]);
        assert_eq!(release.sha256, "abcd");
        assert!(parse_release(&json.replace("\"digest\"", "\"x\"")).is_none());
        assert!(parse_release("<html>error</html>").is_none());
        assert!(parse_release("").is_none());
    }

    /// Needs the internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn the_latest_release_can_be_downloaded() {
        let release = latest().unwrap();
        let version = version_text(release.version);
        let path = format!("/{REPOSITORY}/releases/download/v{version}/{SETUP}");
        assert_eq!(
            sha256(&get(DOWNLOADS, &path).unwrap()),
            Some(release.sha256)
        );
        assert!(get(API, "/repos/StrongeGurke/does-not-exist").is_err());
    }

    #[test]
    fn sha256_matches_the_standard() {
        assert_eq!(
            sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
