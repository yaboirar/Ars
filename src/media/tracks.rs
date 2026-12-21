use super::ffmpeg::{
    FfmpegBackend, ffmpeg_file_arg, map_proc_err, parse_progress_secs, summarize_stderr,
};
use super::fs_safe;
use super::process::run_command_cancelable;
use super::{JobProgress, MediaError, MediaProbe, StreamKind, TargetContainer, language_display};
use crate::engine;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TrackFilter {
    #[default]
    KeepAll,
    KeepPreferredOnly,
    RemoveAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MetadataStrip {
    #[default]
    Keep,
    CleanTags,
    StripAll,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalSub {
    pub path: PathBuf,
    pub language: Option<String>,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackEntry {
    pub stream_index: u32,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub channels: Option<u32>,
    pub keep: bool,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Clone, Debug, Default)]
pub struct BatchTrackRules {
    pub preferred_audio_lang: Option<String>,
    pub audio_filter: TrackFilter,
    pub preferred_sub_lang: Option<String>,
    pub sub_filter: TrackFilter,
    pub auto_pair_subs: bool,
    pub strip_subtitle_styling: bool,
    pub subtitle_shift_ms: i64,
    pub metadata_strip: MetadataStrip,
}

#[derive(Clone, Debug)]
pub struct TrackEditPlan {
    pub source: PathBuf,
    pub audio: Vec<TrackEntry>,
    pub subtitles: Vec<TrackEntry>,
    pub external_subs: Vec<ExternalSub>,
    pub strip_subtitle_styling: bool,
    pub subtitle_shift_ms: i64,
    pub metadata_strip: MetadataStrip,
    pub replace_original: bool,
    pub expected_duration_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct TrackOutcome {
    pub output_path: PathBuf,
    #[allow(dead_code)]
    pub output_size_bytes: u64,
    pub original_trashed: bool,
    pub trash_warning: Option<String>,
}

pub const COMMON_LANGUAGES: [(&str, &str); 13] = [
    ("eng", "English"),
    ("jpn", "Japanese"),
    ("spa", "Spanish"),
    ("fre", "French"),
    ("ger", "German"),
    ("rus", "Russian"),
    ("kor", "Korean"),
    ("chi", "Chinese"),
    ("por", "Portuguese"),
    ("hin", "Hindi"),
    ("ara", "Arabic"),
    ("tur", "Turkish"),
    ("ind", "Indonesian"),
];

pub fn normalize_lang(code: &str) -> Option<&'static str> {
    match code.trim().to_ascii_lowercase().as_str() {
        "eng" | "en" | "english" => Some("eng"),
        "jpn" | "ja" | "jp" | "japanese" => Some("jpn"),
        "spa" | "es" | "spanish" => Some("spa"),
        "fre" | "fra" | "fr" | "french" => Some("fre"),
        "ger" | "deu" | "de" | "german" => Some("ger"),
        "rus" | "ru" | "russian" => Some("rus"),
        "kor" | "ko" | "kr" | "korean" => Some("kor"),
        "chi" | "zho" | "zh" | "chs" | "cht" | "chinese" => Some("chi"),
        "por" | "pt" | "pt-br" | "ptbr" | "portuguese" => Some("por"),
        "hin" | "hi" | "hindi" => Some("hin"),
        "ara" | "ar" | "arabic" => Some("ara"),
        "tur" | "tr" | "turkish" => Some("tur"),
        "ind" | "id" | "indonesian" => Some("ind"),
        _ => None,
    }
}

pub fn lang_matches(track_lang: Option<&str>, target: &str) -> bool {
    let Some(raw) = track_lang else {
        return false;
    };
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean == "und" {
        return false;
    }
    match (normalize_lang(&clean), normalize_lang(target)) {
        (Some(a), Some(b)) => a == b,
        _ => clean == target.trim().to_ascii_lowercase(),
    }
}

pub fn is_bitmap_subtitle(codec: &str) -> bool {
    matches!(
        codec.trim().to_ascii_lowercase().as_str(),
        "hdmv_pgs_subtitle"
            | "pgssub"
            | "dvd_subtitle"
            | "dvdsub"
            | "vobsub"
            | "xsub"
            | "dvb_subtitle"
            | "dvbsub"
    )
}

pub fn is_subtitle_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "srt" | "ass" | "ssa" | "vtt"
            )
        })
}

