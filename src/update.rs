//! The installed copy can check GitHub releases on demand in Settings.
//! With daily checks enabled it also checks at startup, at most once per
//! `CHECK_INTERVAL`. The **Update** button downloads that release, unpacks
//! the binary to a temporary folder, runs it with `--install` and continues in
//! the installed copy, like the Install button.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui;

const REPO: &str = "https://github.com/matz0r/iksplorer";
const TEMP_PREFIX: &str = "iksplorer-update-";
/// Release archives are a few MB; this only guards against a broken response.
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;
/// Minimum time between two automatic checks
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const PLATFORM: &str = "linux-x86_64";
const ARCHIVE: &str = "tar.gz";
const BINARY: &str = "iksplorer";

pub enum Msg {
    /// The latest release if newer, or an error if the check failed.
    Checked(Result<Option<semver::Version>, String>),
    /// The update was installed and the new copy has started
    Installed,
    Failed(String),
}

/// Check feedback for this session, independent of the daily preference.
#[derive(Default, Debug, PartialEq)]
pub enum CheckStatus {
    #[default]
    Idle,
    Checked,
    Failed(String),
}

/// Saved update state, in the config file (see [`crate::config`]). Only the
/// installed copy reads and writes it.
#[derive(Default, PartialEq, Debug)]
pub struct Settings {
    /// "Check for updates" toggle, off by default
    pub check: bool,
    /// Unix seconds of the last successful check
    pub last_check: u64,
    /// Newest release found by the last check, if newer than that program
    pub latest: Option<semver::Version>,
    pub status: CheckStatus,
}

const KEYS: [&str; 3] = ["update-check", "update-last-check", "update-latest"];

impl Settings {
    /// Where versions up to 0.1.2 kept these settings, on their own.
    fn old_file() -> Option<PathBuf> {
        crate::config::file().map(|f| f.with_file_name("update"))
    }

    /// Reads the settings; moves them from the old `update` file into the
    /// config file on first use.
    pub fn load() -> Self {
        let text = crate::config::read();
        if KEYS
            .iter()
            .any(|k| crate::config::value(&text, k).is_some())
        {
            return Self::parse(&text);
        }
        let Some(old) = Self::old_file().and_then(|f| std::fs::read_to_string(f).ok()) else {
            return Self::default();
        };
        let settings = Self::parse_old(&old);
        if crate::config::write(&KEYS, settings.lines()).is_ok()
            && let Some(file) = Self::old_file()
        {
            let _ = std::fs::remove_file(file);
        }
        settings
    }

    fn parse(text: &str) -> Self {
        use crate::config::value;
        Self {
            check: value(text, "update-check") == Some("yes"),
            last_check: value(text, "update-last-check")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            latest: value(text, "update-latest").and_then(|v| semver::Version::parse(v).ok()),
            ..Self::default()
        }
    }

    /// The old file: "check=1", "last_check=…", "latest=…".
    fn parse_old(text: &str) -> Self {
        let mut settings = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            match key.trim() {
                "check" => settings.check = value.trim() == "1",
                "last_check" => settings.last_check = value.trim().parse().unwrap_or(0),
                "latest" => settings.latest = semver::Version::parse(value.trim()).ok(),
                _ => {}
            }
        }
        settings
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("update-check = {}", if self.check { "yes" } else { "no" }),
            format!("update-last-check = {}", self.last_check),
        ];
        if let Some(latest) = &self.latest {
            lines.push(format!("update-latest = {latest}"));
        }
        lines
    }

    pub fn save(&self) {
        if let Err(e) = crate::config::write(&KEYS, self.lines()) {
            eprintln!("iksplorer: {e}");
        }
    }

    /// With daily checks off, only show a result requested in this session.
    pub fn has_result(&self) -> bool {
        self.status == CheckStatus::Checked || (self.check && self.last_check > 0)
    }

    /// The release the Update button offers
    pub fn offered(&self) -> Option<&semver::Version> {
        self.latest
            .as_ref()
            .filter(|v| self.has_result() && is_newer(v))
    }
}

