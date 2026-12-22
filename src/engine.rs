use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
    sync::atomic::{AtomicU64, Ordering},
};

fn default_true() -> bool {
    true
}

fn default_home_zoom() -> u32 {
    100
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
#[serde(default, rename_all = "PascalCase")]
pub struct FindReplaceRule {
    pub find: String,
    pub replace: String,
}

pub fn rules_from_find_replace(rules: &[FindReplaceRule]) -> crate::naming::StyleRules {
    let replace = rules
        .iter()
        .filter(|r| !r.find.is_empty())
        .map(|r| crate::naming::ReplaceRule {
            find: r.find.clone(),
            with: r.replace.clone(),
            regex: None,
        })
        .collect();
    crate::naming::StyleRules {
        tags: Vec::new(),
        replace,
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default, rename_all = "PascalCase")]
pub struct Settings {
    pub language: String,
    pub dark_mode: bool,
    pub compact: bool,
    #[serde(default)]
    pub compact_ui: bool,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default, skip_serializing)]
    pub compact_list_only: bool,
    #[serde(default = "default_true", skip_serializing)]
    pub nav_show_labels: bool,
    pub auto_detect: bool,
    pub manual_numbering: bool,
    pub auto_name: bool,
    pub clear_series_on_empty: bool,
    pub number_format: String,
    #[serde(default)]
    pub filename_format_version: u8,
    pub movie_format: String,
    #[serde(default)]
    pub replace_rules: Vec<FindReplaceRule>,
    pub subfolders: bool,
    pub filter_extensions: Vec<String>,
    pub home_filter_options: Vec<String>,
    #[serde(skip_serializing)]
    pub filter_extension: Option<String>,
    pub remember_folder: bool,
    #[serde(default = "default_true", skip_serializing)]
    pub animations: bool,
    pub default_season: u32,
    pub first_episode: u32,
    pub zoom_percent: u32,
    #[serde(default = "default_home_zoom")]
    pub home_zoom_percent: u32,
    pub last_folder: Option<PathBuf>,
    pub table_name_ratio: f32,
    pub table_status_width: f32,
    pub window_width: f32,
    pub window_height: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "en-US".into(),
            dark_mode: true,
            compact: false,
            compact_ui: false,
            sidebar_collapsed: false,
            compact_list_only: false,
            nav_show_labels: true,
            auto_detect: true,
            manual_numbering: false,
            auto_name: true,
            clear_series_on_empty: true,
            number_format: crate::naming::DEFAULT_FORMAT.into(),
            filename_format_version: 1,
            movie_format: crate::naming::DEFAULT_MOVIE_FORMAT.into(),
            replace_rules: Vec::new(),
            subfolders: true,
            filter_extensions: Vec::new(),
            home_filter_options: ["mkv", "mp4", "mov", "avi", "webm", "m4v"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            filter_extension: None,
            remember_folder: false,
            animations: true,
            default_season: 1,
            first_episode: 1,
            zoom_percent: 100,
            home_zoom_percent: 100,
            last_folder: None,
            table_name_ratio: 0.5,
            table_status_width: 116.,
            window_width: 1080.,
            window_height: 740.,
        }
    }
}
impl Settings {
    pub fn style_rules(&self) -> crate::naming::StyleRules {
        rules_from_find_replace(&self.replace_rules)
    }
    pub fn is_compact_ui(&self) -> bool {
        self.compact_ui
    }
    pub fn is_compact_list(&self) -> bool {
        self.compact
    }
    pub fn container_enabled(&self, extension: &str) -> bool {
        VIDEO_CONTAINERS
            .iter()
            .any(|(ext, _)| extension.eq_ignore_ascii_case(ext))
            && (self.filter_extensions.is_empty() || self.container_selected(extension))
    }
    pub fn container_selected(&self, extension: &str) -> bool {
        self.filter_extensions
            .iter()
            .any(|selected| extension.eq_ignore_ascii_case(selected))
    }
    pub fn container_visible(&self, extension: &str) -> bool {
        self.home_filter_options
            .iter()
            .any(|visible| visible.eq_ignore_ascii_case(extension))
    }
    pub fn toggle_container_visibility(&mut self, extension: &str) {
        if self.container_visible(extension) {
            self.home_filter_options.retain(|value| value != extension);
            self.filter_extensions.retain(|value| value != extension);
        } else if VIDEO_CONTAINERS
            .iter()
            .any(|(value, _)| *value == extension)
        {
            self.home_filter_options.push(extension.to_owned());
        }
    }
    pub fn set_container_selected(&mut self, extension: &str, selected: bool) {
        let extension = extension.to_ascii_lowercase();
        if !VIDEO_CONTAINERS.iter().any(|(ext, _)| *ext == extension) {
            return;
        }
        if selected && !self.container_visible(&extension) {
            return;
        }
        self.filter_extensions.retain(|ext| ext != &extension);
        if selected {
            self.filter_extensions.push(extension);
        }
        self.filter_extensions.sort_unstable();
    }
    pub fn toggle_container(&mut self, extension: &str) {
        self.set_container_selected(extension, !self.container_selected(extension));
    }
    pub fn toggle_all_containers(&mut self) {
        self.filter_extensions = if self.filter_extensions.len() == self.home_filter_options.len() {
            Vec::new()
        } else {
            self.home_filter_options.clone()
        };
        self.filter_extensions.sort_unstable();
    }
    pub fn container_mask(&self) -> u32 {
        VIDEO_CONTAINERS
            .iter()
            .enumerate()
            .fold(0, |mask, (i, (extension, _))| {
                mask | (u32::from(self.container_selected(extension)) << i)
            })
    }