pub fn tracks_from_probe(probe: &MediaProbe) -> (Vec<TrackEntry>, Vec<TrackEntry>) {
    let mut audio = Vec::new();
    let mut subs = Vec::new();
    for s in &probe.streams {
        let entry = TrackEntry {
            stream_index: s.index,
            codec: s.codec.clone(),
            language: s.language.clone(),
            title: s.title.clone(),
            channels: s.channels,
            keep: true,
            is_default: s.is_default,
            is_forced: s.is_forced,
        };
        match s.kind {
            StreamKind::Audio => audio.push(entry),
            StreamKind::Subtitle => subs.push(entry),
            _ => {}
        }
    }
    (audio, subs)
}

#[cfg(test)]
pub fn list_dir_subtitles(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(engine::extended_path(dir)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !is_subtitle_file(&path) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(engine::extended_path(&path)) else {
            continue;
        };
        if meta.file_type().is_file() && !engine::is_reparse_or_symlink(&path, &meta) {
            out.push(path);
        }
    }
    out
}

pub fn find_matching_external_subs_in_list(
    video_path: &Path,
    sub_files: &[PathBuf],
) -> Vec<ExternalSub> {
    let Some(stem) = video_path.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_ascii_lowercase();
    let mut out = Vec::new();
    for path in sub_files {
        let Some(sub_stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let sub_lower = sub_stem.to_ascii_lowercase();
        let language = if sub_lower == stem_lower {
            None
        } else if let Some(rest) = sub_lower.strip_prefix(&stem_lower)
            && let Some(suffix) = rest
                .strip_prefix('.')
                .or_else(|| rest.strip_prefix('_'))
                .or_else(|| rest.strip_prefix('-'))
        {
            // Ignore multi-segment unrelated filenames; accept e.g. `.en`, `.eng`, `.en.forced`.
            let lang_token = suffix.split('.').next().unwrap_or(suffix);
            if let Some(norm) = normalize_lang(lang_token) {
                Some(norm.to_owned())
            } else if suffix.eq_ignore_ascii_case("forced")
                || suffix.eq_ignore_ascii_case("sdh")
                || suffix.eq_ignore_ascii_case("cc")
            {
                None
            } else {
                continue;
            }
        } else {
            continue;
        };
        out.push(ExternalSub {
            path: path.clone(),
            language,
            is_default: false,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
pub fn find_matching_external_subs(video_path: &Path) -> Vec<ExternalSub> {
    let Some(parent) = video_path.parent() else {
        return Vec::new();
    };
    let subs = list_dir_subtitles(parent);
    find_matching_external_subs_in_list(video_path, &subs)
}

pub fn apply_batch_rules_with_nearby(
    audio: &mut [TrackEntry],
    subtitles: &mut [TrackEntry],
    external_subs: &mut Vec<ExternalSub>,
    rules: &BatchTrackRules,
    nearby_subs: &[ExternalSub],
) {
    if rules.auto_pair_subs && rules.sub_filter != TrackFilter::RemoveAll {
        let mut seen: HashSet<String> =
            external_subs.iter().map(|s| engine::key(&s.path)).collect();
        for found in nearby_subs {
            let k = engine::key(&found.path);
            if seen.insert(k) {
                external_subs.push(found.clone());
            }
        }
    }

    // Audio filter & ordering.
    match rules.audio_filter {
        TrackFilter::KeepAll => {
            for t in audio.iter_mut() {
                t.keep = true;
            }
        }
        TrackFilter::RemoveAll => {
            for t in audio.iter_mut() {
                t.keep = false;
                t.is_default = false;
            }
        }
        TrackFilter::KeepPreferredOnly => {
            if let Some(pref) = rules.preferred_audio_lang.as_deref() {
                let has_match = audio
                    .iter()
                    .any(|t| lang_matches(t.language.as_deref(), pref));
                if has_match {
                    for t in audio.iter_mut() {
                        t.keep = lang_matches(t.language.as_deref(), pref);
                    }
                } else {
                    for t in audio.iter_mut() {
                        t.keep = true;
                    }
                }
            }
        }
    }

    if let Some(pref) = rules.preferred_audio_lang.as_deref() {
        audio.sort_by_key(|t| !lang_matches(t.language.as_deref(), pref));
        if let Some(pos) = audio
            .iter()
            .position(|t| t.keep && lang_matches(t.language.as_deref(), pref))
        {
            for (i, t) in audio.iter_mut().enumerate() {
                t.is_default = i == pos;
            }
        }
    }

    // Subtitle filter & ordering.
    match rules.sub_filter {
        TrackFilter::KeepAll => {
            for t in subtitles.iter_mut() {
                t.keep = true;
            }
        }
        TrackFilter::RemoveAll => {
            for t in subtitles.iter_mut() {
                t.keep = false;
                t.is_default = false;
            }
            external_subs.clear();
        }
        TrackFilter::KeepPreferredOnly => {
            if let Some(pref) = rules.preferred_sub_lang.as_deref()
                && pref != "none"
            {
                let has_emb = subtitles
                    .iter()
                    .any(|t| lang_matches(t.language.as_deref(), pref));
                let has_ext = external_subs
                    .iter()
                    .any(|s| lang_matches(s.language.as_deref(), pref));
                if has_emb || has_ext {
                    for t in subtitles.iter_mut() {
                        t.keep = lang_matches(t.language.as_deref(), pref);
                    }
                    external_subs.retain(|s| lang_matches(s.language.as_deref(), pref));
                } else {
                    for t in subtitles.iter_mut() {
                        t.keep = true;
                    }
                }
            }
        }
    }

    if let Some(pref) = rules.preferred_sub_lang.as_deref() {
        if pref == "none" {
            for t in subtitles.iter_mut() {
                t.is_default = false;
            }
            for s in external_subs.iter_mut() {
                s.is_default = false;
            }
        } else {
            subtitles.sort_by_key(|t| !lang_matches(t.language.as_deref(), pref));
            if let Some(pos) = subtitles
                .iter()
                .position(|t| t.keep && lang_matches(t.language.as_deref(), pref))
            {
                for (i, t) in subtitles.iter_mut().enumerate() {
                    t.is_default = i == pos;
                }
                for s in external_subs.iter_mut() {
                    s.is_default = false;
                }
            } else if let Some(pos) = external_subs
                .iter()
                .position(|s| lang_matches(s.language.as_deref(), pref))
            {
                for t in subtitles.iter_mut() {
                    t.is_default = false;
                }
                for (i, s) in external_subs.iter_mut().enumerate() {
                    s.is_default = i == pos;
                }
            }
        }
    }
}

pub fn track_label(entry: &TrackEntry, fallback_idx: usize) -> String {
    let lang_label = entry
        .language
        .as_deref()
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("und"))
        .map(language_display);
    let title_trim = entry
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let title_replaces_lang = match (&lang_label, title_trim) {
        (Some(lang), Some(title)) => {
            let lang_low = lang.to_ascii_lowercase();
            let title_low = title.to_ascii_lowercase();
            title_low == lang_low || title_low.starts_with(&lang_low)
        }
        _ => false,
    };

    let mut parts = Vec::new();
    if title_replaces_lang {
        if let Some(title) = title_trim {
            parts.push(title.to_owned());
        }
    } else if let Some(lang) = lang_label {
        parts.push(lang);
    } else {
        parts.push(format!("Track {}", fallback_idx + 1));
    }
    if let Some(ch) = entry.channels {
        let ch_name = match ch {
            1 => "Mono".to_owned(),
            2 => "Stereo".to_owned(),
            6 => "5.1".to_owned(),
            8 => "7.1".to_owned(),
            n => format!("{n} ch"),
        };
        parts.push(ch_name);
    }
    if !title_replaces_lang && let Some(title) = title_trim {
        parts.push(title.to_owned());
    }
    parts.join(" · ")
}

fn target_ext_and_muxer(source: &Path) -> (String, &'static str, bool) {
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv")
        .to_ascii_lowercase();
    let container = match ext.as_str() {
        "mp4" => TargetContainer::Mp4,
        "m4v" => TargetContainer::M4v,
        "mov" => TargetContainer::Mov,
        "3gp" => TargetContainer::ThreeGp,
        "webm" => TargetContainer::WebM,
        "avi" => TargetContainer::Avi,
        "flv" => TargetContainer::Flv,
        "wmv" => TargetContainer::Wmv,
        "ts" => TargetContainer::Ts,
        "m2ts" => TargetContainer::M2ts,
        "mpg" | "mpeg" => TargetContainer::Mpg,
        "ogv" => TargetContainer::Ogv,
        "mxf" => TargetContainer::Mxf,
        _ => TargetContainer::Mkv,
    };
    let is_mp4_family = matches!(
        container,
        TargetContainer::Mp4
            | TargetContainer::M4v
            | TargetContainer::Mov
            | TargetContainer::ThreeGp
    );
    (
        container.ext().to_owned(),
        container.ffmpeg_muxer(),
        is_mp4_family,
    )
}

fn sanitize_language_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("und") {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .take(16)
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty()
        || clean.eq_ignore_ascii_case("und")
        || !clean.bytes().any(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(clean)
}

fn disposition_flag(is_default: bool, is_forced: bool) -> &'static str {
    match (is_default, is_forced) {
        (true, true) => "default+forced",
        (true, false) => "default",
        (false, true) => "forced",
        (false, false) => "0",
    }
}

pub fn apply_tracks(
    backend: &FfmpegBackend,
    plan: &TrackEditPlan,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(JobProgress),
) -> Result<TrackOutcome, MediaError> {
    let parent = plan
        .source
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
    let source_size = std::fs::symlink_metadata(engine::extended_path(&plan.source))
        .map_err(|e| MediaError::Failed(e.to_string()))?
        .len();
    fs_safe::check_free_space(parent, fs_safe::required_space_for(source_size))
        .map_err(MediaError::Failed)?;

    let (target_ext, muxer, is_mp4_family) = target_ext_and_muxer(&plan.source);
    let temp =
        fs_safe::create_sibling_temp_path(parent, &target_ext).map_err(MediaError::Failed)?;
    let final_output = if plan.replace_original {
        plan.source.clone()
    } else {
        fs_safe::non_colliding_output_path(&plan.source, &target_ext, "edited")
            .map_err(MediaError::Failed)?
    };

    let kept_audio: Vec<&TrackEntry> = plan.audio.iter().filter(|t| t.keep).collect();
    let kept_subs: Vec<&TrackEntry> = plan
        .subtitles
        .iter()
        .filter(|t| t.keep && !(is_mp4_family && is_bitmap_subtitle(&t.codec)))
        .collect();

    let mut args = vec![
        OsString::from("-nostdin"),
        OsString::from("-y"),
        OsString::from("-xerror"),
        OsString::from("-v"),
        OsString::from("error"),
        OsString::from("-progress"),
        OsString::from("pipe:1"),
        OsString::from("-stats_period"),
        OsString::from("0.2"),
    ];
    super::ffmpeg::push_input_whitelists(&mut args);
    args.push(OsString::from("-i"));
    args.push(ffmpeg_file_arg(&plan.source));

    let mut next_input: usize = 1;
    let shift_secs = (plan.subtitle_shift_ms as f64) / 1000.0;
    let sub_src_input = if plan.subtitle_shift_ms != 0 && !kept_subs.is_empty() {
        args.push(OsString::from("-itsoffset"));
        args.push(OsString::from(format!("{shift_secs:.3}")));
        super::ffmpeg::push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&plan.source));
        let idx = next_input;
        next_input += 1;
        idx
    } else {
        0
    };

    let mut ext_inputs = Vec::with_capacity(plan.external_subs.len());
    for ext_sub in &plan.external_subs {
        if plan.subtitle_shift_ms != 0 {
            args.push(OsString::from("-itsoffset"));
            args.push(OsString::from(format!("{shift_secs:.3}")));
        }
        super::ffmpeg::push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&ext_sub.path));
        ext_inputs.push(next_input);
        next_input += 1;
    }

    // Map video streams untouched.
    args.push(OsString::from("-map"));
    args.push(OsString::from("0:v?"));

    // Map kept audio streams in the user's chosen order.
    for a in &kept_audio {
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!("0:{}", a.stream_index)));
    }

    // Map kept embedded subtitles in the user's chosen order.
    for s in &kept_subs {
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!(
            "{sub_src_input}:{}",
            s.stream_index
        )));
    }

    // Map added external subtitle files.
    for inp in &ext_inputs {
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!("{inp}:0")));
    }

    // Preserve attachments (fonts) inside MKV so styled subtitles keep rendering.
    if target_ext == "mkv" {
        args.push(OsString::from("-map"));
        args.push(OsString::from("0:t?"));
    }
    // Preserve telemetry/timecode data streams (e.g. gpmd, tmcd) unless stripping all metadata.
    let keep_data_streams = plan.metadata_strip != MetadataStrip::StripAll
        && matches!(
            target_ext.as_str(),
            "mp4" | "mov" | "m4v" | "mkv" | "ts" | "m2ts" | "mxf"
        );
    if keep_data_streams {
        args.push(OsString::from("-map"));
        args.push(OsString::from("0:d?"));
    }

    // Metadata stripping rules.
    match plan.metadata_strip {
        MetadataStrip::Keep => {}
        MetadataStrip::CleanTags => {
            args.push(OsString::from("-map_metadata"));
            args.push(OsString::from("-1"));
            args.push(OsString::from("-map_chapters"));
            args.push(OsString::from("0"));
        }
        MetadataStrip::StripAll => {
            args.push(OsString::from("-map_metadata"));
            args.push(OsString::from("-1"));
            args.push(OsString::from("-map_chapters"));
            args.push(OsString::from("-1"));
        }
    }

    // Zero video & audio re-encoding.
    args.push(OsString::from("-c:v"));
    args.push(OsString::from("copy"));
    args.push(OsString::from("-c:a"));
    args.push(OsString::from("copy"));
    if target_ext == "mkv" {
        args.push(OsString::from("-c:t"));
        args.push(OsString::from("copy"));
    }
    if keep_data_streams {
        args.push(OsString::from("-c:d"));
        args.push(OsString::from("copy"));
    }

    let total_subs = kept_subs.len() + plan.external_subs.len();
    if total_subs > 0 {
        for (i, s) in kept_subs.iter().enumerate() {
            let codec = if is_mp4_family {
                "mov_text"
            } else if plan.strip_subtitle_styling && !is_bitmap_subtitle(&s.codec) {
                "srt"
            } else {
                "copy"
            };
            args.push(OsString::from(format!("-c:s:{i}")));
            args.push(OsString::from(codec));
        }
        for (j, ext_sub) in plan.external_subs.iter().enumerate() {
            let i = kept_subs.len() + j;
            let is_srt = ext_sub
                .path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("srt"));
            let codec = if is_mp4_family {
                "mov_text"
            } else if plan.strip_subtitle_styling && !is_srt {
                "srt"
            } else {
                "copy"
            };
            args.push(OsString::from(format!("-c:s:{i}")));
            args.push(OsString::from(codec));
        }
    }

    // Explicit audio dispositions & optional tag cleanup.
    for (i, a) in kept_audio.iter().enumerate() {
        args.push(OsString::from(format!("-disposition:a:{i}")));
        args.push(OsString::from(disposition_flag(a.is_default, a.is_forced)));
        if plan.metadata_strip != MetadataStrip::Keep {
            args.push(OsString::from(format!("-metadata:s:a:{i}")));
            args.push(OsString::from("title="));
            if let Some(lang) = a.language.as_deref().and_then(sanitize_language_tag) {
                args.push(OsString::from(format!("-metadata:s:a:{i}")));
                args.push(OsString::from(format!("language={lang}")));
            }
        }
    }

    // Explicit subtitle dispositions & metadata.
    for (i, s) in kept_subs.iter().enumerate() {
        args.push(OsString::from(format!("-disposition:s:{i}")));
        args.push(OsString::from(disposition_flag(s.is_default, s.is_forced)));
        if plan.metadata_strip != MetadataStrip::Keep {
            args.push(OsString::from(format!("-metadata:s:s:{i}")));
            args.push(OsString::from("title="));
            if let Some(lang) = s.language.as_deref().and_then(sanitize_language_tag) {
                args.push(OsString::from(format!("-metadata:s:s:{i}")));
                args.push(OsString::from(format!("language={lang}")));
            }
        }
    }
    for (j, ext_sub) in plan.external_subs.iter().enumerate() {
        let i = kept_subs.len() + j;
        args.push(OsString::from(format!("-disposition:s:{i}")));
        args.push(OsString::from(disposition_flag(ext_sub.is_default, false)));
        if let Some(lang) = ext_sub.language.as_deref().and_then(sanitize_language_tag) {
            args.push(OsString::from(format!("-metadata:s:s:{i}")));
            args.push(OsString::from(format!("language={lang}")));
        }
    }

    if is_mp4_family {
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
        if kept_audio
            .iter()
            .any(|a| matches!(a.codec.to_ascii_lowercase().as_str(), "flac" | "opus"))
        {
            args.push(OsString::from("-strict"));
            args.push(OsString::from("-2"));
        }
    }

    args.push(OsString::from("-f"));
    args.push(OsString::from(muxer));
    args.push(ffmpeg_file_arg(&temp));

    on_progress(JobProgress {
        fraction: Some(0.0),
        speed: None,
        status: "Updating tracks…".into(),
    });

    let expected = plan.expected_duration_secs;
    let mut last_speed: Option<String> = None;
    let mut cb = |line: &str| {
        if let Some(spd) = line.strip_prefix("speed=") {
            let s = spd.trim();
            if !s.is_empty() && s != "N/A" {
                last_speed = Some(s.to_owned());
            }
        } else if let Some(t) = parse_progress_secs(line) {
            let frac = expected
                .filter(|d| *d > 0.1)
                .map(|d| (t / d).clamp(0.0, 0.99) as f32);
            on_progress(JobProgress {
                fraction: frac,
                speed: last_speed.clone(),
                status: format!("Saving ({})", super::format_duration(t)),
            });
        }
    };

    let proc_res = run_command_cancelable(&backend.paths.ffmpeg, &args, cancel, Some(&mut cb));
    let out = match proc_res {
        Ok(out) => out,
        Err(e) => {
            let _ = std::fs::remove_file(engine::extended_path(&temp));
            return Err(map_proc_err(e));
        }
    };
    if !out.success {
        let _ = std::fs::remove_file(engine::extended_path(&temp));
        return Err(MediaError::Failed(summarize_stderr(&out.stderr)));
    }

    on_progress(JobProgress {
        fraction: Some(0.99),
        speed: last_speed,
        status: "Verifying output…".into(),
    });

    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = std::fs::remove_file(engine::extended_path(&temp));
        return Err(MediaError::Canceled);
    }
    let expected_out = super::ffmpeg::ExpectedOutput {
        duration_secs: expected,
        min_video: 0,
        min_audio: kept_audio.len(),
        min_subtitles: kept_subs.len() + plan.external_subs.len(),
        min_size_if_no_duration: None,
    };
    let mut out_size = 0u64;
    let (output_path, original_trashed, trash_warning) = fs_safe::finalize_media_output_cancelable(
        &temp,
        &plan.source,
        &final_output,
        plan.replace_original,
        cancel,
        |p| {
            let probed = backend.verify_output(p, &expected_out, cancel)?;
            out_size = probed.size_bytes;
            Ok(())
        },
    )
    .map_err(|e| {
        if e == "Canceled." {
            MediaError::Canceled
        } else {
            MediaError::Failed(e)
        }
    })?;

    // MP4/MOV cannot hold picture-based subtitles; say so instead of dropping them silently.
    let skipped_bitmap = plan
        .subtitles
        .iter()
        .filter(|t| t.keep && is_mp4_family && is_bitmap_subtitle(&t.codec))
        .count();
    let trash_warning = if skipped_bitmap > 0 {
        let note = format!(
            "Done. {skipped_bitmap} picture subtitle track(s) were left out because this format cannot store them."
        );
        Some(match trash_warning {
            Some(w) => format!("{note} {w}"),
            None => note,
        })
    } else {
        trash_warning
    };

    Ok(TrackOutcome {
        output_path,
        output_size_bytes: out_size,
        original_trashed,
        trash_warning,
    })
}

