//! Updates from the app itself: the newest GitHub release of this platform (`desktop-v*` or
//! `android-v*` tags of the public repo) against the running version, and installing it.
//!
//! - Windows, installed (an uninstaller next to the exe): the release's `-setup.exe` runs silently
//!   (`windows/gyr.iss` starts the app again after a silent install) and the app exits.
//! - Windows, the portable exe: the new exe replaces this one (a running exe can be renamed, not
//!   overwritten) and starts; the old one is deleted at the next start ([`cleanup`]).
//! - Android: the APK goes to the system installer (`GyrUpdate.kt`), which asks to confirm.
//! - Linux x64, the pacman package: the release's `.pkg.tar.zst` goes to `pacman -U` through
//!   `pkexec` (the desktop asks for the password), then the app starts again.
//! - Linux x64, the portable binary: the new one takes its name and starts.
//! - Elsewhere: no asset to install, so the release page opens.
//!
//! Downloads are checked against the SHA-256 digest GitHub publishes for each asset.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

const RELEASES: &str = "https://api.github.com/repos/fpanizza1/gyr/releases?per_page=30";
const TAG_PREFIX: &str = if cfg!(target_os = "android") { "android-v" } else { "desktop-v" };
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// How often a running app looks again.
pub const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release's page (its notes).
    pub page: String,
    /// What this build installs from, if the release has one for it.
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lowercase hex, when GitHub gives one.
    pub sha256: Option<String>,
}

/// Where the sidebar's update card is at.
#[derive(Clone, Debug, Default)]
pub enum Update {
    #[default]
    None,
    Available(Release),
    /// Percent done.
    Downloading(Release, u8),
    /// Handed to the installer (Android: waiting for the user to confirm).
    Installing(Release),
    Failed(Release, String),
}

impl Update {
    pub fn release(&self) -> Option<&Release> {
        match self {
            Update::None => None,
            Update::Available(r) | Update::Downloading(r, _) | Update::Installing(r) | Update::Failed(r, _) => Some(r),
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self, Update::Downloading(..) | Update::Installing(_))
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent("gyr-updater")
        .build()
        .into()
}

/// `"0.4.1"` → `[0, 4, 1]`; `None` for anything else.
fn parse(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|p| p.parse().ok()).collect()
}

/// The newest release of this platform, if it is newer than this build.
pub fn check() -> Result<Option<Release>, String> {
    newer_than(CURRENT)
}

fn newer_than(current: &str) -> Result<Option<Release>, String> {
    let mut resp = agent().get(RELEASES).header("Accept", "application/vnd.github+json").call().map_err(|e| e.to_string())?;
    let list: Vec<GhRelease> = resp.body_mut().read_json().map_err(|e| e.to_string())?;
    let current = parse(current).unwrap_or_default();
    let newest = list
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let v = r.tag_name.strip_prefix(TAG_PREFIX)?.to_owned();
            Some((parse(&v)?, v, r))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    let Some((n, version, r)) = newest else { return Ok(None) };
    if n <= current {
        return Ok(None);
    }
    let asset = r.assets.into_iter().find(|a| wanted(&a.name)).map(|a| Asset {
        sha256: a.digest.and_then(|d| d.strip_prefix("sha256:").map(str::to_lowercase)),
        name: a.name,
        url: a.browser_download_url,
        size: a.size,
    });
    Ok(Some(Release { version, page: r.html_url, asset }))
}

/// Whether this build installs from an asset named `name`.
fn wanted(name: &str) -> bool {
    if cfg!(target_os = "android") {
        let abi = if cfg!(target_arch = "x86_64") { "x86_64" } else { "arm64" };
        name.starts_with("gyr-") && name.ends_with(".apk") && name.contains(abi)
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        name.starts_with("gyr-") && name.ends_with(".exe") && name.contains("windows-x64") && name.ends_with("-setup.exe") == installed()
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        name.starts_with("gyr-") && name.contains("linux-x64") && name.ends_with(".pkg.tar.zst") == installed()
    } else {
        false
    }
}

