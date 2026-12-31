//! Lightweight, privacy-friendly update checker for Ars.
//!
//! Queries GitHub Releases (`yaboirar/Ars`) on a background thread using the system `curl`
//! binary (zero extra HTTP crates). Auto-checks are throttled to once every 12 hours, can be
//! toggled off in Settings, and stay silent when offline.
use crate::APP_VERSION;
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

const RELEASES_API_URL: &str = "https://api.github.com/repos/yaboirar/Ars/releases/latest";
const RELEASES_WEB_PREFIX: &str = "https://github.com/yaboirar/Ars/";
const RELEASES_FALLBACK_URL: &str = "https://github.com/yaboirar/Ars/releases/latest";
const AUTO_CHECK_INTERVAL_SECS: u64 = 12 * 60 * 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatePrefs {
    pub auto_check: bool,
    pub last_checked_unix: u64,
    pub dismissed_version: Option<String>,
    pub latest_version: Option<String>,
    pub latest_url: Option<String>,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            last_checked_unix: 0,
            dismissed_version: None,
            latest_version: None,
            latest_url: None,
        }
    }
}

impl UpdatePrefs {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateNotice {
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Failed,
}

struct CheckReply {
    manual: bool,
    result: Result<Option<ReleaseInfo>, &'static str>,
}

pub struct UpdateState {
    prefs_path: PathBuf,
    pub prefs: UpdatePrefs,
    pub notice: UpdateNotice,
    rx: Option<mpsc::Receiver<CheckReply>>,
}

impl UpdateState {
    pub fn load(data_dir: &Path) -> Self {
        let prefs_path = data_dir.join("updates.json");
        let mut prefs = UpdatePrefs::load(&prefs_path);
        // Clear stale cached version once the user has upgraded past it.
        let notice = if let Some(ver) = &prefs.latest_version {
            if is_newer(ver, APP_VERSION) {
                let url = prefs
                    .latest_url
                    .clone()
                    .filter(|u| is_trusted_release_url(u))
                    .unwrap_or_else(|| RELEASES_FALLBACK_URL.to_owned());
                UpdateNotice::Available(ReleaseInfo {
                    version: ver.clone(),
                    url,
                })
            } else {
                prefs.latest_version = None;
                prefs.latest_url = None;
                prefs.dismissed_version = None;
                UpdateNotice::Idle
            }
        } else {
            UpdateNotice::Idle
        };
        Self {
            prefs_path,
            prefs,
            notice,
            rx: None,
        }
    }

    pub fn maybe_auto_check(&mut self, ctx: &Context) {
        if !self.prefs.auto_check || self.rx.is_some() {
            return;
        }
        let now = unix_now();
        if now.saturating_sub(self.prefs.last_checked_unix) < AUTO_CHECK_INTERVAL_SECS {
            return;
        }
        self.spawn_check(ctx, false);
    }

    pub fn check_now(&mut self, ctx: &Context) {
        if self.rx.is_some() {
            return;
        }
        self.notice = UpdateNotice::Checking;
        self.spawn_check(ctx, true);
    }

    pub fn set_auto_check(&mut self, enabled: bool) {
        if self.prefs.auto_check != enabled {
            self.prefs.auto_check = enabled;
            self.prefs.save(&self.prefs_path);
        }
    }

    pub fn dismiss_banner(&mut self) {
        if let UpdateNotice::Available(info) = &self.notice {
            self.prefs.dismissed_version = Some(info.version.clone());
            self.prefs.save(&self.prefs_path);
        }
    }

    pub fn banner_update(&self) -> Option<&ReleaseInfo> {
        let UpdateNotice::Available(info) = &self.notice else {
            return None;
        };
        if self.prefs.dismissed_version.as_deref() == Some(info.version.as_str()) {
            return None;
        }
        Some(info)
    }

    pub fn available_update(&self) -> Option<&ReleaseInfo> {
        match &self.notice {
            UpdateNotice::Available(info) => Some(info),
            _ => None,
        }
    }