fn extracted_ext(codec: &str, strip_styling: bool) -> (&'static str, &'static str) {
    let lc = codec.trim().to_ascii_lowercase();
    if strip_styling && !is_bitmap_subtitle(&lc) {
        return ("srt", "srt");
    }
    match lc.as_str() {
        "ass" | "ssa" => ("ass", "copy"),
        "webvtt" | "vtt" => ("vtt", "copy"),
        "subrip" | "srt" => ("srt", "copy"),
        "mov_text" | "text" => ("srt", "srt"),
        "hdmv_pgs_subtitle" | "pgssub" => ("sup", "copy"),
        "dvd_subtitle" | "dvdsub" | "vobsub" => ("mkv", "copy"),
        _ => ("srt", "srt"),
    }
}

fn non_colliding_sub_path(
    parent: &Path,
    stem: &str,
    tag: &str,
    ext: &str,
) -> Result<PathBuf, String> {
    let first = parent.join(format!("{stem}.{tag}.{ext}"));
    if std::fs::symlink_metadata(engine::extended_path(&first)).is_err() {
        return Ok(first);
    }
    for n in 2..10_000u32 {
        let candidate = parent.join(format!("{stem}.{tag} ({n}).{ext}"));
        if std::fs::symlink_metadata(engine::extended_path(&candidate)).is_err() {
            return Ok(candidate);
        }
    }
    Err("Too many subtitle files with the same name in this folder.".into())
}