/// Releases are only built for x86_64, and only the installed copy updates
/// itself: a download is updated by downloading again.
pub fn eligible() -> bool {
    cfg!(target_arch = "x86_64") && crate::install::is_installed_copy()
}

/// Seconds since the Unix epoch, for the stored time of the last check
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether the last successful check at `last` (Unix seconds) is old enough.
/// A last check in the future (clock changed) also counts as due.
pub fn due(last: u64, now: u64) -> bool {
    now < last || now - last >= CHECK_INTERVAL.as_secs()
}

/// Looks for a newer release in the background.
pub fn check(ctx: &egui::Context) -> Receiver<Msg> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        remove_leftovers();
        let result = latest().map(|version| is_newer(&version).then_some(version));
        let _ = tx.send(Msg::Checked(result));
        ctx.request_repaint();
    });
    rx
}

/// Downloads and installs `version` in the background, then starts the
/// installed copy at the folder `open`.
pub fn install(ctx: &egui::Context, version: semver::Version, open: PathBuf) -> Receiver<Msg> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let result = download_and_install(&version)
            .and_then(|()| crate::install::installed_exe())
            .and_then(|target| crate::install::launch(&target, &open));
        let _ = tx.send(match result {
            Ok(()) => Msg::Installed,
            Err(e) => Msg::Failed(e),
        });
        ctx.request_repaint();
    });
    rx
}

/// `iksplorer --update`: installs the latest release if it is newer than this
/// program. Returns the installed version, or None when up to date.
pub fn update_now() -> Result<Option<semver::Version>, String> {
    let version = latest()?;
    if !is_newer(&version) {
        return Ok(None);
    }
    download_and_install(&version)?;
    Ok(Some(version))
}

fn agent(timeout: Duration, follow_redirects: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(concat!("iksplorer/", env!("CARGO_PKG_VERSION")));
    let config = if follow_redirects {
        config
    } else {
        config.max_redirects(0).max_redirects_will_error(false)
    };
    config.build().into()
}

/// GitHub redirects /releases/latest to /releases/tag/<tag>. Reading the
/// redirect avoids the rate-limited API and any JSON parsing.
fn latest() -> Result<semver::Version, String> {
    let response = agent(Duration::from_secs(10), false)
        .get(format!("{REPO}/releases/latest"))
        .call()
        .map_err(|e| e.to_string())?;
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or("GitHub did not name the latest release")?;
    parse_tag_url(location).ok_or_else(|| format!("unexpected release address {location}"))
}