/// Whether this exe was installed, not run as the portable one. Windows: by the installer (its
/// uninstaller sits next to it). Linux: by the pacman package, which puts it in `/usr/bin`.
fn installed() -> bool {
    if cfg!(target_os = "linux") {
        return exe().is_some_and(|p| p == Path::new("/usr/bin/gyr"));
    }
    exe().and_then(|p| p.parent().map(|d| d.join("unins000.exe").is_file())).unwrap_or(false)
}

/// This program's file, as it was at start ([`cleanup`] asks first): once an update replaces it,
/// Linux reports the running one as `… (deleted)`.
fn exe() -> Option<PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()).clone()
}

/// Whether installing asks for the password (the pacman package).
pub fn asks_password() -> bool {
    cfg!(target_os = "linux") && installed()
}

/// Where downloads go.
fn download_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    return PathBuf::from(format!("/data/data/{}/cache/update", crate::config::ANDROID_PACKAGE));
    // Not /tmp, which every user can write to: pacman installs this file as root.
    #[cfg(target_os = "linux")]
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    {
        return cache.join("gyr").join("update");
    }
    #[cfg(not(target_os = "android"))]
    std::env::temp_dir().join("gyr-update")
}

fn sha256_of(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads `asset` (unless an earlier download of it is already there), reporting percent done.
pub fn download(asset: &Asset, mut progress: impl FnMut(u8)) -> Result<PathBuf, String> {
    if asks_password() && asset.sha256.is_none() {
        return Err("The release has no checksum to check it against".to_owned());
    }
    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't save the update: {e}"))?;
    let path = dir.join(&asset.name);
    if asset.sha256.is_some() && sha256_of(&path) == asset.sha256 {
        return Ok(path);
    }
    let part = dir.join(format!("{}.part", asset.name));
    let resp = agent().get(&asset.url).call().map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download failed: HTTP {}", resp.status().as_u16()));
    }
    let total = asset.size.max(1);
    let mut body = resp.into_body().into_reader();
    let mut out = std::fs::File::create(&part).map_err(|e| format!("Can't save the update: {e}"))?;
    let mut h = Sha256::new();
    let (mut done, mut shown) = (0u64, 0u8);
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = body.read(&mut buf).map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| format!("Can't save the update: {e}"))?;
        h.update(&buf[..n]);
        done += n as u64;
        let pct = (done * 100 / total).min(99) as u8;
        if pct != shown {
            shown = pct;
            progress(pct);
        }
    }
    drop(out);
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if asset.sha256.as_ref().is_some_and(|want| *want != got) || (asset.size > 0 && done != asset.size) {
        let _ = std::fs::remove_file(&part);
        return Err("The download was damaged; try again".to_owned());
    }
    let _ = std::fs::remove_file(&path);
    std::fs::rename(&part, &path).map_err(|e| format!("Can't save the update: {e}"))?;
    progress(100);
    Ok(path)
}

/// Starts installing the downloaded `path`. On Windows and Linux this ends the app once the new
/// version is on its way; on Android the system installer takes over (and replaces the running app).
pub fn install(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        crate::android::install(&path.to_string_lossy());
        Ok(())
    }
    #[cfg(windows)]
    {
        if installed() {
            // The installer closes nothing of ours: we exit first. (`CloseApplications` would
            // otherwise ask in silent mode too.)
            std::process::Command::new(path)
                .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/NOCANCEL"])
                .spawn()
                .map_err(|e| format!("Can't start the installer: {e}"))?;
        } else {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let old = exe.with_extension("exe.old");
            let _ = std::fs::remove_file(&old);
            // A running exe can be renamed, so the new one takes its name.
            let staged = exe.with_extension("exe.new");
            std::fs::copy(path, &staged).map_err(|e| format!("Can't replace Gyr here: {e}"))?;
            std::fs::rename(&exe, &old).map_err(|e| format!("Can't replace Gyr here: {e}"))?;
            if let Err(e) = std::fs::rename(&staged, &exe) {
                let _ = std::fs::rename(&old, &exe);
                return Err(format!("Can't replace Gyr here: {e}"));
            }
            std::process::Command::new(&exe).spawn().map_err(|e| format!("Can't start the new version: {e}"))?;
        }
        std::process::exit(0);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = exe().ok_or("Can't find Gyr's own file")?;
        if installed() {
            let out = std::process::Command::new("/usr/bin/pkexec")
                .args(["/usr/bin/pacman", "-U", "--noconfirm", "--"])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("Can't ask for the password (pkexec): {e}"))?;
            if !out.status.success() {
                return Err(pacman_error(out.status.code(), &String::from_utf8_lossy(&out.stderr)));
            }
        } else {
            let failed = |e: std::io::Error| format!("Can't replace Gyr here: {e}");
            // Staged next to it, so the rename swaps it in one step; the running one keeps its file.
            let staged = exe.with_file_name(".gyr.new");
            let swapped = std::fs::copy(path, &staged)
                .and_then(|_| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)))
                .and_then(|_| std::fs::rename(&staged, &exe));
            if let Err(e) = swapped {
                let _ = std::fs::remove_file(&staged);
                return Err(failed(e));
            }
        }
        std::process::Command::new(&exe).spawn().map_err(|e| format!("Updated, but can't restart: {e}"))?;
        std::process::exit(0);
    }
    #[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
    {
        let _ = path;
        Err("Updates install by hand here".to_owned())
    }
}

