//! Updates from the GitHub releases.
//!
//! Runs in its own short-lived process: the player only starts it, so searching costs it nothing.
//! The downloaded setup then installs itself (`setup::install_update`), so every version brings its
//! own installation steps.

use std::fmt::Write;
use std::fs;
use std::process::Command;

use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use crate::{library, net};

const REPOSITORY: &str = "StrongeGurke/FrameLite";
const SETUP: &str = "frame-lite-setup.exe";

type Version = [u32; 3];

pub struct Release {
    version: Version,
    /// Lower-case hexadecimal digits.
    sha256: String,
}

impl Release {
    pub fn name(&self) -> String {
        let [major, minor, patch] = self.version;
        format!("{major}.{minor}.{patch}")
    }

    fn setup(&self) -> String {
        let name = self.name();
        format!("https://github.com/{REPOSITORY}/releases/download/v{name}/{SETUP}")
    }
}

/// The page that says what is new in a version.
pub fn notes(version: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/v{version}")
}

/// The newest release, if it is newer than this program.
pub fn newer() -> Result<Option<Release>, String> {
    let release = latest()?;
    let current = parse_version(env!("CARGO_PKG_VERSION"));
    Ok(Some(release).filter(|r| Some(r.version) > current))
}

/// Looks for a new version and installs it without any question or message.
pub fn install_quietly() {
    if let Ok(Some(release)) = newer() {
        let _ = install(&release, true);
    }
}

fn latest() -> Result<Release, String> {
    let api = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let json = net::file(&api).map_err(|e| format!("Could not ask GitHub. {e}"))?;
    parse_release(&String::from_utf8_lossy(&json))
        .ok_or_else(|| "GitHub sent an unexpected answer.".to_owned())
}

/// Downloads the setup and starts it. It ends this program and installs itself.
pub fn install(release: &Release, quiet: bool) -> Result<(), String> {
    let program = net::file(&release.setup()).map_err(|e| format!("Download failed. {e}"))?;
    if sha256(&program).as_ref() != Some(&release.sha256) {
        return Err("The file arrived damaged. Please try again.".to_owned());
    }
    let dir = library::update_dir();
    let file = dir.join(SETUP);
    let start = || {
        fs::create_dir_all(&dir)?;
        fs::write(&file, &program)?;
        Command::new(&file)
            .args(["--install-update", &release.name()])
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

pub fn sha256(data: &[u8]) -> Option<String> {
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
        let program = net::file(&release.setup()).unwrap();
        assert_eq!(sha256(&program), Some(release.sha256));
    }

    #[test]
    fn sha256_matches_the_standard() {
        assert_eq!(
            sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
