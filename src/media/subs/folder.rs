//! A private folder for the files FFmpeg has to open by name.
use crate::engine;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const PREFIX: &str = "ars-subs-";
/// Held for as long as the folder is in use. Windows and Linux let go of it when Ars dies.
const LOCK: &str = "lock";

/// Deleted with everything in it when dropped.
pub struct Folder {
    pub path: PathBuf,
    lock: Option<File>,
}

impl Folder {
    pub fn new() -> io::Result<Self> {
        static SWEEP: Once = Once::new();
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let places = places();
        SWEEP.call_once(|| places.iter().for_each(|place| sweep(place)));
        let mut error = io::Error::from(io::ErrorKind::NotFound);
        for place in &places {
            for _ in 0..100 {
                let next = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = place.join(format!("{PREFIX}{}-{next}", std::process::id()));
                match create_private(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        error = e;
                        break;
                    }
                }
                let mut folder = Self { path, lock: None };
                let lock = File::create_new(folder.path.join(LOCK))?;
                lock.lock()?;
                folder.lock = Some(lock);
                return Ok(folder);
            }
        }
        Err(error)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        drop(self.lock.take());
        // FFmpeg may be on its way out and still hold a file.
        for wait in [0, 50, 200, 1000] {
            std::thread::sleep(Duration::from_millis(wait));
            if fs::remove_dir_all(&self.path).is_ok() || !self.path.exists() {
                return;
            }
        }
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Where to put it: only paths of plain letters, which FFmpeg can take in the text of a filter.
fn places() -> Vec<PathBuf> {
    let usual = std::env::temp_dir();
    #[cfg(windows)]
    let more = [
        short_path(&usual),
        std::env::var_os("ProgramData").map(PathBuf::from),
    ];
    #[cfg(not(windows))]
    let more = [Some(PathBuf::from("/tmp")), Some(PathBuf::from("/var/tmp"))];
    let mut places: Vec<PathBuf> = [Some(usual)]
        .into_iter()
        .chain(more)
        .flatten()
        .filter(|path| path.is_absolute() && is_plain(path))
        .collect();
    places.dedup();
    places
}

fn is_plain(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-./\\:~".contains(c))
    })
}

/// The old name of a folder, like `C:\Users\JOS~1`, which has only plain letters.
#[cfg(windows)]
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let long: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut short = [0_u16; 1024];
    let len = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
    let short = short.get(..len as usize).filter(|s| !s.is_empty())?;
    Some(std::ffi::OsString::from_wide(short).into())
}

/// Removes what an Ars that did not get to end properly left behind.
fn sweep(place: &Path) {
    let Ok(entries) = fs::read_dir(place) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(PREFIX))
        {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || engine::is_reparse_or_symlink(&path, &meta) || !is_mine(&meta) {
            continue;
        }
        let lock = path.join(LOCK);
        let is_dead = match fs::symlink_metadata(&lock) {
            Ok(meta) if meta.is_file() => File::open(&lock).is_ok_and(|f| f.try_lock().is_ok()),
            // Being made right now, or left behind in that short moment.
            _ => meta
                .modified()
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600)),
        };
        if is_dead {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

#[cfg(unix)]
fn is_mine(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn is_mine(_meta: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_away_with_its_contents_and_sweeps_only_the_dead() {
        let folder = Folder::new().unwrap();
        let path = folder.path.clone();
        assert!(is_plain(&path));
        fs::write(path.join("subs.ass"), "x").unwrap();
        let place = path.parent().unwrap();
        let dead = place.join(format!("{PREFIX}test-dead-{}", std::process::id()));
        let new = place.join(format!("{PREFIX}test-new-{}", std::process::id()));
        fs::create_dir(&dead).unwrap();
        fs::write(dead.join(LOCK), "").unwrap();
        fs::create_dir(&new).unwrap();
        sweep(place);
        assert!(path.join("subs.ass").exists());
        assert!(!dead.exists());
        assert!(new.exists());
        fs::remove_dir(&new).unwrap();
        drop(folder);
        assert!(!path.exists());
    }

    #[test]
    fn only_plain_paths() {
        assert!(is_plain(Path::new(
            r"C:\Users\John Smith\AppData\Local\Temp"
        )));
        assert!(!is_plain(Path::new(r"C:\Users\José\Temp")));
        assert!(!is_plain(Path::new("/tmp/it's")));
        assert!(!is_plain(Path::new("/tmp/a[1],b")));
    }
}