fn parse_tag_url(url: &str) -> Option<semver::Version> {
    let tag = url.rsplit_once("/releases/tag/")?.1;
    semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

pub fn is_newer(version: &semver::Version) -> bool {
    *version > semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap()
}

fn asset_url(version: &semver::Version) -> String {
    format!("{REPO}/releases/download/v{version}/iksplorer-{version}-{PLATFORM}.{ARCHIVE}")
}

fn download(version: &semver::Version) -> Result<Vec<u8>, String> {
    let mut response = agent(Duration::from_secs(120), true)
        .get(asset_url(version))
        .call()
        .map_err(|e| format!("Can't download version {version}: {e}"))?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()
        .map_err(|e| format!("Download interrupted: {e}"))
}

fn download_and_install(version: &semver::Version) -> Result<(), String> {
    let archive = download(version)?;
    // A fresh folder per attempt; create_dir fails instead of reusing a
    // folder someone else prepared.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}-{nonce}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let result = unpack_and_install(&archive, &dir, version);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn unpack_and_install(archive: &[u8], dir: &Path, version: &semver::Version) -> Result<(), String> {
    let exe = dir.join(BINARY);
    unpack(archive, &exe)?;

    // Make sure the download is the announced version before it replaces
    // anything.
    let output = Command::new(&exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Can't start the downloaded program: {e}"))?;
    let reported = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || reported.trim() != version.to_string() {
        return Err(format!(
            "The download reports version {:?} instead of {version}",
            reported.trim()
        ));
    }

    let output = Command::new(&exe)
        .arg("--install")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Can't start the installer: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    let message = message.lines().last().unwrap_or("Installation failed");
    Err(message
        .strip_prefix("iksplorer: ")
        .unwrap_or(message)
        .into())
}

fn unpack(archive: &[u8], exe: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().map_err(|e| format!("Broken archive: {e}"))? {
        let mut entry = entry.map_err(|e| format!("Broken archive: {e}"))?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if entry.header().entry_type().is_file() && path.file_name() == Some(BINARY.as_ref()) {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .open(exe)
                .map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("Broken archive: {e}"))?;
            return Ok(());
        }
    }
    Err(format!("{BINARY} is missing from the download"))
}

/// Folders of earlier updates that could not be cleaned up.
fn remove_leftovers() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let own = format!("{TEMP_PREFIX}{}-", std::process::id());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(TEMP_PREFIX) && !name.starts_with(&own) {
            // Fails harmlessly for other users' folders
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_redirect() {
        assert_eq!(
            parse_tag_url("https://github.com/matz0r/iksplorer/releases/tag/v0.3.0"),
            Some(semver::Version::new(0, 3, 0))
        );
        assert_eq!(
            parse_tag_url("https://github.com/matz0r/iksplorer/releases"),
            None
        );
        assert_eq!(
            parse_tag_url("https://github.com/x/releases/tag/nightly"),
            None
        );
    }

    #[test]
    fn names_release_asset() {
        let url = asset_url(&semver::Version::new(1, 2, 3));
        assert!(url.ends_with(&format!("/v1.2.3/iksplorer-1.2.3-{PLATFORM}.{ARCHIVE}")));
    }

    #[test]
    fn checks_once_per_interval() {
        let day = CHECK_INTERVAL.as_secs();
        assert!(due(0, 1_000_000));
        assert!(!due(1_000_000, 1_000_000));
        assert!(!due(1_000_000, 1_000_000 + day - 1));
        assert!(due(1_000_000, 1_000_000 + day));
        assert!(due(1_000_000 + 60, 1_000_000));
    }

    #[test]
    fn only_newer_versions_are_updates() {
        let current = semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        assert!(!is_newer(&current));
        assert!(is_newer(&semver::Version::new(current.major + 1, 0, 0)));
    }

    #[test]
    fn manual_check_offers_update_without_enabling_daily_checks() {
        let version = semver::Version::new(99, 0, 0);
        let settings = Settings {
            last_check: 1_700_000_000,
            latest: Some(version.clone()),
            status: CheckStatus::Checked,
            ..Settings::default()
        };
        assert_eq!(settings.offered(), Some(&version));
        let next_start = Settings::parse(&settings.lines().join("\n"));
        assert!(!next_start.check);
        assert!(!next_start.has_result());
        assert_eq!(next_start.offered(), None);
    }

    #[test]
    fn manual_check_can_report_up_to_date() {
        let mut settings = Settings::default();
        assert!(!settings.has_result());
        settings.status = CheckStatus::Checked;
        assert!(settings.has_result());
        assert_eq!(settings.offered(), None);
        settings.status = CheckStatus::Failed("offline".into());
        assert!(!settings.has_result());
    }

    #[test]
    fn settings_round_trip() {
        let settings = Settings {
            check: true,
            last_check: 1_700_000_000,
            latest: Some(semver::Version::new(9, 1, 0)),
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&settings.lines().join("\n")), settings);
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(
            Settings::parse("update-check = no\nupdate-latest =\n"),
            Settings::default()
        );
        assert_eq!(
            Settings::parse_old("check=1\nlast_check=1700000000\nlatest=0.1.2\n"),
            Settings {
                check: true,
                last_check: 1_700_000_000,
                latest: Some(semver::Version::new(0, 1, 2)),
                ..Settings::default()
            }
        );
    }

    /// Talks to GitHub: `cargo test -- --ignored`. Installs nothing.
    #[test]
    #[ignore]
    fn downloads_latest_release() {
        let version = latest().unwrap();
        let archive = download(&version).unwrap();
        let dir =
            std::env::temp_dir().join(format!("iksplorer-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(BINARY);
        unpack(&archive, &exe).unwrap();
        let output = Command::new(&exe).arg("--version").output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            version.to_string()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
