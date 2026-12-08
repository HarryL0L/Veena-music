//! Updates for the app itself: the newest build is the "nightly" release on
//! GitHub, replaced by every change to the main branch. Each build knows
//! the commit it was built from, so a different commit there is newer.

use std::io::{Read, Write};
use std::path::Path;

use serde::Deserialize;

use crate::UpdateError;
use crate::state::write_atomic;

/// Where the newest build is described.
pub const NIGHTLY_URL: &str =
    "https://api.github.com/repos/HarryL0L/Veena-music/releases/tags/nightly";

/// The largest download accepted (the app is about 25 MB).
const MAX_APP_BYTES: u64 = 300 * 1024 * 1024;
const MAX_RELEASE_BYTES: u64 = 1024 * 1024;

/// The newest build, as GitHub describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRelease {
    /// Full commit the build was made from.
    pub commit: String,
    /// The change it brought (the commit's first line).
    pub title: String,
    /// When it was published, as YYYY-MM-DD.
    pub date: String,
    /// The download for this device.
    pub download: Option<AppDownload>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppDownload {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Hex SHA-256 of the file, when GitHub gives one.
    pub sha256: Option<String>,
}

impl AppRelease {
    /// Whether this build is a different (so newer) one than `current`, the
    /// commit the running app was built from. Either may be shortened.
    pub fn is_newer_than(&self, current: &str) -> bool {
        let (a, b) = (self.commit.trim(), current.trim());
        !(a.is_empty() || b.is_empty() || a.starts_with(b) || b.starts_with(a))
    }
}