/// What to say when `pkexec pacman -U` fails: pkexec exits 126 when the password prompt is closed
/// and 127 when it can't ask or the password is wrong; otherwise pacman's own last words.
#[cfg(any(target_os = "linux", test))]
fn pacman_error(code: Option<i32>, stderr: &str) -> String {
    match code {
        Some(126) => "The password prompt was closed".to_owned(),
        Some(127) => "Not authorized to install the update".to_owned(),
        _ => match stderr.lines().map(str::trim).rfind(|l| !l.is_empty()) {
            Some(l) => format!("pacman: {}", l.strip_prefix("error: ").unwrap_or(l)),
            None => "pacman couldn't install the update".to_owned(),
        },
    }
}

/// At start: removes what an earlier update left (the replaced portable exe, old downloads).
pub fn cleanup() {
    let exe = exe();
    if cfg!(windows) {
        if let Some(exe) = exe {
            let _ = std::fs::remove_file(exe.with_extension("exe.old"));
        }
    }
    let _ = std::fs::remove_dir_all(download_dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(parse("0.10.0") > parse("0.9.3"));
        assert!(parse("1.0.0") > parse("0.99.99"));
        assert_eq!(parse("0.4.1"), Some(vec![0, 4, 1]));
        assert_eq!(parse("0.4.1-rc1"), None);
    }

    #[test]
    fn pacman_failures_read_plainly() {
        assert_eq!(pacman_error(Some(126), "Error executing command as another user"), "The password prompt was closed");
        assert_eq!(
            pacman_error(Some(1), "error: failed to prepare transaction\n:: installing glibc breaks x\n"),
            "pacman: :: installing glibc breaks x"
        );
        assert_eq!(pacman_error(Some(1), "error: no space\n\n"), "pacman: no space");
        assert_eq!(pacman_error(None, ""), "pacman couldn't install the update");
    }

    /// Replaces this test program with the live release and starts it: run a copy of it by hand.
    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "network; replaces its own file"]
    fn installs_a_release_over_itself() {
        let asset = newer_than("0.0.0").unwrap().expect("a release").asset.expect("an asset for this build");
        let path = download(&asset, |_| {}).unwrap();
        panic!("{:?}", install(&path));
    }

    /// Against the live repo: finds a release newer than 0.0.0 and downloads it, digest checked.
    #[test]
    #[ignore = "network"]
    fn finds_and_downloads_a_release() {
        let r = newer_than("0.0.0").unwrap().expect("a release");
        assert!(newer_than("999.0.0").unwrap().is_none());
        let asset = r.asset.expect("an asset for this build");
        assert!(asset.sha256.is_some());
        let mut last = 0;
        let path = download(&asset, |p| last = p).unwrap();
        assert_eq!(last, 100);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), asset.size);
        // Again: the file already there is reused.
        download(&asset, |_| panic!("downloaded twice")).unwrap();
        println!("{} {} {}", r.version, asset.name, path.display());
    }
}