    pub fn load(path: &Path) -> Self {
        let mut s: Self = read_bounded(path, 64 * 1024)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if s.filter_extensions.is_empty()
            && let Some(legacy) = s.filter_extension.take()
        {
            s.filter_extensions.push(legacy);
        }
        s.filter_extension = None;
        if !crate::i18n::LANGUAGES
            .iter()
            .any(|(code, _)| *code == s.language)
        {
            s.language = "en-US".into();
        }
        for extension in &mut s.filter_extensions {
            extension.make_ascii_lowercase();
        }
        s.filter_extensions
            .retain(|e| VIDEO_CONTAINERS.iter().any(|(ext, _)| e == ext));
        s.filter_extensions.sort_unstable();
        s.filter_extensions.dedup();
        for extension in &mut s.home_filter_options {
            extension.make_ascii_lowercase();
        }
        s.home_filter_options
            .retain(|e| VIDEO_CONTAINERS.iter().any(|(ext, _)| e == ext));
        let mut visible = HashSet::new();
        s.home_filter_options
            .retain(|extension| visible.insert(extension.clone()));
        s.filter_extensions
            .retain(|e| s.home_filter_options.contains(e));
        s.zoom_percent = s.zoom_percent.clamp(75, 200);
        s.home_zoom_percent = s.home_zoom_percent.clamp(70, 200);
        s.number_format = crate::naming::migrate_legacy(&s.number_format);
        if s.filename_format_version == 0
            && !s.number_format.contains("[Series Name]")
            && !s.number_format.contains("[Show]")
        {
            s.number_format = format!("[Series Name][Space]{}", s.number_format);
        }
        s.filename_format_version = 1;
        s.default_season = s.default_season.min(999);
        s.first_episode = s.first_episode.min(9999);
        s.table_name_ratio = s.table_name_ratio.clamp(0.05, 0.95);
        s.table_status_width = s.table_status_width.clamp(90., 10000.);
        s.window_width = s.window_width.clamp(480., 4000.);
        s.window_height = s.window_height.clamp(360., 2400.);
        s.replace_rules.truncate(32);
        s.replace_rules.retain(|r| !r.find.is_empty());
        for rule in &mut s.replace_rules {
            rule.find = rule.find.chars().take(128).collect();
            rule.replace = rule.replace.chars().take(128).collect();
        }
        s
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(path, &bytes)
    }
}
#[cfg(windows)]
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Ars")
}
#[cfg(target_os = "linux")]
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/share")
        })
        .join("ars")
}
pub(crate) fn extended_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let s = path.as_os_str();
        if path.is_absolute() {
            let wide: Vec<u16> = s.encode_wide().collect();
            let already = wide.len() >= 4
                && wide[0] == b'\\' as u16
                && wide[1] == b'\\' as u16
                && (wide[2] == b'?' as u16 || wide[2] == b'.' as u16)
                && wide[3] == b'\\' as u16;
            if !already && wide.len() >= 240 {
                if wide.len() >= 2 && wide[0] == b'\\' as u16 && wide[1] == b'\\' as u16 {
                    let mut out = std::ffi::OsString::from(r"\\?\UNC\");
                    let tail: std::ffi::OsString =
                        std::os::windows::ffi::OsStringExt::from_wide(&wide[2..]);
                    out.push(tail);
                    return PathBuf::from(out);
                }
                let mut out = std::ffi::OsString::from(r"\\?\");
                out.push(s);
                return PathBuf::from(out);
            }
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut last = None;
        for attempt in 0..6 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    let retryable = e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(5) | Some(32));
                    if !retryable || attempt == 5 {
                        return Err(e);
                    }
                    last = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}
pub(crate) fn is_internal_temp_or_stage_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with(".ars-tmp-")
        || name.starts_with(".ars-bak-")
        || name.starts_with(".ars-stage-")
}
#[cfg(windows)]
fn is_name_surrogate_reparse_point(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    const IO_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;
    let ext = extended_path(path);
    let wide: Vec<u16> = ext.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if handle == (-1isize as *mut _) {
        // Fail closed when reparse tag cannot be inspected.
        return true;
    }
    unsafe { FindClose(handle) };
    (data.dwReserved0 & IO_REPARSE_TAG_NAME_SURROGATE) != 0
}
pub(crate) fn is_reparse_or_symlink(path: &Path, meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_type().is_symlink() {
            return true;
        }
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            return false;
        }
        // Only treat name-surrogate tags (symlinks/junctions) as links so OneDrive
        // Files-on-Demand cloud placeholders stay accessible.
        is_name_surrogate_reparse_point(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        meta.file_type().is_symlink()
    }
}
/// The folder itself when `path` is a link to it, as with a Videos folder that was moved to another
/// drive. Everything after this can then refuse links that somebody else could have put there.
pub fn real_folder(path: &Path) -> PathBuf {
    let is_link = fs::symlink_metadata(path).is_ok_and(|meta| is_reparse_or_symlink(path, &meta));
    let real = is_link.then(|| fs::canonicalize(path).ok()).flatten();
    let Some(real) = real.filter(|p| p.is_dir()) else {
        return path.to_path_buf();
    };
    #[cfg(windows)]
    {
        let text = real.to_string_lossy();
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{share}"));
        }
        if let Some(plain) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(plain);
        }
    }
    real
}
/// The same files, with every folder that is a link replaced by the real one.
pub fn in_real_folders(files: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut real: HashMap<PathBuf, PathBuf> = HashMap::new();
    files
        .into_iter()
        .map(|file| {
            let (Some(parent), Some(name)) = (file.parent(), file.file_name()) else {
                return file;
            };
            if !real.contains_key(parent) {
                real.insert(parent.to_path_buf(), real_folder(parent));
            }
            real[parent].join(name)
        })
        .collect()
}
// Bounded reads also enforce the limit if a file grows while being read.
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || is_reparse_or_symlink(path, &meta) {
        return Err("Data path is not a regular file.".into());
    }
    if meta.len() > limit {
        return Err("Data file exceeds the supported size.".into());
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > limit {
        return Err("Data file exceeds the supported size.".into());
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(limit as usize));
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("Data file exceeds the supported size.".into());
    }
    Ok(bytes)
}
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or("Invalid data path")?;
    if let Ok(meta) = fs::symlink_metadata(parent)
        && is_reparse_or_symlink(parent, &meta)
    {
        return Err("Refusing to write through a symbolic link or junction.".into());
    }
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && is_reparse_or_symlink(path, &meta)
    {
        return Err("Refusing to overwrite a symbolic link or junction.".into());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = parent.join(format!(
        ".ars-{}-{}-{:x}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        nanos
    ));
    // Never truncate or follow an existing temporary file.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if let Ok(meta) = fs::symlink_metadata(path)
            && is_reparse_or_symlink(path, &meta)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to overwrite a symbolic link or junction.",
            ));
        }
        rename_with_retry(&temp, path)?;
        #[cfg(target_os = "linux")]
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e: std::io::Error| e.to_string())
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum MediaKind {
    Episode,
    Movie,
}
pub fn media_kind(path: &Path) -> MediaKind {
    static MOVIE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])movies?(?:$|[^a-z0-9])"));
    if MOVIE.is_match(&path.file_stem().unwrap_or_default().to_string_lossy()) {
        MediaKind::Movie
    } else {
        MediaKind::Episode
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaOverride {
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}
impl From<MediaKind> for MediaOverride {
    fn from(kind: MediaKind) -> Self {
        Self {
            kind,
            season: None,
            episode: None,
            title: None,
        }
    }
}
impl MediaOverride {
    pub fn episode(season: u32, episode: u32) -> Self {
        Self {
            kind: MediaKind::Episode,
            season: Some(season),
            episode: Some(episode),
            title: None,
        }
    }
    pub fn numbering(&self) -> Option<(u32, u32)> {
        if self.kind == MediaKind::Episode {
            self.season.zip(self.episode)
        } else {
            None
        }
    }
}
pub type MediaMarkers = HashMap<PathBuf, MediaOverride>;
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MediaMarker {
    path: PathBuf,
    #[serde(flatten)]
    media: MediaOverride,
}
pub fn media_marker_key(path: &Path) -> PathBuf {
    PathBuf::from(key(path))
}
pub fn marked_media_kind(path: &Path, markers: &MediaMarkers) -> MediaKind {
    if markers.is_empty() {
        return media_kind(path);
    }
    markers
        .get(&media_marker_key(path))
        .map(|mark| mark.kind)
        .unwrap_or_else(|| media_kind(path))
}
pub fn load_media_markers(path: &Path) -> MediaMarkers {
    read_bounded(path, 16 * 1024 * 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<MediaMarker>>(&bytes).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|m| (media_marker_key(&m.path), m.media))
        .collect()
}
pub fn save_media_markers(path: &Path, markers: &MediaMarkers) -> Result<(), String> {
    let records: Vec<_> = markers
        .iter()
        .map(|(path, media)| MediaMarker {
            path: path.clone(),
            media: media.clone(),
        })
        .collect();
    let bytes = serde_json::to_vec(&records).map_err(|e| e.to_string())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("Too many media markers to save.".into());
    }
    atomic_write(path, &bytes)
}
pub fn move_media_markers(markers: &mut MediaMarkers, changes: &[Change]) {
    let moved: Vec<_> = changes
        .iter()
        .filter_map(|c| {
            markers
                .remove(&media_marker_key(&c.source))
                .map(|kind| (media_marker_key(&c.target), kind))
        })
        .collect();
    markers.extend(moved);
}
#[cfg(test)]
use crate::containers::OTHER_VIDEO_EXTENSIONS;
pub use crate::containers::VIDEO_CONTAINERS;
fn movie_name(path: &Path) -> String {
    static TAGS: LazyLock<Regex> = LazyLock::new(|| re(r"\[[^\]]*\]"));
    static META: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?i)\((?:movie|movies|(?:BD|BluRay|WEB[- .]?DL|WEBRip|DVDRip|HDRip|Dual[ .]Audio|Multi[ .]Audio|x26[45]|h[ .]?26[45]|HEVC|AV1|AAC|FLAC|[0-9]{3,4}p)[^)]*)\)",
        )
    });
    static TECH: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"(?i)\b(?:[0-9]{3,4}p|x26[45]|h[ .]?26[45]|hevc|aac|flac|bluray|webrip|web[- .]?dl|bdrip)\b",
        )
    });
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])movies?(?:$|[^a-z0-9])"));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let title = TAGS.replace_all(&stem, " ");
    let title = META.replace_all(&title, " ");
    let title = title.replace('_', " ");
    let title = TECH.replace_all(&title, " ");
    let title = MARKER.replace_all(&title, " ");
    title
        .replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || "-._".contains(c))
        .to_owned()
}
fn strip_movie_year(title: &str, year: &str) -> String {
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return title.to_owned();
    }
    let is_sep = |c: char| c.is_whitespace() || "-._".contains(c);
    let mut cleaned = String::with_capacity(title.len());
    let mut i = 0;
    while i < title.len() {
        let rest = &title[i..];
        let at_start = i == 0 || title[..i].chars().next_back().is_some_and(is_sep);
        if at_start {
            let candidate = if let Some(after) = rest.strip_prefix('(') {
                after
                    .strip_prefix(year)
                    .and_then(|s| s.strip_prefix(')'))
                    .map(|_| year.len() + 2)
            } else if let Some(after) = rest.strip_prefix('[') {
                after
                    .strip_prefix(year)
                    .and_then(|s| s.strip_prefix(']'))
                    .map(|_| year.len() + 2)
            } else {
                rest.strip_prefix(year).map(|_| year.len())
            };
            if let Some(len) = candidate {
                let end = i + len;
                let at_end = end == title.len() || title[end..].chars().next().is_some_and(is_sep);
                if at_end {
                    cleaned.push(' ');
                    i = end;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        cleaned.push(ch);
        i += ch.len_utf8();
    }
    let stripped = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || "-._".contains(c))
        .to_owned();
    if stripped.is_empty() {
        title.to_owned()
    } else {
        stripped
    }
}
#[derive(Clone, Debug)]
pub struct Row {
    pub kind: MediaKind,
    pub source: PathBuf,
    pub target: Option<PathBuf>,
    pub original: String,
    pub output: String,
    pub status: std::borrow::Cow<'static, str>,
    pub ready: bool,
    pub included: bool,
    pub highlighted: bool,
    pub assumed: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Change {
    pub source: PathBuf,
    pub target: PathBuf,
}
fn re(s: &str) -> Regex {
    Regex::new(s).expect("Built-in episode pattern")
}
// Long shows are past episode 1000. Without a word like "episode" in front, four digits only count
// from 1000 to 1899, because later ones are nearly always years.
static EXPLICIT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])S(?P<s>\d{1,3})[ ._-]*E(?P<e>\d{1,4})(?:\D|$)"));
static SEPARATED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[^a-z0-9])S(?:eason)?[ ._-]*(?P<s>\d{1,3})[ ._]*-[ ._]*(?P<e>\d{1,3}|1[0-8]\d\d)(?:\D|$)",
    )
});
static CROSS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|\D)(?P<s>\d{1,2})x(?P<e>\d{1,3})(?:\D|$)"));
static FOLDER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[ ._\-\[])S(?:eason)?[ ._-]*(?P<s>\d{1,3})(?:$|[ ._\-\]])"));
static ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?P<s>\d{1,2})(?:st|nd|rd|th)\s+season$"));
/// How episodes are numbered without a season, from the clearest way to the least clear one. A
/// second release adds "v2" to the number.
static EPISODE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(r"(?i)(?:^|[^a-z0-9])(?:EP(?:ISODE)?|E)[ ._-]*(?P<e>\d{1,4})(?:\D|$)"),
        re(r"第\s*(?P<e>\d{1,4})\s*[話话集回夜]"),
        re(r"(?:^|\D)(?P<e>\d{1,4})\s*[話话화회]"),
        re(r"^\s*(?P<e>\d{1,3})(?:v\d)?(?:[ ._-]+|$)"),
        re(r"\s-\s*(?P<e>\d{1,3}|1[0-8]\d\d)(?:v\d)?(?:\s|\[|\(|$)"),
        re(r"#\s*(?P<e>\d{1,4})(?:\D|$)"),
        re(r"(?i)\[(?P<e>\d{1,3}|1[0-8]\d\d)(?:v\d)?(?:\s*end)?\]"),
        re(r"\s(?P<e>\d{1,3})(?:v\d)?(?:\s*(?:\[[^\]]*\]|\([^)]*\)))*\s*$"),
        re(r"[^\W\d]-(?P<e>\d{1,3})(?:v\d)?(?:\s*[\[(]|\s*$)"),
    ]
});
/// Extra episodes, which Plex, Jellyfin and Kodi all keep in season 0.
static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[^a-z0-9])(?:OVA|OAD|ONA|SP|Specials?)[ ._-]*(?P<e>\d{1,3})(?:v\d)?(?:\D|$)")
});
/// The number of an episode whose name does not say its season, and season 0 for an extra one.
fn numbered_without_season(name: &str) -> Option<(Option<u32>, u32)> {
    // Old releases write "Show_-_05_(720p)".
    let name = name.replace('_', " ");
    let number = |pattern: &Regex| pattern.captures(&name).and_then(|c| c["e"].parse().ok());
    if let Some(episode) = number(&SPECIAL) {
        return Some((Some(0), episode));
    }
    Some((None, EPISODE.iter().find_map(number)?))
}
#[derive(Clone, Debug, Default)]
pub struct DirEntries {
    exact: HashSet<std::ffi::OsString>,
    folded: HashSet<String>,
}
fn read_dir_entries(dir: &Path) -> Option<DirEntries> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(DirEntries::default()),
        Err(_) => return None,
    };
    let mut exact = HashSet::new();
    let mut folded = HashSet::new();
    for item in entries {
        let Ok(entry) = item else { return None };
        let name = entry.file_name();
        folded.insert(key(Path::new(&name)));
        exact.insert(name);
    }
    Some(DirEntries { exact, folded })
}
pub fn snapshot_directories(files: &[PathBuf]) -> HashMap<PathBuf, DirEntries> {
    let mut map = HashMap::new();
    for path in files {
        if let Some(parent) = path.parent()
            && !map.contains_key(parent)
            && let Some(entries) = read_dir_entries(parent)
        {
            map.insert(parent.to_path_buf(), entries);
        }
    }
    map
}
fn natural_sort_key(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 24);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::new();
            run.push(c);
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() {
                    run.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            for _ in run.len()..12 {
                out.push('0');
            }
            out.push_str(&run);
        } else {
            #[cfg(windows)]
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            #[cfg(not(windows))]
            out.push(c);
        }
    }
    out
}
fn explicit(name: &str) -> Option<(u32, u32)> {
    EXPLICIT
        .captures(name)
        .or_else(|| SEPARATED.captures(name))
        .or_else(|| CROSS.captures(name))
        .and_then(|c| Some((c["s"].parse().ok()?, c["e"].parse().ok()?)))
}
/// Extract only a title associated with a recognized numbering boundary.
/// Metadata and a second numeric release suffix are not episode titles.
pub fn episode_name(path: &Path, format: &crate::naming::Format) -> String {
    static TAGS: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"\[[^\]]*\]|(?i:\((?:BD|BluRay|WEB[- .]?DL|WEBRip|DVDRip|HDRip|Dual[ .]Audio|Multi[ .]Audio|x26[45]|h[ .]?26[45]|HEVC|AV1|AAC|FLAC|[0-9]{3,4}p)[^)]*\))",
        )
    });
    static TECH: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)\b(?:[0-9]{3,4}p|x26[45]|h[ .]?26[45]|hevc|aac|flac)\b"));
    static VERSION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^v\d+(?:\s|[-._]|$)"));
    // The other episodes of a file that holds several.
    static MORE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(?:[ ._-]*E\d{1,4}\b)+"));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let clean = TAGS.replace_all(&stem, " ").replace('_', " ");
    let tail = if let Some(title) = format
        .episode_name(&stem)
        .filter(|_| format.uses_episode_number())
    {
        title
    } else if let Some(end) = [&*EXPLICIT, &*SEPARATED, &*CROSS]
        .into_iter()
        .chain(EPISODE.iter())
        .find_map(|pattern| {
            pattern
                .captures(&clean)
                .and_then(|c| c.name("e").map(|m| m.end()))
        })
    {
        &clean[end..]
    } else if !format.uses_episode_number()
        && let Some(title) = format.episode_name(&stem)
    {
        title
    } else {
        return String::new();
    };
    let tail = VERSION.replace(tail, " ");
    let tail = MORE.replace(&tail, " ");
    let tail = TAGS.replace_all(&tail, " ");
    let tail = TECH.replace_all(&tail, " ");
    let title = tail
        .trim_matches(|c: char| c.is_whitespace() || "-._".contains(c))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if title.chars().any(char::is_alphabetic) {
        title
    } else {
        String::new()
    }
}
pub fn recognized_episode(
    path: &Path,
    format: &crate::naming::Format,
    default_season: u32,
) -> Option<(u32, u32)> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let known = format
        .detect(&name)
        .or_else(|| explicit(&name).map(|(s, e)| (Some(s), e)));
    let known = known.or_else(|| numbered_without_season(&name));
    let episode = known.map(|(_, e)| e)?;
    let season = known
        .and_then(|(s, _)| s)
        .or_else(|| path.parent().and_then(folder_season))
        .unwrap_or(default_season);
    Some((season, episode))
}
fn folder_season(path: &Path) -> Option<u32> {
    path.ancestors()
        .filter_map(|p| p.file_name())
        .filter_map(|n| n.to_str())
        .find_map(|n| {
            FOLDER
                .captures(n)
                .or_else(|| ORDINAL.captures(n))
                .and_then(|c| c["s"].parse().ok())
        })
}
pub(crate) fn key(p: &Path) -> String {
    #[cfg(windows)]
    {
        p.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().into_owned()
    }
}
pub fn scan(root: &Path, settings: &Settings) -> Result<Vec<PathBuf>, String> {
    let root_meta = fs::symlink_metadata(root).map_err(|_| "This folder does not exist.")?;
    if !root_meta.file_type().is_dir() || is_reparse_or_symlink(root, &root_meta) {
        return Err("This folder does not exist.".into());
    }
    let depth = if settings.subfolders { usize::MAX } else { 1 };
    let mut files = Vec::new();
    for item in walkdir::WalkDir::new(root)
        .follow_links(false)
        .max_depth(depth)
    {
        let Ok(entry) = item else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.file_type().is_file() || is_reparse_or_symlink(entry.path(), &meta) {
            continue;
        }
        if is_internal_temp_or_stage_name(entry.path()) {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if settings.container_enabled(&ext) {
            files.push(entry.into_path())
        }
    }
    files.sort_by_cached_key(|p| natural_sort_key(p));
    Ok(files)
}
pub fn guess_name(path: &Path) -> String {
    static SIMPLE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)^(?:S(?:eason)?[ ._-]*\d{1,3}|\d{1,2}|brakes)$"));
    static TRAILING_SEASON: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)[ ._-]+S(?:eason)?[ ._-]*\d{1,3}$"));
    let mut p = path;
    if p.file_name()
        .is_some_and(|n| SIMPLE.is_match(&without_parentheses(&n.to_string_lossy())))
    {
        p = p.parent().unwrap_or(p)
    }
    TRAILING_SEASON
        .replace(
            &without_parentheses(&p.file_name().unwrap_or_default().to_string_lossy()),
            "",
        )
        .trim()
        .into()
}
fn without_parentheses(name: &str) -> String {
    let mut depth = 0_u32;
    let mut cleaned = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '(' => {
                depth += 1;
                if depth == 1 {
                    cleaned.push(' ');
                }
            }
            ')' => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 => cleaned.push(c),
            _ => {}
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}
pub fn plan(
    root: &Path,
    name: &str,
    files: &[PathBuf],
    settings: &Settings,
) -> Result<Vec<Row>, String> {
    plan_with_markers(root, name, files, settings, &MediaMarkers::new())
}
pub fn plan_with_markers(
    root: &Path,
    name: &str,
    files: &[PathBuf],
    settings: &Settings,
    markers: &MediaMarkers,
) -> Result<Vec<Row>, String> {
    plan_with_snapshot(root, name, files, settings, markers, None)
}
pub fn plan_with_snapshot(
    root: &Path,
    name: &str,
    files: &[PathBuf],
    settings: &Settings,
    markers: &MediaMarkers,
    snapshot: Option<&HashMap<PathBuf, DirEntries>>,
) -> Result<Vec<Row>, String> {
    let name = name.trim();
    let name_error = if name.is_empty() {
        Some("Enter a show name first.")
    } else if crate::naming::has_invalid_filename_char(name) || name.ends_with('.') {
        Some("The show name has a character that file names can't have.")
    } else {
        None
    };
    let rules = settings.style_rules();
    let number_format = crate::naming::Format::parse_with_rules(&settings.number_format, &rules)?;
    if let Some(error) = name_error
        && number_format.uses_series_name()
        && !files
            .iter()
            .any(|p| marked_media_kind(p, markers) == MediaKind::Movie)
    {
        return Err(error.into());
    }
    let movie_format =
        crate::naming::MovieFormat::parse_with_rules(&settings.movie_format, &rules)?;
    let mut siblings: HashMap<PathBuf, BTreeSet<u32>> = HashMap::new();
    // Parse each filename once and reuse its result for sibling inference and output.
    let detected: Vec<_> = files
        .iter()
        .map(|p| {
            if marked_media_kind(p, markers) == MediaKind::Movie {
                return (None, None, false);
            }
            let manual = if markers.is_empty() {
                None
            } else {
                markers.get(&media_marker_key(p))
            };
            if let Some((season, episode)) = manual.and_then(|m| m.numbering()) {
                return (Some(season), Some(episode), true);
            }
            let n = p.file_stem().unwrap_or_default().to_string_lossy();
            let known = number_format
                .detect(&n)
                .or_else(|| explicit(&n).map(|(s, e)| (Some(s), e)));
            let explicit_number = known.is_some();
            let known = known.or_else(|| {
                let asked = manual.is_some_and(|m| m.kind == MediaKind::Episode);
                (settings.auto_detect || asked)
                    .then(|| numbered_without_season(&n))
                    .flatten()
            });
            let season = known.and_then(|(s, _)| s);
            (season, known.map(|(_, e)| e), explicit_number)
        })
        .collect();
    for (p, (season, _, _)) in files.iter().zip(&detected) {
        // Extra episodes say nothing about the season of the others beside them.
        if let Some(s) = season.filter(|s| *s > 0)
            && let Some(parent) = p.parent()
        {
            siblings.entry(parent.into()).or_default().insert(s);
        }
    }
    let mut rows = Vec::with_capacity(files.len());
    let mut seasons = HashMap::new();
    let mut episode_index = 0_u32;
    for (index, p) in files.iter().enumerate() {
        let mut row = Row {
            kind: marked_media_kind(p, markers),
            source: p.clone(),
            target: None,
            original: p.strip_prefix(root).unwrap_or(p).to_string_lossy().into(),
            output: "Episode number not found".into(),
            status: "Skipped".into(),
            ready: false,
            included: false,
            highlighted: false,
            assumed: false,
        };
        let mut title_only = false;
        if row.kind == MediaKind::Movie {
            let title = movie_name(p);
            if title.is_empty() && movie_format.uses_movie_name() {
                row.output = "Movie title not found".into();
                rows.push(row);
                continue;
            }
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            let meta = crate::naming::MediaMeta::extract(&stem, (index + 1) as u32);
            let title = if movie_format.uses_year() && !meta.year.is_empty() {
                strip_movie_year(&title, &meta.year)
            } else {
                title
            };
            row.output = format!(
                "{}.{}",
                movie_format.render_with_meta(&title, &stem, &meta),
                p.extension().unwrap_or_default().to_string_lossy()
            );
        } else {
            if let Some(error) = name_error.filter(|_| number_format.uses_series_name()) {
                row.output = error.into();
                row.status = "Needs input".into();
                rows.push(row);
                continue;
            }
            let (known_season, found_episode, explicit_number) = detected[index];
            let (season, episode) = if let Some(ep) = found_episode {
                if matches!(ep, 480 | 720 | 1080) && !explicit_number {
                    rows.push(row);
                    continue;
                }
                let parent = p.parent().unwrap_or(root);
                let mut s = known_season.or_else(|| {
                    *seasons
                        .entry(parent)
                        .or_insert_with(|| folder_season(parent))
                });
                if s.is_none()
                    && let Some(known) = siblings.get(parent)
                {
                    if known.len() == 1 {
                        s = known.first().copied()
                    } else {
                        row.output = "Season is ambiguous".into();
                        rows.push(row);
                        continue;
                    }
                }
                row.assumed = s.is_none();
                (s.unwrap_or(settings.default_season), ep)
            } else if !number_format.uses_episode_number() {
                (
                    known_season
                        .or_else(|| p.parent().and_then(folder_season))
                        .unwrap_or(settings.default_season),
                    0,
                )
            } else if settings.manual_numbering {
                let episode = settings
                    .first_episode
                    .checked_add(episode_index)
                    .ok_or("This episode number is too high.")?;
                episode_index = episode_index
                    .checked_add(1)
                    .ok_or("This episode number is too high.")?;
                (settings.default_season, episode)
            } else {
                rows.push(row);
                continue;
            };
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            let title = if number_format.uses_episode_name() {
                markers
                    .get(&media_marker_key(p))
                    .and_then(|m| m.title.clone())
                    .unwrap_or_else(|| episode_name(p, &number_format))
            } else {
                String::new()
            };
            let meta = crate::naming::MediaMeta::extract(&stem, (index + 1) as u32);
            let output =
                number_format.render_with_meta(name, &title, &stem, season, episode, &meta);
            let suffix = number_format.render_with_meta("", &title, &stem, season, episode, &meta);
            let ending = format!(" {suffix}");
            title_only = p
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .strip_suffix(&ending)
                .is_some_and(|old| old != name);
            row.output = format!(
                "{output}.{}",
                p.extension().unwrap_or_default().to_string_lossy()
            );
        }
        let output_stem = row.output.rsplit_once('.').map_or("", |(stem, _)| stem);
        let reserved = crate::naming::is_windows_reserved_stem(output_stem);
        if reserved
            || output_stem.is_empty()
            || output_stem.ends_with(['.', ' '])
            || crate::naming::has_invalid_filename_char(output_stem)
        {
            row.output = "This name can't be used".into();
            row.status = "Needs input".into();
            rows.push(row);
            continue;
        }
        if row.output.encode_utf16().count() > 255 {
            return Err("The new name is too long. Use a shorter show name or style.".into());
        }
        let target = p.with_file_name(&row.output);
        row.ready = p.file_name() != target.file_name();
        row.included = row.ready;
        row.status = if !row.ready {
            "No change".into()
        } else if row.kind == MediaKind::Movie {
            "Movie".into()
        } else if title_only {
            "Title changed".into()
        } else if row.assumed {
            "Season guessed".into()
        } else {
            "Ready".into()
        };
        row.target = Some(target);
        rows.push(row);
    }
    drop(detected);
    drop(siblings);
    drop(seasons);
    let mut counts = HashMap::with_capacity(rows.len());
    for r in rows.iter().filter(|r| r.ready) {
        *counts.entry(key(r.target.as_ref().unwrap())).or_insert(0) += 1
    }
    let mut moving_sources: HashSet<String> = rows
        .iter()
        .filter(|r| r.ready)
        .map(|r| key(&r.source))
        .collect();
    // Reuse pre-fetched directory snapshots when available; otherwise read each directory once.
    // This is a preview snapshot; MoveFileW / renameat2 still enforces no-overwrite at commit.
    let mut fallback_dirs: HashMap<PathBuf, Option<DirEntries>> = HashMap::new();
    for r in rows.iter().filter(|r| r.ready) {
        let Some(parent) = r.target.as_ref().and_then(|t| t.parent()) else {
            continue;
        };
        if !snapshot.is_some_and(|s| s.contains_key(parent)) && !fallback_dirs.contains_key(parent)
        {
            fallback_dirs.insert(parent.to_path_buf(), read_dir_entries(parent));
        }
    }
    loop {
        let mut changed = false;
        for r in rows.iter_mut().filter(|r| r.ready) {
            let Some(target) = r.target.as_ref() else {
                continue;
            };
            let Some(parent) = target.parent() else {
                continue;
            };
            let target_key = key(target);
            let target_name = target.file_name().unwrap_or_default();
            let name_key = key(Path::new(target_name));
            let entries = snapshot
                .and_then(|s| s.get(parent))
                .or_else(|| fallback_dirs.get(parent).and_then(|o| o.as_ref()));
            let disk_occupied =
                entries.map_or_else(|| target.exists(), |d| d.folded.contains(&name_key));
            let same_slot_case_rename = key(&r.source) == target_key;
            let blocked_by_disk =
                disk_occupied && !same_slot_case_rename && !moving_sources.contains(&target_key);
            if blocked_by_disk || counts[&target_key] > 1 {
                r.ready = false;
                r.included = false;
                r.status = "Name conflict".into();
                moving_sources.remove(&key(&r.source));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(rows)
}
#[cfg(windows)]
pub(crate) fn move_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let source = extended_path(source);
    let target = extended_path(target);
    let a: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // Both UTF-16 buffers remain alive for the synchronous Windows call. MoveFileW never overwrites.
    if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(target_os = "linux")]
pub(crate) fn move_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())?;
    let target = CString::new(target.as_os_str().as_bytes())?;
    // Atomic no-overwrite rename: an existence check followed by rename would race.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
const UNDO_IN_USE: &str = "The undo history is in use. Try again in a moment.";
fn short_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}
fn already_taken(target: &Path) -> String {
    format!("There is already a file called {}.", short_name(target))
}
/// What to say after a rename that failed. `left` are the files that could not be put back.
fn not_renamed(reason: &std::io::Error, left: &[String]) -> String {
    if left.is_empty() {
        format!("Nothing was renamed. ({reason})")
    } else {
        format!("Some files could not be renamed back. Click Undo last batch. ({reason})")
    }
}
fn plan_staging(changes: &[Change]) -> Vec<Option<PathBuf>> {
    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    let source_keys: HashSet<String> = changes.iter().map(|c| key(&c.source)).collect();
    if !changes
        .iter()
        .any(|c| source_keys.contains(&key(&c.target)))
    {
        return Vec::new();
    }
    let target_keys: HashSet<String> = changes.iter().map(|c| key(&c.target)).collect();
    changes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if source_keys.contains(&key(&c.target)) || target_keys.contains(&key(&c.source)) {
                let ext = c
                    .source
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("tmp");
                let mut picked = None;
                for _ in 0..10_000 {
                    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
                    let candidate = c.source.with_file_name(format!(
                        ".ars-stage-{}-{seq}-{i}.{ext}",
                        std::process::id()
                    ));
                    if fs::symlink_metadata(&candidate).is_err() {
                        picked = Some(candidate);
                        break;
                    }
                }
                picked
            } else {
                None
            }
        })
        .collect()
}
pub fn apply(changes: &[Change]) -> Result<(), String> {
    let staging = plan_staging(changes);
    apply_checked(changes, false, &staging)
}
fn apply_checked(
    changes: &[Change],
    identities_verified: bool,
    staging: &[Option<PathBuf>],
) -> Result<(), String> {
    if changes.is_empty() {
        return Err("Select at least one file to rename.".into());
    }
    let mut sources = HashSet::with_capacity(changes.len());
    let mut targets = HashSet::with_capacity(changes.len());
    let mut directories: HashMap<&Path, Option<DirEntries>> = HashMap::new();
    for c in changes {
        let target_name = c.target.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let target_stem = target_name
            .rsplit_once('.')
            .map_or(target_name, |(stem, _)| stem);
        if c.target
            .file_name()
            .is_none_or(|n| crate::naming::has_invalid_filename_char(&n.to_string_lossy()))
            || target_stem.is_empty()
            || target_stem.ends_with(['.', ' '])
            || crate::naming::is_windows_reserved_stem(target_stem)
        {
            return Err("Invalid destination filename.".into());
        }
        if !c.source.is_absolute()
            || !c.target.is_absolute()
            || c.source.parent() != c.target.parent()
            || c.source.extension() != c.target.extension()
            || c.source.file_name() == c.target.file_name()
        {
            return Err("Invalid rename record.".into());
        }
        if !sources.insert(key(&c.source)) || !targets.insert(key(&c.target)) {
            return Err(already_taken(&c.target));
        }
        if !identities_verified
            && !fs::symlink_metadata(&c.source)
                .is_ok_and(|m| m.file_type().is_file() && !is_reparse_or_symlink(&c.source, &m))
        {
            return Err(format!(
                "{} is gone. Click refresh to update the list.",
                short_name(&c.source)
            ));
        }
        let parent = c.target.parent().ok_or("Invalid rename record.")?;
        directories
            .entry(parent)
            .or_insert_with(|| read_dir_entries(parent));
    }
    for c in changes {
        let target_key = key(&c.target);
        if sources.contains(&target_key) {
            continue;
        }
        let parent = c.target.parent().ok_or("Invalid rename record.")?;
        let entries = directories.get(parent).and_then(|o| o.as_ref());
        let occupied = entries.map_or_else(
            || c.target.exists(),
            |d| {
                d.folded
                    .contains(&key(Path::new(c.target.file_name().unwrap())))
            },
        );
        if occupied {
            return Err(already_taken(&c.target));
        }
    }
    let mut staged_done: Vec<(&Change, &Path)> = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        if let Some(temp) = staging.get(i).and_then(|s| s.as_ref()) {
            if let Err(e) = move_no_replace(&c.source, temp) {
                let mut failures = Vec::new();
                for (prev, prev_temp) in staged_done.iter().rev() {
                    if let Err(re) = move_no_replace(prev_temp, &prev.source) {
                        failures.push(re.to_string());
                    }
                }
                return Err(not_renamed(&e, &failures));
            }
            staged_done.push((c, temp));
        }
    }
    let mut done: Vec<(&Change, Option<&Path>)> = Vec::with_capacity(changes.len());
    for (i, c) in changes.iter().enumerate() {
        let temp = staging.get(i).and_then(|s| s.as_deref());
        let from = temp.unwrap_or(&c.source);
        if let Err(e) = move_no_replace(from, &c.target) {
            let mut failures = Vec::new();
            for (prev, prev_temp) in done.iter().rev() {
                let back_to = (*prev_temp).unwrap_or(&prev.source);
                if let Err(re) = move_no_replace(&prev.target, back_to) {
                    failures.push(re.to_string());
                }
            }
            for (prev, prev_temp) in staged_done.iter().rev() {
                if let Err(re) = move_no_replace(prev_temp, &prev.source) {
                    failures.push(re.to_string());
                }
            }
            return Err(not_renamed(&e, &failures));
        }
        done.push((c, temp));
    }
    Ok(())
}
pub fn reverse(changes: &[Change]) -> Vec<Change> {
    changes
        .iter()
        .rev()
        .map(|c| Change {
            source: c.target.clone(),
            target: c.source.clone(),
        })
        .collect()
}
// A shared, OS-enforced lock prevents two app instances from replacing the same
// undo record during a batch. Windows releases this handle lock even on a crash.
fn journal_lock(history: &Path) -> Result<fs::File, String> {
    if let Some(parent) = history.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent)
            && is_reparse_or_symlink(parent, &meta)
        {
            return Err("Refusing to open undo lock through a symbolic link or junction.".into());
        }
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock_path = history.with_extension("lock");
    if let Ok(meta) = fs::symlink_metadata(&lock_path)
        && is_reparse_or_symlink(&lock_path, &meta)
    {
        return Err("Refusing to open undo lock through a symbolic link or junction.".into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(lock_path).map_err(|_| UNDO_IN_USE)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(UNDO_IN_USE.into());
        }
    }
    Ok(file)
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Identity {
    volume: u64,
    index: u64,
    size: u64,
    modified: u64,
    #[serde(default = "default_true")]
    stable_index: bool,
}
impl Identity {
    fn matches(&self, other: &Self) -> bool {
        let index_ok = !(self.stable_index && other.stable_index) || self.index == other.index;
        self.volume == other.volume
            && index_ok
            && self.size == other.size
            && self.modified == other.modified
    }
}
fn identity(path: &Path) -> Result<Identity, String> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle, GetVolumeInformationByHandleW,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES,
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(extended_path(path))
            .map_err(|e| e.to_string())?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // The file owns the live handle, and info is a correctly sized output buffer.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0
            || ((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                && is_name_surrogate_reparse_point(path))
        {
            return Err(format!("Not a regular file: {}", path.display()));
        }
        // FAT/FAT32/exFAT synthesize file indices from directory slot position, so
        // renaming a file to a longer name can change its index.
        let mut fs_name = [0u16; 32];
        let stable_index = unsafe {
            let ok = GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            );
            if ok == 0 {
                true
            } else {
                let len = fs_name
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(fs_name.len());
                let name = String::from_utf16_lossy(&fs_name[..len]).to_ascii_uppercase();
                !matches!(name.as_str(), "FAT" | "FAT32" | "EXFAT")
            }
        };
        Ok(Identity {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
            modified: ((info.ftLastWriteTime.dwHighDateTime as u64) << 32)
                | info.ftLastWriteTime.dwLowDateTime as u64,
            stable_index,
        })
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.file_type().is_file() || m.file_type().is_symlink() {
            return Err(format!("Not a regular file: {}", path.display()));
        }
        Ok(Identity {
            volume: m.dev(),
            index: m.ino(),
            size: m.len(),
            modified: m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |t| t.as_nanos() as u64),
            stable_index: true,
        })
    }
}
#[derive(Serialize, Deserialize)]
struct Journal {
    changes: Vec<Change>,
    identities: Vec<Identity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    staging: Vec<Option<PathBuf>>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedJournal {
    Current(Journal),
    Legacy(Vec<Change>),
}
fn read_journal(path: &Path) -> Result<SavedJournal, String> {
    serde_json::from_slice(&read_bounded(path, 64 * 1024 * 1024)?).map_err(|e| e.to_string())
}
pub fn rename_batch(changes: &[Change], history: &Path) -> Result<usize, String> {
    let _lock = journal_lock(history)?;
    let pending = history.with_extension("staged");
    if pending.exists() {
        return Err("The last rename was interrupted. Click Undo last batch first.".into());
    }
    let journal = Journal {
        changes: changes.to_vec(),
        identities: changes
            .iter()
            .map(|c| identity(&c.source))
            .collect::<Result<_, _>>()?,
        staging: plan_staging(changes),
    };
    let bytes = serde_json::to_vec(&journal).map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("That is too many files at once. Rename fewer.".into());
    }
    atomic_write(&pending, &bytes)?;
    if let Err(e) = apply_checked(changes, true, &journal.staging) {
        // Only discard recovery information when every source is still intact.
        if changes
            .iter()
            .zip(&journal.identities)
            .all(|(c, id)| identity(&c.source).is_ok_and(|cur| cur.matches(id)))
        {
            let _ = fs::remove_file(&pending);
        }
        return Err(e);
    }
    if let Err(e) = rename_with_retry(&pending, history) {
        let rollback = apply(&reverse(changes));
        if rollback.is_ok() {
            let _ = fs::remove_file(&pending);
        }
        return Err(match rollback {
            Ok(()) => format!("Nothing was renamed. ({e})"),
            Err(left) => not_renamed(&e, &[left]),
        });
    }
    Ok(changes.len())
}
pub fn undo(history: &Path) -> Result<usize, String> {
    undo_with_changes(history).map(|changes| changes.len())
}
pub fn undo_with_changes(history: &Path) -> Result<Vec<Change>, String> {
    let _lock = journal_lock(history)?;
    let pending = history.with_extension("staged");
    let staged = pending.exists();
    let record = if staged { &pending } else { history };
    let saved = read_journal(record)?;
    let changes = match &saved {
        SavedJournal::Legacy(changes) => reverse(changes),
        SavedJournal::Current(journal) => {
            if journal.changes.len() != journal.identities.len() {
                return Err("Invalid undo record.".into());
            }
            let mut dirs: HashMap<&Path, Option<DirEntries>> = HashMap::new();
            for (i, c) in journal.changes.iter().enumerate() {
                if let Some(parent) = c.source.parent() {
                    dirs.entry(parent)
                        .or_insert_with(|| read_dir_entries(parent));
                }
                if let Some(Some(temp)) = journal.staging.get(i)
                    && let Some(parent) = temp.parent()
                {
                    dirs.entry(parent)
                        .or_insert_with(|| read_dir_entries(parent));
                }
            }
            let has_exact = |dirs: &HashMap<&Path, Option<DirEntries>>, p: &Path| {
                let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
                    return false;
                };
                dirs.get(parent)
                    .and_then(|o| o.as_ref())
                    .map_or_else(|| p.exists(), |d| d.exact.contains(name))
            };
            let has_folded = |dirs: &HashMap<&Path, Option<DirEntries>>, p: &Path| {
                let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
                    return false;
                };
                dirs.get(parent)
                    .and_then(|o| o.as_ref())
                    .map_or_else(|| p.exists(), |d| d.folded.contains(&key(Path::new(name))))
            };
            let batch_targets: HashSet<String> =
                journal.changes.iter().map(|c| key(&c.target)).collect();
            let mut reverse = Vec::with_capacity(journal.changes.len());
            // Validate the whole batch before changing anything. Already restored
            // entries are skipped, allowing recovery after an interrupted undo.
            for (i, (c, id)) in journal
                .changes
                .iter()
                .zip(&journal.identities)
                .enumerate()
                .rev()
            {
                let temp = journal.staging.get(i).and_then(|s| s.as_deref());
                let same_folded = key(&c.source) == key(&c.target);
                let source_slot_reusable = same_folded
                    || !has_folded(&dirs, &c.source)
                    || batch_targets.contains(&key(&c.source));
                if has_exact(&dirs, &c.target)
                    && identity(&c.target).is_ok_and(|cur| cur.matches(id))
                    && source_slot_reusable
                {
                    reverse.push(Change {
                        source: c.target.clone(),
                        target: c.source.clone(),
                    });
                } else if let Some(temp) = temp
                    && has_exact(&dirs, temp)
                    && identity(temp).is_ok_and(|cur| cur.matches(id))
                    && source_slot_reusable
                {
                    reverse.push(Change {
                        source: temp.to_path_buf(),
                        target: c.source.clone(),
                    });
                } else if !(has_exact(&dirs, &c.source)
                    && identity(&c.source).is_ok_and(|cur| cur.matches(id))
                    && (same_folded || !has_folded(&dirs, &c.target)))
                {
                    return Err(format!(
                        "{} was changed or moved since, so nothing was undone.",
                        short_name(&c.target)
                    ));
                }
            }
            reverse
        }
    };
    if !changes.is_empty() {
        let staging = plan_staging(&changes);
        apply_checked(
            &changes,
            matches!(saved, SavedJournal::Current(_)),
            &staging,
        )?;
    }
    if staged {
        // A crash can occur after the committed record is saved but before the
        // stage is removed. Remove the matching record after recovery only.
        if let (SavedJournal::Current(a), Ok(SavedJournal::Current(b))) =
            (&saved, read_journal(history))
            && a.changes == b.changes
            && a.identities == b.identities
        {
            fs::remove_file(history).map_err(|e| e.to_string())?;
        }
    }
    fs::remove_file(record).map_err(|e| e.to_string())?;
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ars-test-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn everyday_names_give_the_right_episode() {
        let root = PathBuf::from(if cfg!(windows) {
            r"C:\Videos\Show"
        } else {
            "/v/Show"
        });
        let named = |file: &str| {
            let files = [root.join(file)];
            let rows = plan(&root, "X", &files, &Settings::default()).unwrap();
            let row = &rows[0];
            row.target.is_some().then(|| {
                let stem = row.output.rsplit_once('.').unwrap().0;
                stem.strip_prefix("X ").unwrap_or(stem).to_owned()
            })
        };
        for (file, expected) in [
            ("[SubsPlease] Show - 05 (1080p) [ABCD1234].mkv", "S01E05"),
            // A second release of the same episode.
            ("[Group] Show - 05v2 [1080p].mkv", "S01E05"),
            ("Show 05v2.mkv", "S01E05"),
            ("Show S01E05v2.mkv", "S01E05"),
            // Shows past episode 1000, but not years.
            (
                "[SubsPlease] Show - 1071 (1080p) [ABCD1234].mkv",
                "S01E1071",
            ),
            ("Show.S01E1071.1080p.WEB.mkv", "S01E1071"),
            ("Show Episode 1071.mkv", "S01E1071"),
            ("Show EP1071 [720p].mkv", "S01E1071"),
            ("[Group][Show][1071][1080P].mp4", "S01E1071"),
            // Other ways to write the number.
            ("[Group][Show][05][BIG5][1080P].mp4", "S01E05"),
            ("Show [05][1080p].mkv", "S01E05"),
            ("Show [12 END].mkv", "S01E12"),
            ("Show_-_05_(720p).mkv", "S01E05"),
            ("Show_05.mkv", "S01E05"),
            ("Show-05.mkv", "S01E05"),
            ("Show #05.mkv", "S01E05"),
            ("第05話.mkv", "S01E05"),
            ("Show 第5集.mp4", "S01E05"),
            ("Show 5화.mp4", "S01E05"),
            ("01 - The Title.mkv", "S01E01"),
            ("Show S2 - 05 [1080p].mkv", "S02E05"),
            // Extra episodes are not the first episode of the season.
            ("Show - OVA 1.mkv", "S00E01"),
            ("[Group] Show - SP2 [1080p].mkv", "S00E02"),
            ("Show Special 3.mkv", "S00E03"),
            // Several episodes in one file.
            ("Show.S01E01E02.1080p.mkv", "S01E01-E02"),
            ("Show S01E01-E02.mkv", "S01E01-E02"),
            ("Show S01E01-E02-E03.mkv", "S01E01-E03"),
        ] {
            assert_eq!(named(file).as_deref(), Some(expected), "{file}");
        }
        for file in [
            "Show - 2024.mkv",
            "2012.mkv",
            "Show 1080p.mkv",
            "Show 1920x1080.mkv",
            "Show - 5.5.mkv",
            "IMG_1234.MOV",
            "VID_20240115_143022.mp4",
            "2024-01-15 14-30-22.mkv",
            "Show H-264 WEB.mkv",
            "[720] Show.mkv",
        ] {
            assert_eq!(named(file), None, "{file}");
        }
    }
    #[test]
    fn renamed_extras_and_double_episodes_stay_as_they_are() {
        let root = PathBuf::from(if cfg!(windows) {
            r"C:\Videos\Show"
        } else {
            "/v/Show"
        });
        let settings = Settings {
            number_format: "[Show] [S01E01] - [Title]".into(),
            ..Settings::default()
        };
        // An extra says nothing about the season of the files beside it.
        let files = [
            "Show S02E01-E02 - Two.mkv",
            "Show S00E01.mkv",
            "Show - 03.mkv",
        ];
        let files = files.map(|n| root.join(n));
        let rows = plan(&root, "Show", &files, &settings).unwrap();
        assert_eq!(rows[0].status, "No change", "{}", rows[0].output);
        assert_eq!(rows[1].status, "No change", "{}", rows[1].output);
        assert_eq!(rows[2].output, "Show S02E03.mkv");
    }
    #[test]
    fn a_folder_that_is_a_link_is_opened_where_it_really_is() {
        let root = fixture();
        let real = root.join("Disk").join("Videos");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("Show - 01.mkv"), b"video").unwrap();
        let link = root.join("Videos");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&link, &real])
                .output()
                .unwrap();
            assert!(made.status.success());
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(scan(&link, &Settings::default()).is_err());
        let found = real_folder(&link);
        assert_eq!(
            key(&found),
            key(&fs::canonicalize(&real).map_or(real.clone(), |p| {
                PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))
            }))
        );
        assert_eq!(scan(&found, &Settings::default()).unwrap().len(), 1);
        let files = in_real_folders(vec![link.join("Show - 01.mkv"), root.join("other.mkv")]);
        assert_eq!(files[0], found.join("Show - 01.mkv"));
        assert_eq!(files[1], root.join("other.mkv"));
        #[cfg(windows)]
        fs::remove_dir(&link).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn interrupted_batch_and_undo_recover_without_touching_contents() {
        let root = fixture();
        let changes: Vec<_> = (0..3)
            .map(|i| Change {
                source: root.join(format!("old{i}.mkv")),
                target: root.join(format!("new{i}.mkv")),
            })
            .collect();
        for (i, c) in changes.iter().enumerate() {
            fs::write(&c.source, format!("video{i}")).unwrap();
        }
        let journal = Journal {
            identities: changes
                .iter()
                .map(|c| identity(&c.source).unwrap())
                .collect(),
            changes: changes.clone(),
            staging: Vec::new(),
        };
        let history = root.join("history.json");
        atomic_write(
            &history.with_extension("staged"),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        move_no_replace(&changes[0].source, &changes[0].target).unwrap();
        assert!(rename_batch(&changes, &history).is_err());
        assert_eq!(undo(&history).unwrap(), 1);
        for (i, c) in changes.iter().enumerate() {
            assert_eq!(fs::read_to_string(&c.source).unwrap(), format!("video{i}"));
        }
        rename_batch(&changes, &history).unwrap();
        move_no_replace(&changes[1].target, &changes[1].source).unwrap();
        assert_eq!(undo(&history).unwrap(), 2);
        assert!(
            changes
                .iter()
                .all(|c| c.source.exists() && !c.target.exists())
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn undo_rejects_modified_file_and_preserves_history() {
        let root = fixture();
        let c = Change {
            source: root.join("old.mkv"),
            target: root.join("new.mkv"),
        };
        fs::write(&c.source, b"video").unwrap();
        let history = root.join("history.json");
        rename_batch(std::slice::from_ref(&c), &history).unwrap();
        fs::write(&c.target, b"replacement content").unwrap();
        assert!(undo(&history).is_err());
        assert!(!c.source.exists() && history.exists());
        assert_eq!(fs::read(&c.target).unwrap(), b"replacement content");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_undo_and_durable_settings_remain_compatible() {
        let root = fixture();
        let history = root.join("history.json");
        let c = Change {
            source: root.join("old.mkv"),
            target: root.join("new.mkv"),
        };
        fs::write(&c.target, b"legacy").unwrap();
        fs::write(&history, serde_json::to_vec(&vec![c.clone()]).unwrap()).unwrap();
        assert_eq!(undo(&history).unwrap(), 1);
        let settings = root.join("settings.json");
        Settings::default().save(&settings).unwrap();
        let s = Settings {
            dark_mode: false,
            ..Settings::default()
        };
        s.save(&settings).unwrap();
        assert!(!Settings::load(&settings).dark_mode);
        assert!(
            fs::read_dir(&root).unwrap().all(|e| !e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "tmp"))
        );
        fs::write(&settings, vec![b' '; 65537]).unwrap();
        assert_eq!(Settings::load(&settings), Settings::default());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn concurrent_instances_cannot_share_undo_lock() {
        let root = fixture();
        let history = root.join("history.json");
        let lock = journal_lock(&history).unwrap();
        assert!(journal_lock(&history).is_err());
        drop(lock);
        assert!(journal_lock(&history).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn manual_number_overflow_and_extension_changes_are_rejected() {
        let root = fixture();
        let a = root.join("one.mkv");
        let b = root.join("two.mkv");
        let settings = Settings {
            auto_detect: false,
            manual_numbering: true,
            first_episode: u32::MAX,
            ..Default::default()
        };
        assert!(plan(&root, "Show", &[a.clone(), b], &settings).is_err());
        fs::write(&a, b"video").unwrap();
        assert!(
            apply(&[Change {
                source: a.clone(),
                target: root.join("one.exe")
            }])
            .is_err()
        );
        assert!(a.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn multiple_container_choices_are_independent_and_clear_means_unfiltered() {
        let root = fixture();
        for name in ["E01.mkv", "E02.mp4", "E03.MOV"] {
            fs::write(root.join(name), b"video").unwrap();
        }
        let mut settings = Settings::default();
        assert!(settings.filter_extensions.is_empty());
        assert_eq!(scan(&root, &settings).unwrap().len(), 3);
        assert_eq!(settings.container_mask(), 0);
        settings.toggle_all_containers();
        assert_eq!(
            settings.filter_extensions.len(),
            settings.home_filter_options.len()
        );
        assert_eq!(settings.container_mask(), (1_u32 << 6) - 1);
        assert_eq!(scan(&root, &settings).unwrap().len(), 3);
        settings.toggle_all_containers();
        assert!(settings.filter_extensions.is_empty());
        settings.toggle_container("mkv");
        assert_eq!(scan(&root, &settings).unwrap(), vec![root.join("E01.mkv")]);
        settings.toggle_container("mp4");
        assert_eq!(scan(&root, &settings).unwrap().len(), 2);
        assert!(settings.container_selected("mkv") && settings.container_selected("mp4"));
        let path = root.join("settings.json");
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).filter_extensions, vec!["mkv", "mp4"]);
        settings.toggle_container("mkv");
        assert_eq!(scan(&root, &settings).unwrap(), vec![root.join("E02.mp4")]);
        settings.toggle_container("mp4");
        assert!(settings.filter_extensions.is_empty());
        assert_eq!(scan(&root, &settings).unwrap().len(), 3);
        fs::write(&path, r#"{"FilterExtension":"MOV"}"#).unwrap();
        assert_eq!(Settings::load(&path).filter_extensions, vec!["mov"]);
        fs::write(&path, r#"{"Mkv":false,"Mp4":false,"OtherVideo":false}"#).unwrap();
        assert!(Settings::load(&path).filter_extensions.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn configuration_visibility_is_separate_from_active_filters() {
        let root = fixture();
        fs::write(root.join("E01.mkv"), b"video").unwrap();
        fs::write(root.join("E02.wmv"), b"video").unwrap();
        let mut settings = Settings::default();
        assert_eq!(
            settings.home_filter_options,
            vec!["mkv", "mp4", "mov", "avi", "webm", "m4v"]
        );
        assert!(settings.filter_extensions.is_empty());
        assert!(!settings.container_visible("wmv"));
        assert_eq!(scan(&root, &settings).unwrap().len(), 2);
        settings.toggle_container_visibility("wmv");
        assert!(settings.container_visible("wmv") && settings.filter_extensions.is_empty());
        settings.toggle_container("wmv");
        assert_eq!(scan(&root, &settings).unwrap(), vec![root.join("E02.wmv")]);
        settings.toggle_container_visibility("wmv");
        assert!(!settings.container_visible("wmv") && settings.filter_extensions.is_empty());
        assert_eq!(scan(&root, &settings).unwrap().len(), 2);
        settings.home_filter_options = VIDEO_CONTAINERS
            .iter()
            .map(|(ext, _)| (*ext).to_owned())
            .collect();
        settings.toggle_all_containers();
        assert_eq!(settings.filter_extensions.len(), VIDEO_CONTAINERS.len());
        settings.toggle_all_containers();
        settings.home_filter_options.clear();
        let path = root.join("visibility.json");
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert!(loaded.home_filter_options.is_empty() && loaded.filter_extensions.is_empty());
        assert_eq!(scan(&root, &loaded).unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn expanded_video_containers_obey_filters_and_preserve_extensions() {
        let root = fixture();
        for extension in OTHER_VIDEO_EXTENSIONS {
            fs::write(root.join(format!("Raw E01.{extension}")), b"video").unwrap();
        }
        fs::write(root.join("Raw E02.MOV"), b"video").unwrap();
        fs::write(root.join("ignore.txt"), b"text").unwrap();
        let files = scan(&root, &Settings::default()).unwrap();
        assert_eq!(files.len(), OTHER_VIDEO_EXTENSIONS.len() + 1);
        let rows = plan(&root, "Show", &files, &Settings::default()).unwrap();
        for row in rows {
            assert_eq!(row.source.extension(), row.target.unwrap().extension());
        }
        let settings = Settings {
            filter_extensions: vec!["mkv".into()],
            ..Default::default()
        };
        assert!(scan(&root, &settings).unwrap().is_empty());
        let mut individual = Settings::default();
        individual.toggle_container("mov");
        let selected = scan(&root, &individual).unwrap();
        assert_eq!(selected.len(), 2);
        assert!(
            selected
                .iter()
                .all(|p| p.extension().unwrap().eq_ignore_ascii_case("mov"))
        );
        let settings_path = root.join("individual-settings.json");
        individual.save(&settings_path).unwrap();
        let mut restored = Settings::load(&settings_path);
        assert_eq!(scan(&root, &restored).unwrap(), selected);
        restored.toggle_container("mov");
        assert_eq!(scan(&root, &restored).unwrap().len(), files.len());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn movies_have_separate_names_formats_and_manual_numbering() {
        let root = fixture();
        let movie = root.join("[Group] Example Movie 1080p x265.MKV");
        let movie2 = root.join("[Group] A Silent Voice (Movie) (BD 1080p).MOV");
        let ep1 = root.join("Episode one.mp4");
        let ep2 = root.join("Episode two.mp4");
        for p in [&movie, &movie2, &ep1, &ep2] {
            fs::write(p, b"original video contents").unwrap();
        }
        let settings = Settings {
            auto_detect: false,
            manual_numbering: true,
            first_episode: 9,
            ..Default::default()
        };
        let files = vec![ep1.clone(), movie.clone(), movie2.clone(), ep2.clone()];
        let rows = plan(&root, "Series", &files, &settings).unwrap();
        assert_eq!(rows[0].output, "Series S01E09.mp4");
        assert_eq!(rows[1].output, "Example.MKV");
        assert_eq!(rows[2].output, "A Silent Voice.MOV");
        assert_eq!(rows[3].output, "Series S01E10.mp4");
        assert_eq!(rows[1].kind, MediaKind::Movie);
        assert_eq!(
            media_kind(&root.join("Moviemaker E01.mkv")),
            MediaKind::Episode
        );
        let movie_suffix_settings = Settings {
            movie_format: "[Movie Name] Movie".into(),
            ..settings.clone()
        };
        let rows = plan(&root, "Series", &files, &movie_suffix_settings).unwrap();
        assert_eq!(rows[1].output, "Example Movie.MKV");
        assert_eq!(rows[2].output, "A Silent Voice Movie.MOV");
        let history = root.join("undo.json");
        let changes: Vec<_> = rows
            .iter()
            .map(|r| Change {
                source: r.source.clone(),
                target: r.target.clone().unwrap(),
            })
            .collect();
        rename_batch(&changes, &history).unwrap();
        let renamed: Vec<_> = changes.iter().map(|c| c.target.clone()).collect();
        let refreshed = plan(&root, "Series", &renamed, &movie_suffix_settings).unwrap();
        assert_eq!(refreshed[1].kind, MediaKind::Movie);
        assert_eq!(refreshed[1].status, "No change");
        assert_eq!(fs::read(&renamed[1]).unwrap(), b"original video contents");
        undo(&history).unwrap();
        assert!(files.iter().all(|p| p.exists()));
        let movie_only = plan(&root, "", std::slice::from_ref(&movie), &settings).unwrap();
        assert_eq!(movie_only[0].output, "Example.MKV");
        let custom = Settings {
            movie_format: "[Movie][Space]-[Space][Movie Name]".into(),
            ..settings
        };
        assert_eq!(
            plan(&root, "", &[movie], &custom).unwrap()[0].output,
            "Movie - Example.MKV"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn sparse_existing_numbers_are_preserved_with_detection_on_or_off() {
        let root = fixture();
        let episodes = [1, 4, 8, 9, 12, 17, 19, 20];
        for episode in episodes {
            fs::write(
                root.join(format!("Demon Slayer S01E{episode:02}.mp4")),
                b"fixture",
            )
            .unwrap();
        }
        let film =
            "Kimetsu no Yaiba - Demon Slayer - Mugen Train (2020) [1080p][Dual Audio][JP+ENG].mp4";
        fs::write(root.join(film), b"movie fixture").unwrap();
        let files = scan(&root, &Settings::default()).unwrap();
        for auto_detect in [false, true] {
            let settings = Settings {
                auto_detect,
                ..Default::default()
            };
            let rows = plan(&root, "Demon Slayer", &files, &settings).unwrap();
            assert_eq!(rows.len(), 9);
            for row in rows.iter().filter(|r| r.original != film) {
                assert_eq!(row.output, row.original);
                assert_eq!(row.status, "No change");
                assert!(!row.ready && !row.included);
            }
            let unknown = rows.iter().find(|r| r.original == film).unwrap();
            assert!(unknown.target.is_none() && !unknown.ready);
            assert!(rows.iter().all(|r| r.status != "Name conflict"));
        }
        let settings = Settings {
            auto_detect: false,
            manual_numbering: true,
            first_episode: 50,
            ..Default::default()
        };
        let renamed = plan(&root, "New name", &files[..8], &settings).unwrap();
        assert!(renamed.iter().any(|r| r.output == "New name S01E19.mp4"));
        assert!(renamed.iter().any(|r| r.output == "New name S01E20.mp4"));
        for episode in [480, 720] {
            let name = format!("Demon Slayer S02E{episode}.mkv");
            let row = plan(&root, "Demon Slayer", &[root.join(&name)], &settings).unwrap();
            assert_eq!(row[0].output, name);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn old_detection_off_settings_do_not_enable_sequential_numbering() {
        let root = fixture();
        let config = root.join("settings.json");
        fs::write(&config, br#"{"AutoDetect":false,"FirstEpisode":1}"#).unwrap();
        let settings = Settings::load(&config);
        assert!(!settings.manual_numbering);
        let rows = plan(&root, "Show", &[root.join("Unknown clip.mp4")], &settings).unwrap();
        assert!(rows[0].target.is_none() && !rows[0].ready);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn separated_season_episode_and_noop_status_match_reported_filenames() {
        let root = fixture();
        let filename = "[Moozzi2] Kuroko no Basket S3 - 23 [ 73 ] (BD 1920x1080 x.264 Flac)-23.mp4";
        let p = root.join(filename);
        fs::write(&p, b"fixture").unwrap();
        for auto_detect in [true, false] {
            let settings = Settings {
                auto_detect,
                ..Default::default()
            };
            let rows = plan(
                &root,
                "Kuroko no Basket",
                std::slice::from_ref(&p),
                &settings,
            )
            .unwrap();
            assert_eq!(rows[0].output, "Kuroko no Basket S03E23.mp4");
            assert!(rows[0].ready);
        }
        let named = root.join("Kuroko no Basket S01E19.mp4");
        fs::write(&named, b"fixture").unwrap();
        let unchanged = plan(
            &root,
            "Kuroko no Basket",
            std::slice::from_ref(&named),
            &Settings::default(),
        )
        .unwrap();
        assert_eq!(unchanged[0].status, "No change");
        assert!(!unchanged[0].ready && !unchanged[0].included);
        let changed = plan(&root, "Kuroko no Basuke", &[named], &Settings::default()).unwrap();
        assert_eq!(changed[0].status, "Title changed");
        assert!(changed[0].ready);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn manual_movie_markers_persist_and_follow_rename_and_undo() {
        let root = fixture();
        let file = root.join("Mugen Train (2020) [1080p].mp4");
        fs::write(&file, b"video contents").unwrap();
        let store = root.join("media-markers.json");
        let mut markers = MediaMarkers::new();
        markers.insert(media_marker_key(&file), MediaKind::Movie.into());
        save_media_markers(&store, &markers).unwrap();
        let mut markers = load_media_markers(&store);
        let settings = Settings {
            movie_format: "[Movie Name]".into(),
            ..Default::default()
        };
        let rows =
            plan_with_markers(&root, "", std::slice::from_ref(&file), &settings, &markers).unwrap();
        assert_eq!(rows[0].kind, MediaKind::Movie);
        assert_eq!(rows[0].output, "Mugen Train (2020).mp4");
        assert!(rows[0].ready);
        let changes = vec![Change {
            source: file.clone(),
            target: rows[0].target.clone().unwrap(),
        }];
        let history = root.join("undo.json");
        rename_batch(&changes, &history).unwrap();
        move_media_markers(&mut markers, &changes);
        assert!(markers.contains_key(&media_marker_key(&changes[0].target)));
        assert!(!markers.contains_key(&media_marker_key(&file)));
        save_media_markers(&store, &markers).unwrap();
        let markers_from_disk = load_media_markers(&store);
        assert_eq!(
            marked_media_kind(&changes[0].target, &markers_from_disk),
            MediaKind::Movie
        );
        let undo_changes = undo_with_changes(&history).unwrap();
        move_media_markers(&mut markers, &undo_changes);
        assert_eq!(marked_media_kind(&file, &markers), MediaKind::Movie);
        assert!(!markers.contains_key(&media_marker_key(&changes[0].target)));
        assert_eq!(fs::read(&file).unwrap(), b"video contents");
        let upper = PathBuf::from(file.to_string_lossy().to_uppercase());
        assert_eq!(
            marked_media_kind(&upper, &markers),
            if cfg!(windows) {
                MediaKind::Movie
            } else {
                MediaKind::Episode
            }
        );
        markers.remove(&media_marker_key(&file));
        assert_eq!(marked_media_kind(&file, &markers), MediaKind::Episode);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn episode_markers_override_movie_names_and_persist_numbers_through_undo() {
        let root = fixture();
        let source = root.join("Movie clip without number.mp4");
        fs::write(&source, b"unchanged content").unwrap();
        let mut markers = MediaMarkers::new();
        markers.insert(media_marker_key(&source), MediaOverride::episode(4, 19));
        let settings = Settings {
            auto_detect: false,
            ..Default::default()
        };
        let row = plan_with_markers(
            &root,
            "Show",
            std::slice::from_ref(&source),
            &settings,
            &markers,
        )
        .unwrap()
        .remove(0);
        assert_eq!(row.kind, MediaKind::Episode);
        assert_eq!(row.output, "Show S04E19.mp4");
        let history = root.join("undo.json");
        let changes = vec![Change {
            source: source.clone(),
            target: row.target.unwrap(),
        }];
        rename_batch(&changes, &history).unwrap();
        move_media_markers(&mut markers, &changes);
        let store = root.join("markers.json");
        save_media_markers(&store, &markers).unwrap();
        let mut loaded = load_media_markers(&store);
        assert_eq!(
            loaded[&media_marker_key(&changes[0].target)].numbering(),
            Some((4, 19))
        );
        let reversed = undo_with_changes(&history).unwrap();
        move_media_markers(&mut loaded, &reversed);
        let refreshed = plan_with_markers(
            &root,
            "Show",
            std::slice::from_ref(&source),
            &settings,
            &loaded,
        )
        .unwrap();
        assert_eq!(refreshed[0].output, "Show S04E19.mp4");
        assert_eq!(fs::read(&source).unwrap(), b"unchanged content");
        let legacy = serde_json::json!([{"Path":source,"Kind":"Episode"}]);
        fs::write(&store, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let legacy = load_media_markers(&store);
        assert_eq!(legacy[&media_marker_key(&source)].kind, MediaKind::Episode);
        let numbered = root.join("Movie - Ep 23.mp4");
        let mut legacy = MediaMarkers::new();
        legacy.insert(media_marker_key(&numbered), MediaKind::Episode.into());
        assert_eq!(
            plan_with_markers(&root, "Show", &[numbered], &settings, &legacy).unwrap()[0].output,
            "Show S01E23.mp4"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn formats_and_manual() {
        let root = fixture();
        let s2 = root.join("s2");
        fs::create_dir(&s2).unwrap();
        for n in [
            "Ep-02 Title.mkv",
            "Show - 13.mkv",
            "Show S03E04.mp4",
            "Movie.mkv",
        ] {
            fs::write(s2.join(n), n).unwrap()
        }
        let files = scan(&root, &Settings::default()).unwrap();
        let rows = plan(&root, "Show", &files, &Settings::default()).unwrap();
        assert!(rows.iter().any(|r| r.output == "Show S02E02.mkv"));
        assert!(rows.iter().any(|r| r.output == "Show S02E13.mkv"));
        assert!(rows.iter().any(|r| r.output == "Show S03E04.mp4"));
        assert_eq!(rows.iter().filter(|r| r.status == "Skipped").count(), 1);
        let p = Settings {
            auto_detect: false,
            manual_numbering: true,
            default_season: 7,
            first_episode: 5,
            ..Default::default()
        };
        assert!(
            plan(&root, "Show", &files, &p).unwrap()[0]
                .output
                .contains("S07E05")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_settings_and_journal() {
        let root = fixture();
        let path = root.join("settings.json");
        fs::write(&path,r##"{"DarkMode":false,"AccentHex":"#FF0000","AutoDetect":true,"DefaultSeason":3,"LastFolder":null}"##).unwrap();
        let s = Settings::load(&path);
        assert!(!s.dark_mode);
        assert!(s.animations);
        assert!(s.clear_series_on_empty);
        assert_eq!(s.number_format, crate::naming::DEFAULT_FORMAT);
        assert_eq!(s.zoom_percent, 100);
        assert_eq!(s.default_season, 3);
        let a = root.join("old.mkv");
        let b = root.join("new.mkv");
        fs::write(&a, b"contents").unwrap();
        let changes = vec![Change {
            source: a.clone(),
            target: b.clone(),
        }];
        let h = root.join("history.json");
        rename_batch(&changes, &h).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"contents");
        undo(&h).unwrap();
        assert!(a.exists());
        assert!(!b.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn existing_saved_formats_migrate_once_without_changing_names() {
        let root = fixture();
        let path = root.join("settings.json");
        fs::write(&path, r#"{"NumberFormat":"[S][E]"}"#).unwrap();
        let settings = Settings::load(&path);
        let source = root.join("Raw S02E09.mkv");
        assert_eq!(
            plan(&root, "Ars", &[source], &settings).unwrap()[0].output,
            "Ars S02E09.mkv"
        );
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).number_format, settings.number_format);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn episode_titles_are_cleaned_and_survive_custom_format_refresh() {
        let root = fixture();
        let settings = Settings {
            number_format: "[Series Name][Space][Num][S][SeaNum][E][EpsNum][Space][Episode Name]"
                .into(),
            ..Default::default()
        };
        let source = root
            .join("[Group] Tamako Market E09 She's the Cute Girl from the Mochi Shop [1080p].MKV");
        let rows = plan(&root, "Tamako Market", &[source], &settings).unwrap();
        assert_eq!(
            rows[0].output,
            "Tamako Market S01E09 She's the Cute Girl from the Mochi Shop.MKV"
        );
        let refreshed = plan(
            &root,
            "Tamako Market",
            &[rows[0].target.clone().unwrap()],
            &settings,
        )
        .unwrap();
        assert_eq!(refreshed[0].output, rows[0].output);
        assert_eq!(refreshed[0].status, "No change");
        let no_title = root.join("Tamako Market S01E19 [1080p].mkv");
        assert!(
            episode_name(
                &no_title,
                &crate::naming::Format::parse(&settings.number_format).unwrap()
            )
            .is_empty()
        );
        let row = plan(&root, "Tamako Market", &[no_title], &settings)
            .unwrap()
            .remove(0);
        assert_eq!(row.output, "Tamako Market S01E19.mkv");
        let custom = Settings {
            number_format: "[Series Name][Space][Num][Episode][Space][EpsNum][Space][Episode Name]"
                .into(),
            ..Default::default()
        };
        let source = root.join("Ars Episode 09 Battle S99E99.mkv");
        let row = plan(&root, "Ars", &[source], &custom).unwrap().remove(0);
        assert_eq!(row.output, "Ars Episode 09 Battle S99E99.mkv");
        assert_eq!(row.status, "No change");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn original_name_and_missing_titles_do_not_require_series_or_invent_numbers() {
        let root = fixture();
        let settings = Settings {
            number_format: "[Original Name]".into(),
            movie_format: "[Original Name]".into(),
            ..Default::default()
        };
        let rows = plan(
            &root,
            "",
            &[
                root.join("Original  recording.mp4"),
                root.join("Original  Movie.mkv"),
            ],
            &settings,
        )
        .unwrap();
        assert_eq!(rows[0].output, "Original  recording.mp4");
        assert_eq!(rows[1].output, "Original  Movie.mkv");
        assert!(rows.iter().all(|r| r.status == "No change"));
        let settings = Settings {
            number_format: "[Episode Name]".into(),
            ..Default::default()
        };
        let row = plan(&root, "", &[root.join("S01E09.mkv")], &settings)
            .unwrap()
            .remove(0);
        assert!(!row.ready && row.target.is_none());
        assert_eq!(row.status, "Needs input");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn custom_formats_preserve_detection_extensions_and_undo() {
        let root = fixture();
        let file = root.join("Original S02E09.MP4");
        fs::write(&file, b"unchanged video").unwrap();
        let settings = Settings {
            number_format:
                "[Series Name][Space][FixNum]Part [SeaNum][Space]-[Space][Episode][EpsNum]".into(),
            ..Default::default()
        };
        let rows = plan(&root, "Show", std::slice::from_ref(&file), &settings).unwrap();
        assert_eq!(rows[0].output, "Show Part 2 - Episode9.MP4");
        let target = rows[0].target.clone().unwrap();
        let history = root.join("undo.json");
        rename_batch(
            &[Change {
                source: file.clone(),
                target: target.clone(),
            }],
            &history,
        )
        .unwrap();
        let refreshed = plan(&root, "Show", std::slice::from_ref(&target), &settings).unwrap();
        assert_eq!(refreshed[0].status, "No change");
        assert_eq!(refreshed[0].output, rows[0].output);
        assert_eq!(fs::read(&target).unwrap(), b"unchanged video");
        undo(&history).unwrap();
        assert!(file.exists());
        let manual = Settings {
            auto_detect: false,
            manual_numbering: true,
            default_season: 3,
            first_episode: 7,
            number_format: "[Series Name][Space][FixNum][S][SeaNum][Space][E][EpsNum]".into(),
            ..Default::default()
        };
        assert_eq!(
            plan(&root, "Show", &[file], &manual).unwrap()[0].output,
            "Show S2 E9.MP4"
        );
        let short = Settings {
            number_format: "[Num][E][EpsNum]".into(),
            ..Default::default()
        };
        let a = root.join("Old S01E09.mkv");
        let b = root.join("Old S02E09.mkv");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        let conflicts = plan(&root, "Show", &[a, b], &short).unwrap();
        assert!(
            conflicts
                .iter()
                .all(|r| !r.ready && !r.included && r.status == "Name conflict")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn guessed_names_omit_parenthesized_metadata() {
        for (folder, expected) in [
            (
                r"E:\Anime\Cyberpunk Edgerunners (Series)",
                "Cyberpunk Edgerunners",
            ),
            (r"E:\Anime\Show (2026) (Dual Audio)\s2", "Show"),
            (r"E:\Anime\Show (BD (1080p)) Season 2", "Show"),
            (r"E:\Anime\A (note) B", "A B"),
        ] {
            let folder = folder.replace('\\', "/");
            assert_eq!(guess_name(Path::new(&folder)), expected);
        }
        let rows = plan(
            Path::new(r"E:\Anime\Show"),
            "My (Custom) Name",
            &[PathBuf::from(r"E:\Anime\Show\E01.mkv")],
            &Settings::default(),
        )
        .unwrap();
        assert_eq!(rows[0].output, "My (Custom) Name S01E01.mkv");
    }
    #[test]
    fn conflicts_never_overwrite() {
        let root = fixture();
        let a = root.join("a.mkv");
        let b = root.join("b.mkv");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        assert!(
            apply(&[Change {
                source: a.clone(),
                target: b.clone()
            }])
            .is_err()
        );
        assert_eq!(fs::read(&a).unwrap(), b"a");
        assert_eq!(fs::read(&b).unwrap(), b"b");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ambiguous_and_invalid() {
        let root = fixture();
        for n in ["A S02E01.mkv", "A S03E02.mkv", "Ep-03.mkv"] {
            fs::write(root.join(n), "").unwrap()
        }
        let files = scan(&root, &Settings::default()).unwrap();
        let rows = plan(&root, "Show", &files, &Settings::default()).unwrap();
        assert!(
            rows.iter().any(|r| r.output == "Season is ambiguous"),
            "{rows:?}"
        );
        assert!(plan(&root, "", &files, &Settings::default()).is_err());
        assert!(plan(&root, "Bad:name", &files, &Settings::default()).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn filters_and_natural_sort() {
        let root = fixture();
        fs::create_dir(root.join("sub")).unwrap();
        for n in ["raw1.mkv", "raw10.mkv", "raw2.mkv"] {
            fs::write(root.join(n), "").unwrap()
        }
        fs::write(root.join("sub/extra.mp4"), "").unwrap();
        let p = Settings {
            subfolders: false,
            ..Default::default()
        };
        let files = scan(&root, &p).unwrap();
        assert_eq!(files.len(), 3);
        assert!(files[1].ends_with("raw2.mkv"));
        let p = Settings {
            filter_extensions: vec!["mp4".into()],
            ..Default::default()
        };
        assert_eq!(scan(&root, &p).unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn case_only_shift_swap_and_cascading_conflict_renames() {
        let root = fixture();
        let lower = root.join("show s01e01.mkv");
        fs::write(&lower, b"ep1").unwrap();
        let rows = plan(
            &root,
            "Show",
            std::slice::from_ref(&lower),
            &Settings::default(),
        )
        .unwrap();
        assert!(rows[0].ready);
        assert_eq!(rows[0].output, "Show S01E01.mkv");
        let history = root.join("case-history.json");
        let changes = vec![Change {
            source: lower.clone(),
            target: rows[0].target.clone().unwrap(),
        }];
        rename_batch(&changes, &history).unwrap();
        assert_eq!(
            fs::read_dir(&root)
                .unwrap()
                .filter_map(|e| e.ok())
                .find(|e| e.file_name().to_string_lossy().ends_with(".mkv"))
                .unwrap()
                .file_name()
                .to_string_lossy(),
            "Show S01E01.mkv"
        );
        undo(&history).unwrap();
        assert_eq!(
            fs::read_dir(&root)
                .unwrap()
                .filter_map(|e| e.ok())
                .find(|e| e.file_name().to_string_lossy().ends_with(".mkv"))
                .unwrap()
                .file_name()
                .to_string_lossy(),
            "show s01e01.mkv"
        );
        fs::remove_file(&lower).unwrap();

        let e1 = root.join("Show S01E01.mkv");
        let e2 = root.join("Show S01E02.mkv");
        let e3 = root.join("Show S01E03.mkv");
        fs::write(&e1, b"one").unwrap();
        fs::write(&e2, b"two").unwrap();
        let shift_changes = vec![
            Change {
                source: e1.clone(),
                target: e2.clone(),
            },
            Change {
                source: e2.clone(),
                target: e3.clone(),
            },
        ];
        let shift_history = root.join("shift-history.json");
        rename_batch(&shift_changes, &shift_history).unwrap();
        assert_eq!(fs::read(&e2).unwrap(), b"one");
        assert_eq!(fs::read(&e3).unwrap(), b"two");
        undo(&shift_history).unwrap();
        assert_eq!(fs::read(&e1).unwrap(), b"one");
        assert_eq!(fs::read(&e2).unwrap(), b"two");
        assert!(!e3.exists());

        // Swap e1 <-> e2
        let swap_history = root.join("swap-history.json");
        rename_batch(
            &[
                Change {
                    source: e1.clone(),
                    target: e2.clone(),
                },
                Change {
                    source: e2.clone(),
                    target: e1.clone(),
                },
            ],
            &swap_history,
        )
        .unwrap();
        assert_eq!(fs::read(&e1).unwrap(), b"two");
        assert_eq!(fs::read(&e2).unwrap(), b"one");
        undo(&swap_history).unwrap();
        assert_eq!(fs::read(&e1).unwrap(), b"one");
        assert_eq!(fs::read(&e2).unwrap(), b"two");

        // Cascading conflict in plan(): old_e2 -> Show S01E02.mkv, and Show S01E02.mkv (marked Movie) -> Show S01E02 Movie.mkv.
        // External Show S01E02 Movie.mkv blocks e2, which cascades to block old_e2.
        let old_e2 = root.join("Old E02.mkv");
        fs::write(&old_e2, b"old").unwrap();
        let mut markers = MediaMarkers::new();
        markers.insert(media_marker_key(&e2), MediaKind::Movie.into());
        let movie_tag_settings = Settings {
            movie_format: "[Movie Name] Movie".into(),
            ..Default::default()
        };
        let unblocked = plan_with_markers(
            &root,
            "Show",
            &[old_e2.clone(), e2.clone()],
            &movie_tag_settings,
            &markers,
        )
        .unwrap();
        assert!(unblocked.iter().all(|r| r.ready));
        fs::write(root.join("Show S01E02 Movie.mkv"), b"blocker").unwrap();
        let cascade_rows =
            plan_with_markers(&root, "Show", &[old_e2, e2], &movie_tag_settings, &markers).unwrap();
        assert!(
            cascade_rows
                .iter()
                .all(|r| !r.ready && r.status == "Name conflict")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn bidi_and_control_characters_are_rejected_while_unicode_titles_work() {
        let root = fixture();
        assert!(
            plan(
                &root,
                "Show\u{202E}name",
                &[root.join("E01.mkv")],
                &Settings::default()
            )
            .is_err()
        );
        assert!(
            plan(
                &root,
                "Show\u{007F}name",
                &[root.join("E01.mkv")],
                &Settings::default()
            )
            .is_err()
        );
        let rows = plan(
            &root,
            "餅屋の女の子",
            &[root.join("E01.mkv")],
            &Settings::default(),
        )
        .unwrap();
        assert_eq!(rows[0].output, "餅屋の女の子 S01E01.mkv");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn compact_helpers_and_show_format_migration() {
        let root = fixture();
        let mut s = Settings::default();
        assert!(!s.is_compact_ui() && !s.is_compact_list());
        s.compact = true;
        assert!(!s.is_compact_ui() && s.is_compact_list());
        s.compact_ui = true;
        assert!(s.is_compact_ui() && s.is_compact_list());
        s.nav_show_labels = true;
        s.zoom_percent = 200;
        s.home_zoom_percent = 120;

        let path = root.join("compact.json");
        s.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert!(loaded.compact && loaded.compact_ui);
        assert_eq!(loaded.zoom_percent, 200);
        assert_eq!(loaded.home_zoom_percent, 120);

        // Legacy removed fields (NavOrder, AccentHex, ActiveEpisodeStyle) are safely ignored.
        fs::write(
            &path,
            r##"{"Compact":true,"NavOrder":[1,0,2],"AccentHex":"#00FFD4","ZoomPercent":250}"##,
        )
        .unwrap();
        let old = Settings::load(&path);
        assert!(old.compact && !old.compact_ui && old.nav_show_labels);
        assert_eq!(old.zoom_percent, 200);
        assert_eq!(old.home_zoom_percent, 100);

        // filename_format_version == 0 with [Show] must NOT prepend [Series Name].
        fs::write(
            &path,
            r#"{"NumberFormat":"[Show] [S01E01]","FilenameFormatVersion":0}"#,
        )
        .unwrap();
        let v0_show = Settings::load(&path);
        assert_eq!(v0_show.number_format, "[Show] [S01E01]");
        assert_eq!(v0_show.filename_format_version, 1);

        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn plan_extracts_metadata_and_counter_for_episodes_and_movies() {
        let root = fixture();
        let ep1 = root.join("[SubsPlease] Frieren - 01 (1080p) [A1B2C3D4].mkv");
        let ep2 = root.join("[SubsPlease] Frieren - 02 (720p) [B2C3D4E5].mkv");
        let mv = root.join("Dune Movie 2021 2160p WEB-DL HEVC Extended Edition-FLUX.mkv");
        let ep_settings = Settings {
            number_format: "[[Group]] [Show] - [E01] [[Quality]] [01]".into(),
            movie_format: "[Title] ([Year]) - [Edition] [[Quality] [Source] [Codec] [Group]]"
                .into(),
            ..Default::default()
        };
        let rows = plan(&root, "Frieren", &[ep1, ep2, mv], &ep_settings).unwrap();
        assert_eq!(rows[0].output, "[SubsPlease] Frieren - 01 [1080p] 01.mkv");
        assert_eq!(rows[1].output, "[SubsPlease] Frieren - 02 [720p] 02.mkv");
        assert_eq!(rows[2].kind, MediaKind::Movie);
        assert_eq!(
            rows[2].output,
            "Dune Extended Edition-FLUX (2021) - Extended Edition [2160p WEB-DL HEVC FLUX].mkv"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn movie_year_is_not_duplicated_under_default_movie_format() {
        let root = fixture();
        let files = [
            root.join("Mugen Train (2020).mp4"),
            root.join("Spirited Away (2001) [1080p].mkv"),
            root.join("Spirited.Away.2001.1080p.mkv"),
        ];
        let mut markers = MediaMarkers::new();
        for f in &files {
            markers.insert(media_marker_key(f), MediaKind::Movie.into());
        }
        let settings = Settings::default();
        assert_eq!(settings.movie_format, crate::naming::DEFAULT_MOVIE_FORMAT);
        let rows = plan_with_markers(&root, "", &files, &settings, &markers).unwrap();
        assert_eq!(rows[0].output, "Mugen Train (2020).mp4");
        assert_eq!(rows[0].status, "No change");
        assert_eq!(rows[1].output, "Spirited Away (2001).mkv");
        assert_eq!(rows[2].output, "Spirited.Away (2001).mkv");

        // Formats without [Year] still preserve the year in the title.
        let title_only = Settings {
            movie_format: "[Title]".into(),
            ..Default::default()
        };
        let rows_no_year =
            plan_with_markers(&root, "", &files[..1], &title_only, &markers).unwrap();
        assert_eq!(rows_no_year[0].output, "Mugen Train (2020).mp4");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn find_replace_rules_persist_and_apply_to_episodes_and_movies() {
        let root = fixture();
        let ep = root.join("[SubsPlease] Frieren - 05 (1080p).mkv");
        let mv = root.join("Spirited Away Uncensored (2001) [1080p].mkv");
        let settings = Settings {
            replace_rules: vec![
                FindReplaceRule {
                    find: " Uncensored".into(),
                    replace: String::new(),
                },
                FindReplaceRule {
                    find: " ".into(),
                    replace: ".".into(),
                },
            ],
            ..Default::default()
        };
        let path = root.join("settings.json");
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.replace_rules, settings.replace_rules);

        let mut markers = MediaMarkers::new();
        markers.insert(media_marker_key(&mv), MediaKind::Movie.into());
        let rows = plan_with_markers(&root, "Frieren", &[ep, mv], &loaded, &markers).unwrap();
        assert_eq!(rows[0].output, "Frieren.S01E05.mkv");
        assert_eq!(rows[1].output, "Spirited.Away.(2001).mkv");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn identity_matches_skips_index_on_fat_exfat() {
        let a = Identity {
            volume: 1,
            index: 100,
            size: 500,
            modified: 42,
            stable_index: true,
        };
        let b_diff_idx = Identity {
            index: 200,
            ..a.clone()
        };
        assert!(!a.matches(&b_diff_idx));

        let fat_a = Identity {
            stable_index: false,
            ..a.clone()
        };
        let fat_b = Identity {
            index: 200,
            stable_index: false,
            ..a.clone()
        };
        assert!(fat_a.matches(&fat_b));
        assert!(!fat_a.matches(&Identity { size: 501, ..fat_b }));
    }
}