pub fn extract_subtitles(
    backend: &FfmpegBackend,
    source: &Path,
    entries: &[TrackEntry],
    strip_styling: bool,
    shift_ms: i64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(JobProgress),
) -> Result<Vec<PathBuf>, MediaError> {
    let parent = source
        .parent()
        .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
    let stem = source
        .file_stem()
        .ok_or_else(|| MediaError::Failed("Invalid source filename.".into()))?
        .to_string_lossy()
        .into_owned();
    let targets: Vec<(usize, &TrackEntry)> =
        entries.iter().enumerate().filter(|(_, e)| e.keep).collect();
    if targets.is_empty() {
        return Err(MediaError::Failed(
            "No subtitle tracks selected to extract.".into(),
        ));
    }

    let mut saved = Vec::new();
    let shift_secs = (shift_ms as f64) / 1000.0;
    for (pos, (idx, entry)) in targets.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(MediaError::Canceled);
        }
        let (ext, sub_codec) = extracted_ext(&entry.codec, strip_styling);
        let tag = entry
            .language
            .as_deref()
            .and_then(sanitize_language_tag)
            .map(|l| format!("{l}_{}", idx + 1))
            .unwrap_or_else(|| format!("track{}", idx + 1));
        let dest = non_colliding_sub_path(parent, &stem, &tag, ext).map_err(MediaError::Failed)?;
        let temp = fs_safe::create_sibling_temp_path(parent, ext).map_err(MediaError::Failed)?;

        on_progress(JobProgress {
            fraction: Some(pos as f32 / targets.len() as f32),
            speed: None,
            status: format!("Extracting subtitle {} of {}…", pos + 1, targets.len()),
        });

        let mut args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
        ];
        if shift_ms != 0 {
            args.push(OsString::from("-itsoffset"));
            args.push(OsString::from(format!("{shift_secs:.3}")));
        }
        super::ffmpeg::push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(source));
        args.push(OsString::from("-map"));
        args.push(OsString::from(format!("0:{}", entry.stream_index)));
        args.push(OsString::from("-c:s"));
        args.push(OsString::from(sub_codec));
        args.push(ffmpeg_file_arg(&temp));

        let out =
            run_command_cancelable(&backend.paths.ffmpeg, &args, cancel, None).map_err(|e| {
                let _ = std::fs::remove_file(engine::extended_path(&temp));
                map_proc_err(e)
            })?;
        if !out.success {
            let _ = std::fs::remove_file(engine::extended_path(&temp));
            return Err(MediaError::Failed(summarize_stderr(&out.stderr)));
        }
        let ok_non_empty = std::fs::symlink_metadata(engine::extended_path(&temp))
            .map(|m| m.len() > 0)
            .unwrap_or(false);
        if !ok_non_empty {
            let _ = std::fs::remove_file(engine::extended_path(&temp));
            return Err(MediaError::Failed(
                "Extracted subtitle file is empty.".into(),
            ));
        }
        engine::move_no_replace(&temp, &dest).map_err(|e| {
            let _ = std::fs::remove_file(engine::extended_path(&temp));
            MediaError::Failed(e.to_string())
        })?;
        saved.push(dest);
    }

    on_progress(JobProgress {
        fraction: Some(1.0),
        speed: None,
        status: format!("Saved {} subtitle file(s).", saved.len()),
    });
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaBackend;
    use crate::media::install::discover_ffmpeg;

    fn run_ff(ffmpeg: &Path, args: &[OsString]) {
        let cancel = AtomicBool::new(false);
        let out = run_command_cancelable(ffmpeg, args, &cancel, None).unwrap();
        assert!(out.success, "ffmpeg failed: {}", out.stderr);
    }

    fn write_sample_srt(path: &Path, text: &str) {
        let content = format!("1\n00:00:00,500 --> 00:00:02,000\n{text}\n");
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn swaps_default_audio_strips_sub_and_cleans_metadata() {
        let Some(paths) = discover_ffmpeg(&engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-tracks-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let sub1 = root.join("sub_eng.srt");
        let sub2 = root.join("sub_jpn.srt");
        write_sample_srt(&sub1, "Hello");
        write_sample_srt(&sub2, "Konnichiwa");

        let src = root.join("show.mkv");
        run_ff(
            &paths.ffmpeg,
            &[
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("testsrc=duration=3:size=160x120:rate=24"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("sine=frequency=440:duration=3"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("sine=frequency=880:duration=3"),
                OsString::from("-i"),
                ffmpeg_file_arg(&sub1),
                OsString::from("-i"),
                ffmpeg_file_arg(&sub2),
                OsString::from("-map"),
                OsString::from("0:v"),
                OsString::from("-map"),
                OsString::from("1:a"),
                OsString::from("-map"),
                OsString::from("2:a"),
                OsString::from("-map"),
                OsString::from("3:s"),
                OsString::from("-map"),
                OsString::from("4:s"),
                OsString::from("-c:v"),
                OsString::from("libx264"),
                OsString::from("-pix_fmt"),
                OsString::from("yuv420p"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-c:s"),
                OsString::from("srt"),
                OsString::from("-metadata"),
                OsString::from("title=Junk Release Title"),
                OsString::from("-metadata:s:a:0"),
                OsString::from("language=jpn"),
                OsString::from("-metadata:s:a:0"),
                OsString::from("title=Release Group Audio"),
                OsString::from("-metadata:s:a:1"),
                OsString::from("language=eng"),
                OsString::from("-disposition:a:0"),
                OsString::from("default"),
                OsString::from("-disposition:a:1"),
                OsString::from("0"),
                OsString::from("-metadata:s:s:0"),
                OsString::from("language=eng"),
                OsString::from("-metadata:s:s:1"),
                OsString::from("language=jpn"),
                OsString::from("-disposition:s:0"),
                OsString::from("default"),
                ffmpeg_file_arg(&src),
            ],
        );

        let probe = backend.probe(&src).unwrap();
        let (mut audio, mut subs) = tracks_from_probe(&probe);
        assert_eq!(audio.len(), 2);
        assert_eq!(subs.len(), 2);

        // Swap audio order, make English default, drop Japanese sub, clean titles.
        audio.swap(0, 1);
        audio[0].is_default = true;
        audio[1].is_default = false;
        subs[1].keep = false;
        subs[0].is_default = true;

        let cancel = AtomicBool::new(false);
        let outcome = apply_tracks(
            &backend,
            &TrackEditPlan {
                source: src.clone(),
                audio,
                subtitles: subs,
                external_subs: Vec::new(),
                strip_subtitle_styling: false,
                subtitle_shift_ms: 0,
                metadata_strip: MetadataStrip::CleanTags,
                replace_original: false,
                expected_duration_secs: probe.duration_secs,
            },
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let out_probe = backend.probe(&outcome.output_path).unwrap();
        let (out_audio, out_subs) = tracks_from_probe(&out_probe);
        assert_eq!(out_audio.len(), 2);
        assert_eq!(out_audio[0].language.as_deref(), Some("eng"));
        assert!(out_audio[0].is_default);
        assert_eq!(out_audio[1].language.as_deref(), Some("jpn"));
        assert!(!out_audio[1].is_default);
        assert!(
            out_audio[1].title.is_none(),
            "track title should be cleaned"
        );
        assert_eq!(out_subs.len(), 1);
        assert_eq!(out_subs[0].language.as_deref(), Some("eng"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn embeds_and_extracts_external_srt_with_shift() {
        let Some(paths) = discover_ffmpeg(&engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-tracks-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let src = root.join("movie.mkv");
        let ext_srt = root.join("movie.en.srt");
        write_sample_srt(&ext_srt, "External line");
        run_ff(
            &paths.ffmpeg,
            &[
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("testsrc=duration=4:size=160x120:rate=24"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from("sine=frequency=440:duration=4"),
                OsString::from("-c:v"),
                OsString::from("libx264"),
                OsString::from("-pix_fmt"),
                OsString::from("yuv420p"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                ffmpeg_file_arg(&src),
            ],
        );

        let found = find_matching_external_subs(&src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].language.as_deref(), Some("eng"));

        let probe = backend.probe(&src).unwrap();
        let (audio, subs) = tracks_from_probe(&probe);
        let mut ext = found;
        ext[0].is_default = true;

        let cancel = AtomicBool::new(false);
        let outcome = apply_tracks(
            &backend,
            &TrackEditPlan {
                source: src.clone(),
                audio,
                subtitles: subs,
                external_subs: ext,
                strip_subtitle_styling: false,
                subtitle_shift_ms: 1000,
                metadata_strip: MetadataStrip::Keep,
                replace_original: false,
                expected_duration_secs: probe.duration_secs,
            },
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let out_probe = backend.probe(&outcome.output_path).unwrap();
        let (_, out_subs) = tracks_from_probe(&out_probe);
        assert_eq!(out_subs.len(), 1);
        assert_eq!(out_subs[0].language.as_deref(), Some("eng"));
        assert!(out_subs[0].is_default);

        let extracted = extract_subtitles(
            &backend,
            &outcome.output_path,
            &out_subs,
            true,
            0,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(extracted.len(), 1);
        let text = std::fs::read_to_string(&extracted[0]).unwrap();
        assert!(text.contains("External line"), "extracted text: {text}");
        assert!(
            text.contains("00:00:01,500"),
            "expected shifted timestamp in extracted SRT, got: {text}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_language_tag_blocks_traversal_and_injection() {
        assert_eq!(sanitize_language_tag("eng"), Some("eng".into()));
        assert_eq!(sanitize_language_tag("pt-BR"), Some("pt-BR".into()));
        assert_eq!(sanitize_language_tag("  jpn  "), Some("jpn".into()));
        assert_eq!(sanitize_language_tag("und"), None);
        assert_eq!(sanitize_language_tag("UND"), None);
        assert_eq!(sanitize_language_tag(""), None);
        assert_eq!(sanitize_language_tag("../.."), None);
        assert_eq!(
            sanitize_language_tag("../../../../evil"),
            Some("evil".into())
        );
        assert_eq!(
            sanitize_language_tag("eng/../../pwn"),
            Some("engpwn".into())
        );
        assert_eq!(sanitize_language_tag("a:b"), Some("ab".into()));
        assert_eq!(sanitize_language_tag("jpn\n-i"), Some("jpn-i".into()));
        assert_eq!(sanitize_language_tag("a\0b"), Some("ab".into()));
        assert_eq!(sanitize_language_tag("___---"), None);
    }
}
