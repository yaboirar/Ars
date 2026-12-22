pub mod aac_parse;
mod aac_tables;
pub mod compat;
pub mod ffmpeg;
pub mod fs_safe;
pub mod install;
pub mod process;
pub mod recover;
pub mod sha256;
pub mod tracks;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Shown when FFmpeg cannot make sense of a file at all.
pub const CANNOT_OPEN: &str = "This video is damaged and can't be opened.";

#[derive(Clone, Debug)]
pub struct ThumbnailImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Attachment,
    Data,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub index: u32,
    pub kind: StreamKind,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub channels: Option<u32>,
    pub is_attached_pic: bool,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Clone, Debug)]
pub struct MediaProbe {
    pub path: PathBuf,
    pub format_name: String,
    pub duration_secs: Option<f64>,
    pub size_bytes: u64,
    pub start_time_secs: Option<f64>,
    pub streams: Vec<StreamInfo>,
    pub mp4_faststart: Option<bool>,
}

impl MediaProbe {
    #[cfg(test)]
    pub fn count(&self, kind: StreamKind) -> usize {
        self.streams.iter().filter(|s| s.kind == kind).count()
    }

    pub fn container_label(&self) -> String {
        if let Some(ext) = self.path.extension().and_then(|e| e.to_str())
            && !ext.is_empty()
        {
            return ext.to_uppercase();
        }
        self.format_name
            .split(',')
            .next()
            .unwrap_or("VIDEO")
            .to_uppercase()
    }

    /// The name says one kind of video, but the file is really another.
    pub fn has_wrong_extension(&self) -> bool {
        let Some(ext) = self.path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        // Not checked for the other names: a disc or an old recording can hold several kinds.
        let expected = match ext.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" | "mov" | "3gp" | "3g2" | "f4v" => "mp4",
            "mkv" | "webm" => "matroska",
            "avi" | "divx" => "avi",
            "flv" => "flv",
            "wmv" | "asf" => "asf",
            "ts" | "m2ts" | "mts" => "mpegts",
            "ogv" | "ogm" => "ogg",
            "mxf" => "mxf",
            _ => return false,
        };
        let format = self.format_name.to_ascii_lowercase();
        !format.is_empty() && !format.split(',').any(|name| name == expected)
    }

    /// Converting this file to `target` would only make a second copy of it.
    pub fn is_already(&self, target: TargetContainer) -> bool {
        let ext = self.path.extension().and_then(|e| e.to_str());
        ext.and_then(compat::container_for_ext) == Some(target) && !self.has_wrong_extension()
    }

    pub fn row_meta(&self) -> String {
        let mut parts = vec![self.container_label(), format_bytes(self.size_bytes)];
        if let Some(d) = self.duration_secs {
            parts.push(format_duration(d));
        }
        parts.join(", ")
    }

    pub fn resolution_label(&self) -> Option<String> {
        let v = self
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic)?;
        let (w, h) = (v.width?, v.height?);
        let label = match h {
            2160 => "4K".to_owned(),
            1440 => "1440p".to_owned(),
            1080 => "1080p".to_owned(),
            720 => "720p".to_owned(),
            480 => "480p".to_owned(),
            _ => format!("{w}×{h}"),
        };
        Some(label)
    }

    pub fn audio_summary(&self) -> String {
        self.track_summary(StreamKind::Audio)
    }

    pub fn subtitle_summary(&self) -> String {
        self.track_summary(StreamKind::Subtitle)
    }

    fn track_summary(&self, kind: StreamKind) -> String {
        let tracks: Vec<&StreamInfo> = self.streams.iter().filter(|s| s.kind == kind).collect();
        if tracks.is_empty() {
            return "None".into();
        }
        let langs: Vec<String> = tracks
            .iter()
            .filter_map(|s| s.language.as_deref())
            .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("und"))
            .map(language_display)
            .collect();
        if langs.len() == tracks.len() && langs.len() <= 3 {
            langs.join(", ")
        } else if tracks.len() == 1 {
            "1 track".into()
        } else {
            format!("{} tracks", tracks.len())
        }
    }
}