    pub fn is_checking(&self) -> bool {
        self.rx.is_some()
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else {
            return;
        };
        match rx.try_recv() {
            Ok(reply) => {
                self.rx = None;
                self.prefs.last_checked_unix = unix_now();
                match reply.result {
                    Ok(Some(info)) if is_newer(&info.version, APP_VERSION) => {
                        if self.prefs.latest_version.as_deref() != Some(info.version.as_str()) {
                            self.prefs.dismissed_version = None;
                        }
                        if reply.manual {
                            self.prefs.dismissed_version = None;
                        }
                        self.prefs.latest_version = Some(info.version.clone());
                        self.prefs.latest_url = Some(info.url.clone());
                        self.notice = UpdateNotice::Available(info);
                    }
                    Ok(_) => {
                        self.prefs.latest_version = None;
                        self.prefs.latest_url = None;
                        self.prefs.dismissed_version = None;
                        self.notice = if reply.manual {
                            UpdateNotice::UpToDate
                        } else {
                            UpdateNotice::Idle
                        };
                    }
                    Err(_) => {
                        if reply.manual {
                            self.notice = UpdateNotice::Failed;
                        } else if matches!(self.notice, UpdateNotice::Checking) {
                            self.notice = UpdateNotice::Idle;
                        }
                    }
                }
                self.prefs.save(&self.prefs_path);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                if matches!(self.notice, UpdateNotice::Checking) {
                    self.notice = UpdateNotice::Idle;
                }
            }
        }
    }

    fn spawn_check(&mut self, ctx: &Context, manual: bool) {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let result = fetch_latest_release();
            let _ = tx.send(CheckReply { manual, result });
            repaint.request_repaint();
        });
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn curl_bin() -> PathBuf {
    #[cfg(windows)]
    {
        crate::media::process::windows_program("curl.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("curl")
    }
}

pub fn is_trusted_release_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with(RELEASES_WEB_PREFIX)
        || url.eq_ignore_ascii_case("https://github.com/yaboirar/Ars")
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

fn fetch_latest_release() -> Result<Option<ReleaseInfo>, &'static str> {
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "6",
        "--max-time",
        "10",
        "--max-filesize",
        "262144",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        &format!("User-Agent: Ars/{APP_VERSION}"),
        "--",
        RELEASES_API_URL,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|_| "curl failed")?;
    if !out.status.success() {
        return Err("request failed");
    }
    let body = std::str::from_utf8(&out.stdout).map_err(|_| "invalid utf-8")?;
    parse_release_json(body)
}

pub fn parse_release_json(json: &str) -> Result<Option<ReleaseInfo>, &'static str> {
    let rel: GithubRelease = serde_json::from_str(json).map_err(|_| "invalid json")?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let version = normalize_version(&rel.tag_name).ok_or("invalid version")?;
    let url = if is_trusted_release_url(&rel.html_url) {
        rel.html_url
    } else {
        RELEASES_FALLBACK_URL.to_owned()
    };
    Ok(Some(ReleaseInfo { version, url }))
}

/// Strips a leading `v`/`V` and validates a stable `major.minor[.patch]` version.
pub fn normalize_version(raw: &str) -> Option<String> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() || s.contains('-') {
        return None;
    }
    let (maj, min, pat) = parse_semver(s)?;
    Some(format!("{maj}.{min}.{pat}"))
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let cand_clean = candidate.trim().trim_start_matches(['v', 'V']);
    if cand_clean.contains('-') {
        return false;
    }
    match (parse_semver(cand_clean), parse_semver(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer("v0.0.4", "0.0.3"));
        assert!(is_newer("0.1.0", "0.0.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("v0.0.3", "0.0.3"));
        assert!(!is_newer("0.0.2", "0.0.3"));
        assert!(!is_newer("v0.0.4-rc1", "0.0.3"));
        assert_eq!(normalize_version("v0.0.4"), Some("0.0.4".into()));
        assert_eq!(normalize_version("0.2"), Some("0.2.0".into()));
        assert_eq!(normalize_version("v0.0.4-beta"), None);
    }

    #[test]
    fn release_json_rejects_drafts_and_untrusted_urls() {
        let stable = r#"{"tag_name":"v0.0.4","html_url":"https://github.com/yaboirar/Ars/releases/tag/v0.0.4","draft":false,"prerelease":false}"#;
        let info = parse_release_json(stable).unwrap().unwrap();
        assert_eq!(info.version, "0.0.4");
        assert_eq!(
            info.url,
            "https://github.com/yaboirar/Ars/releases/tag/v0.0.4"
        );

        let untrusted = r#"{"tag_name":"v0.0.4","html_url":"https://evil.example/ars","draft":false,"prerelease":false}"#;
        let info = parse_release_json(untrusted).unwrap().unwrap();
        assert_eq!(info.url, RELEASES_FALLBACK_URL);

        let draft = r#"{"tag_name":"v0.0.4","html_url":"https://github.com/yaboirar/Ars/releases/tag/v0.0.4","draft":true,"prerelease":false}"#;
        assert_eq!(parse_release_json(draft).unwrap(), None);

        let pre = r#"{"tag_name":"v0.0.4-rc1","html_url":"https://github.com/yaboirar/Ars/releases/tag/v0.0.4-rc1","draft":false,"prerelease":true}"#;
        assert_eq!(parse_release_json(pre).unwrap(), None);
    }
}