#[derive(Deserialize)]
struct Release {
    #[serde(default)]
    target_commitish: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Read GitHub's description of a release, picking the file named `asset`.
pub fn parse_release(json: &[u8], asset: &str) -> Result<AppRelease, UpdateError> {
    let release: Release =
        serde_json::from_slice(json).map_err(|e| UpdateError::BadManifest(e.to_string()))?;
    // The notes start "Built from abc1234." then the change's first line.
    let mut lines = release
        .body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let built = lines
        .next()
        .and_then(|l| l.strip_prefix("Built from "))
        .map(|l| l.trim_end_matches('.').to_owned());
    let title = lines
        .next()
        .filter(|l| !l.starts_with("- "))
        .unwrap_or_default()
        .to_owned();
    let hex = |s: &str| s.len() >= 7 && s.chars().all(|c| c.is_ascii_hexdigit());
    let commit = if hex(&release.target_commitish) {
        release.target_commitish
    } else {
        built.filter(|b| hex(b)).unwrap_or_default()
    };
    let download = release
        .assets
        .into_iter()
        .find(|a| a.name == asset)
        .map(|a| AppDownload {
            sha256: a
                .digest
                .and_then(|d| d.strip_prefix("sha256:").map(str::to_owned))
                .filter(|d| d.len() == 64),
            name: a.name,
            url: a.browser_download_url,
            size: a.size,
        });
    Ok(AppRelease {
        commit,
        title,
        date: release.published_at.chars().take(10).collect(),
        download,
    })
}

/// Ask GitHub for the newest build, with the file named `asset`.
pub fn check_app(asset: &str) -> Result<AppRelease, UpdateError> {
    let json = get(NIGHTLY_URL, MAX_RELEASE_BYTES, &mut |_| {})?;
    parse_release(&json, asset)
}

/// Download a build to `dest`, checking its hash when known. `progress`
/// hears the bytes received so far.
pub fn download_app(
    download: &AppDownload,
    dest: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<(), UpdateError> {
    if !download.url.starts_with("https://") {
        return Err(UpdateError::Network(format!(
            "only https is allowed: {}",
            download.url
        )));
    }
    if already_downloaded(download, dest) {
        progress(download.size);
        return Ok(());
    }
    let bytes = get(&download.url, MAX_APP_BYTES, progress)?;
    if download.size > 0 && bytes.len() as u64 != download.size {
        return Err(UpdateError::Network(format!(
            "the download is {} bytes, expected {}",
            bytes.len(),
            download.size
        )));
    }
    if let Some(expected) = &download.sha256 {
        let got = crate::sha256_hex(&bytes);
        if !got.eq_ignore_ascii_case(expected) {
            return Err(UpdateError::Network(format!(
                "the download does not match its hash ({got})"
            )));
        }
    }
    write_atomic(dest, &bytes)
}

/// Whether `dest` already holds this build (say, from an install that
/// failed or was cancelled). Only trusted when GitHub gave its hash.
fn already_downloaded(download: &AppDownload, dest: &Path) -> bool {
    let Some(expected) = &download.sha256 else {
        return false;
    };
    match std::fs::metadata(dest) {
        Ok(meta) if download.size == 0 || meta.len() == download.size => {}
        _ => return false,
    }
    std::fs::read(dest).is_ok_and(|bytes| crate::sha256_hex(&bytes).eq_ignore_ascii_case(expected))
}

fn get(url: &str, limit: u64, progress: &mut dyn FnMut(u64)) -> Result<Vec<u8>, UpdateError> {
    let mut response = veena_net::agent()
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| UpdateError::Network(format!("{url}: {e}")))?;
    let mut reader = response.body_mut().as_reader().take(limit + 1);
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| UpdateError::Network(format!("{url}: {e}")))?;
        if n == 0 {
            break;
        }
        bytes.write_all(&chunk[..n]).expect("writing to memory");
        if bytes.len() as u64 > limit {
            return Err(UpdateError::Network(format!(
                "{url} is larger than {limit} bytes"
            )));
        }
        progress(bytes.len() as u64);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "target_commitish": "82cc3cec332c194d547ead0e4a46778ff5da4c99",
        "published_at": "2026-12-08T12:23:37Z",
        "body": "Built from 82cc3ce.\n\nYour music shows music only, not voice recordings\n\n- **Phone:** veena-arm64.apk\n",
        "assets": [
            {"name": "veena-arm64.apk", "size": 23525053,
             "browser_download_url": "https://github.com/HarryL0L/Veena-music/releases/download/nightly/veena-arm64.apk",
             "digest": "sha256:5b6150f79c484c7a80103384d1432dff13979a5d5d684e0dbe522b11362a8204"},
            {"name": "veena-music-linux-x86_64.tar.gz", "size": 25066464,
             "browser_download_url": "https://github.com/HarryL0L/Veena-music/releases/download/nightly/veena-music-linux-x86_64.tar.gz"}
        ]
    }"#;

    #[test]
    fn reads_the_nightly_release() {
        let r = parse_release(RELEASE.as_bytes(), "veena-arm64.apk").unwrap();
        assert_eq!(r.commit, "82cc3cec332c194d547ead0e4a46778ff5da4c99");
        assert_eq!(r.title, "Your music shows music only, not voice recordings");
        assert_eq!(r.date, "2026-12-08");
        let d = r.download.as_ref().unwrap();
        assert_eq!(d.size, 23525053);
        assert_eq!(d.sha256.as_deref().unwrap().len(), 64);
        // No digest: no hash to check, but still a download.
        let linux = parse_release(RELEASE.as_bytes(), "veena-music-linux-x86_64.tar.gz").unwrap();
        assert_eq!(linux.download.unwrap().sha256, None);
        assert!(
            parse_release(RELEASE.as_bytes(), "other")
                .unwrap()
                .download
                .is_none()
        );
    }

    #[test]
    fn a_different_build_is_newer() {
        let r = parse_release(RELEASE.as_bytes(), "veena-arm64.apk").unwrap();
        assert!(!r.is_newer_than("82cc3cec332c194d547ead0e4a46778ff5da4c99"));
        assert!(!r.is_newer_than("82cc3ce"));
        assert!(r.is_newer_than("70a94d43cf42af6820ab2ccbb536886871bc7126"));
        // A build that doesn't know its commit can't tell.
        assert!(!r.is_newer_than(""));
    }

    #[test]
    fn the_commit_can_come_from_the_notes() {
        let json = RELEASE.replace("82cc3cec332c194d547ead0e4a46778ff5da4c99", "main");
        let r = parse_release(json.as_bytes(), "veena-arm64.apk").unwrap();
        assert_eq!(r.commit, "82cc3ce");
    }

    #[test]
    fn reuses_a_download_that_matches() {
        let dest = std::env::temp_dir().join(format!("veena-reuse-{}.apk", std::process::id()));
        std::fs::write(&dest, b"the new app").unwrap();
        let mut download = AppDownload {
            name: "veena-arm64.apk".into(),
            // Unreachable: a match must not touch the network.
            url: "https://127.0.0.1:9/veena-arm64.apk".into(),
            size: 11,
            sha256: Some(crate::sha256_hex(b"the new app")),
        };
        let mut heard = 0;
        download_app(&download, &dest, &mut |n| heard = n).unwrap();
        assert_eq!(heard, 11);

        // A file that doesn't match (or with no hash to check) is fetched again.
        download.sha256 = Some(crate::sha256_hex(b"an old app!"));
        assert!(!already_downloaded(&download, &dest));
        download.sha256 = None;
        assert!(!already_downloaded(&download, &dest));
        let _ = std::fs::remove_file(&dest);
    }
}

/// Against the real GitHub release: `cargo test -p veena-updater -- --ignored`.
#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore = "needs the network"]
    fn checks_and_downloads_the_real_nightly() {
        let release = check_app("veena-x86_64.apk").unwrap();
        assert_eq!(release.commit.len(), 40, "{release:?}");
        assert!(!release.title.is_empty());
        let download = release.download.unwrap();
        let dest = std::env::temp_dir().join(format!("veena-live-{}.apk", std::process::id()));
        let mut seen = 0;
        download_app(&download, &dest, &mut |n| seen = n).unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), download.size);
        assert_eq!(seen, download.size);
        std::fs::remove_file(dest).unwrap();
    }
}
