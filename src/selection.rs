//! Bounded, per-user handoff between Explorer and the preview application.
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
pub const MAX_FILES: usize = 10_000;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct Request {
    version: u32,
    #[serde(deserialize_with = "deserialize_bounded_paths")]
    files: Vec<PathBuf>,
}
#[allow(dead_code)] // Used by the main application binary for IPC deserialization.
pub fn deserialize_bounded_paths<'de, D>(deserializer: D) -> Result<Vec<PathBuf>, D::Error>
where
    D: Deserializer<'de>,
{
    struct BoundedPathsVisitor;
    impl<'de> serde::de::Visitor<'de> for BoundedPathsVisitor {
        type Value = Vec<PathBuf>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded list of file paths")
        }
        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut files = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_FILES));
            while let Some(path) = seq.next_element::<PathBuf>()? {
                if files.len() >= MAX_FILES {
                    return Err(serde::de::Error::custom("Select up to 10,000 video files."));
                }
                files.push(path);
            }
            if files.is_empty() {
                return Err(serde::de::Error::custom("Select at least one video file."));
            }
            Ok(files)
        }
    }
    deserializer.deserialize_seq(BoundedPathsVisitor)
}
#[allow(dead_code)] // Used by the main application binary for file and helper checks.
pub fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            m.file_type().is_file()
                && !m.file_type().is_symlink()
                && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
        }
        #[cfg(not(windows))]
        {
            m.file_type().is_file() && !m.file_type().is_symlink()
        }
    })
}
/// A real file the user picked. Unlike [`is_regular_file`], this accepts OneDrive files, which
/// Windows marks as reparse points. Shortcuts to other places are still refused.
pub fn is_picked_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}
pub fn supported(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        crate::containers::VIDEO_CONTAINERS
            .iter()
            .any(|(ext, _)| e.eq_ignore_ascii_case(ext))
    })
}
#[cfg(windows)]
pub fn directory() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Ars")
        .join("Selections")
}
#[cfg(target_os = "linux")]
pub fn directory() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/share")
        })
        .join("ars/Selections")
}
const TOO_MANY: &str = "Choose 1 to 10,000 videos.";
const GONE: &str = "One of these files is gone or is not a video.";
const LOST: &str = "Something went wrong. Choose the videos again.";
#[allow(dead_code)] // Shared with the Explorer DLL; exercised by the app's parser tests.
pub fn write_request(dir: &Path, id: &str, files: &[PathBuf]) -> Result<PathBuf, String> {
    if files.is_empty()
        || files.len() > MAX_FILES
        || files.iter().any(|p| !p.is_absolute() || !supported(p))
    {
        return Err(TOO_MANY.into());
    }
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(LOST.into());
    }
    let bytes = serde_json::to_vec(&Request {
        version: 1,
        files: files.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_MANY.into());
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{id}.json"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(&bytes) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(e.to_string());
    }
    Ok(path)
}
pub fn read_request(path: &Path, dir: &Path) -> Result<Vec<PathBuf>, String> {
    // Only consume our own one-use handoff files, never an arbitrary CLI path.
    let parent = path.parent().and_then(|p| p.canonicalize().ok());
    if parent.is_none()
        || parent != dir.canonicalize().ok()
        || path.extension().and_then(|e| e.to_str()) != Some("json")
        || fs::symlink_metadata(path).map_or(true, |m| m.file_type().is_symlink())
    {
        return Err(LOST.into());
    }
    let file = fs::File::open(path).map_err(|_| LOST)?;
    if file.metadata().map_err(|_| LOST)?.len() > MAX_BYTES {
        return Err(TOO_MANY.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LOST)?;
    // Used once, whether or not the list turns out to be valid.
    let _ = fs::remove_file(path);
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_MANY.into());
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| LOST)?;
    if request.version != 1 || request.files.is_empty() || request.files.len() > MAX_FILES {
        return Err(LOST.into());
    }
    validate(request.files)
}
pub fn validate(files: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(TOO_MANY.into());
    }
    let mut seen = HashSet::with_capacity(files.len());
    let mut parent_cache: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut result = Vec::with_capacity(files.len());
    for path in files {
        if !path.is_absolute() || !supported(&path) || !is_picked_file(&path) {
            return Err(GONE.into());
        }
        let parent = path.parent().ok_or(GONE)?;
        let file_name = path.file_name().ok_or(GONE)?;
        let canonical_parent = match parent_cache.get(parent) {
            Some(cached) => cached,
            None => {
                let resolved = parent.canonicalize().map_err(|_| GONE)?;
                parent_cache.entry(parent.to_path_buf()).or_insert(resolved)
            }
        };
        let canonical = canonical_parent.join(file_name);
        #[cfg(windows)]
        let identity = canonical.to_string_lossy().to_lowercase();
        #[cfg(not(windows))]
        let identity = canonical.to_string_lossy().into_owned();
        if seen.insert(identity) {
            result.push(path);
        }
    }
    Ok(result)
}
pub fn common_folder(files: &[PathBuf]) -> Option<PathBuf> {
    let mut root = files.first()?.parent()?;
    while !files.iter().all(|p| p.starts_with(root)) {
        root = root.parent()?;
    }
    Some(root.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requests_are_bounded_one_use_and_cannot_consume_unrelated_files() {
        let root = std::env::temp_dir().join(format!("ars-selection-{}", std::process::id()));
        let requests = root.join("requests");
        fs::create_dir_all(&root).unwrap();
        let video = root.join("日本語 & quoted ' S01E19.MKV");
        fs::write(&video, b"video").unwrap();
        let request =
            write_request(&requests, "a123-b456", &[video.clone(), video.clone()]).unwrap();
        assert!(write_request(&requests, "a123-b456", std::slice::from_ref(&video)).is_err());
        assert_eq!(
            read_request(&request, &requests).unwrap(),
            vec![video.clone()]
        );
        assert!(!request.exists());
        assert!(video.is_file());
        let gone = root.join("gone.mkv");
        fs::write(&gone, b"video").unwrap();
        let stale = write_request(&requests, "dead", std::slice::from_ref(&gone)).unwrap();
        fs::remove_file(&gone).unwrap();
        assert!(read_request(&stale, &requests).is_err());
        assert!(!stale.exists());
        assert!(write_request(&requests, "../escape", std::slice::from_ref(&video)).is_err());
        let outside = root.join("unrelated.json");
        fs::write(&outside, b"{}").unwrap();
        assert!(read_request(&outside, &requests).is_err());
        assert!(outside.is_file());
        assert!(validate(vec![root.join("missing.mp4")]).is_err());
        let unsupported = root.join("file.txt");
        fs::write(&unsupported, b"text").unwrap();
        assert!(validate(vec![unsupported]).is_err());
        let oversized = requests.join("oversized.json");
        fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(read_request(&oversized, &requests).is_err());
        assert!(write_request(&requests, "abc", &vec![video; MAX_FILES + 1]).is_err());
        let too_many_json = format!(
            "[{}]",
            std::iter::repeat_n(r#""C:\\a.mkv""#, MAX_FILES + 1)
                .collect::<Vec<_>>()
                .join(",")
        );
        #[derive(Deserialize)]
        struct Bounded(
            #[allow(dead_code)]
            #[serde(deserialize_with = "deserialize_bounded_paths")]
            Vec<PathBuf>,
        );
        assert!(serde_json::from_str::<Bounded>(&too_many_json).is_err());
        assert!(serde_json::from_str::<Bounded>("[]").is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn validate_rejects_symlinks() {
        let root = std::env::temp_dir().join(format!("ars-symlink-sel-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("real.mkv");
        fs::write(&target, b"video").unwrap();
        let link = root.join("link.mkv");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(validate(vec![link]).is_err());
        assert!(validate(vec![target]).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