pub fn language_display(code: &str) -> String {
    match code.to_ascii_lowercase().as_str() {
        "jpn" | "ja" => "Japanese".into(),
        "eng" | "en" => "English".into(),
        "spa" | "es" => "Spanish".into(),
        "fre" | "fra" | "fr" => "French".into(),
        "ger" | "deu" | "de" => "German".into(),
        "rus" | "ru" => "Russian".into(),
        "kor" | "ko" => "Korean".into(),
        "chi" | "zho" | "zh" => "Chinese".into(),
        "por" | "pt" => "Portuguese".into(),
        "hin" | "hi" => "Hindi".into(),
        "ara" | "ar" => "Arabic".into(),
        "tur" | "tr" => "Turkish".into(),
        "cat" | "ca" => "Catalan".into(),
        "cze" | "ces" | "cs" => "Czech".into(),
        "dan" | "da" => "Danish".into(),
        "dut" | "nld" | "nl" => "Dutch".into(),
        "fin" | "fi" => "Finnish".into(),
        "gre" | "ell" | "el" => "Greek".into(),
        "heb" | "he" => "Hebrew".into(),
        "hun" | "hu" => "Hungarian".into(),
        "ita" | "it" => "Italian".into(),
        "ind" | "id" => "Indonesian".into(),
        "may" | "msa" | "ms" => "Malay".into(),
        "nor" | "nob" | "nno" | "no" => "Norwegian".into(),
        "pol" | "pl" => "Polish".into(),
        "rum" | "ron" | "ro" => "Romanian".into(),
        "swe" | "sv" => "Swedish".into(),
        "tha" | "th" => "Thai".into(),
        "ukr" | "uk" => "Ukrainian".into(),
        "vie" | "vi" => "Vietnamese".into(),
        "hrv" | "hr" => "Croatian".into(),
        "bul" | "bg" => "Bulgarian".into(),
        "slk" | "slo" | "sk" => "Slovak".into(),
        "slv" | "sl" => "Slovenian".into(),
        "srp" | "sr" => "Serbian".into(),
        "fil" | "tgl" | "tl" => "Filipino".into(),
        "est" | "et" => "Estonian".into(),
        "lav" | "lv" => "Latvian".into(),
        "lit" | "lt" => "Lithuanian".into(),
        "eus" | "baq" | "eu" => "Basque".into(),
        "glg" | "gl" => "Galician".into(),
        "ben" | "bn" => "Bengali".into(),
        "tam" | "ta" => "Tamil".into(),
        "tel" | "te" => "Telugu".into(),
        "urd" | "ur" => "Urdu".into(),
        "fas" | "per" | "fa" => "Persian".into(),
        other => other.to_uppercase(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetContainer {
    Mkv,
    Mp4,
    Mov,
    M4v,
    WebM,
    Avi,
    Flv,
    Wmv,
    Ts,
    M2ts,
    Mpg,
    Ogv,
    ThreeGp,
    Mxf,
}

impl TargetContainer {
    #[allow(dead_code)]
    pub const ALL: [Self; 14] = [
        Self::Mkv,
        Self::Mp4,
        Self::Mov,
        Self::M4v,
        Self::WebM,
        Self::Avi,
        Self::Flv,
        Self::Wmv,
        Self::Ts,
        Self::M2ts,
        Self::Mpg,
        Self::Ogv,
        Self::ThreeGp,
        Self::Mxf,
    ];

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::M4v => "m4v",
            Self::WebM => "webm",
            Self::Avi => "avi",
            Self::Flv => "flv",
            Self::Wmv => "wmv",
            Self::Ts => "ts",
            Self::M2ts => "m2ts",
            Self::Mpg => "mpg",
            Self::Ogv => "ogv",
            Self::ThreeGp => "3gp",
            Self::Mxf => "mxf",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mkv => "MKV",
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::M4v => "M4V",
            Self::WebM => "WebM",
            Self::Avi => "AVI",
            Self::Flv => "FLV",
            Self::Wmv => "WMV",
            Self::Ts => "TS",
            Self::M2ts => "M2TS",
            Self::Mpg => "MPG",
            Self::Ogv => "OGV",
            Self::ThreeGp => "3GP",
            Self::Mxf => "MXF",
        }
    }

    pub fn ffmpeg_muxer(self) -> &'static str {
        match self {
            Self::Mkv => "matroska",
            Self::Mp4 | Self::M4v => "mp4",
            Self::Mov => "mov",
            Self::WebM => "webm",
            Self::Avi => "avi",
            Self::Flv => "flv",
            Self::Wmv => "asf",
            Self::Ts | Self::M2ts => "mpegts",
            Self::Mpg => "mpeg",
            Self::Ogv => "ogg",
            Self::ThreeGp => "3gp",
            Self::Mxf => "mxf",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamAction {
    Copy,
    ConvertSubtitle(&'static str),
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AdvisorySeverity {
    Info,
    Warning,
    Loss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemuxAdvisory {
    pub severity: AdvisorySeverity,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct RemuxPlan {
    pub target: TargetContainer,
    pub output_path: PathBuf,
    pub stream_actions: Vec<(StreamInfo, StreamAction)>,
    pub advisories: Vec<RemuxAdvisory>,
    pub blocked: bool,
}

#[derive(Clone, Debug)]
pub struct RemuxRequest {
    pub source: PathBuf,
    pub plan: RemuxPlan,
    pub replace_original: bool,
    pub expected_duration_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct RemuxOutcome {
    pub output_path: PathBuf,
    #[allow(dead_code)]
    pub output_size_bytes: u64,
    pub original_trashed: bool,
    pub trash_warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMode {
    Quick,
    Deep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IssueSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub struct ScanIssue {
    pub severity: IssueSeverity,
    pub message: String,
    pub fixable: bool,
    #[allow(dead_code)]
    pub timestamp_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct ScanReport {
    #[allow(dead_code)]
    pub mode: ScanMode,
    pub probe: MediaProbe,
    pub issues: Vec<ScanIssue>,
    #[allow(dead_code)]
    pub decode_error_count: usize,
}

impl ScanReport {
    /// Something is wrong, and Fix can put it right.
    pub fn has_fixable_issues(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.fixable && i.severity != IssueSeverity::Info)
    }

    /// Fix has something to do, even if it is only an improvement.
    pub fn can_be_fixed(&self) -> bool {
        self.issues.iter().any(|i| i.fixable)
    }

    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Error)
    }

    pub fn has_warnings(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Warning)
    }
}

#[derive(Clone, Debug)]
pub struct FixRequest {
    pub source: PathBuf,
    pub replace_original: bool,
    pub expected_duration_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct FixOutcome {
    pub output_path: PathBuf,
    #[allow(dead_code)]
    pub output_size_bytes: u64,
    pub original_trashed: bool,
    pub trash_warning: Option<String>,
}

#[derive(Clone, Debug)]
pub struct JobProgress {
    pub fraction: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
}

#[derive(Clone, Debug)]
pub enum MediaError {
    Canceled,
    Failed(String),
}

impl MediaError {
    pub fn message(&self) -> &str {
        match self {
            Self::Canceled => "Canceled.",
            Self::Failed(msg) => msg.as_str(),
        }
    }
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// All media operations sit behind this trait so a pure-Rust backend (e.g. OxideAV)
/// can be plugged in later without rewriting the UI or job orchestration.
pub trait MediaBackend: Send + Sync {
    #[allow(dead_code)]
    fn name(&self) -> &'static str;

    fn probe(&self, path: &Path) -> Result<MediaProbe, MediaError>;

    fn remux(
        &self,
        req: &RemuxRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<RemuxOutcome, MediaError>;

    fn scan(
        &self,
        path: &Path,
        mode: ScanMode,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<ScanReport, MediaError>;

    fn fix(
        &self,
        req: &FixRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<FixOutcome, MediaError>;
}

pub fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".into();
    }
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
