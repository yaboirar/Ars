//! What the player remembers between two starts: volume, speed and where each video stopped.
use super::playlist::Repeat;
use crate::engine;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const MAX_RECENT: usize = 60;
const MAX_BYTES: u64 = 256 * 1024;
/// Closer to the start than this there is nothing to go back to.
const FIRST_SECS: f64 = 10.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) enum Subtitles {
    /// Nothing was ever chosen: what the video itself asks for.
    #[default]
    Auto,
    Off,
    /// A language, empty when the track did not say which one it is.
    On(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Recent {
    pub path: PathBuf,
    /// Where it stopped, 0 when it was watched to the end.
    pub at: f64,
    pub length: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Saved {
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// Whether a video goes on where it stopped.
    pub resume: bool,
    pub audio: Option<String>,
    pub subtitles: Subtitles,
    pub recent: Vec<Recent>,
    /// The size of the player's window.
    pub window: Option<[f32; 2]>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            speed: 1.0,
            repeat: Repeat::Off,
            shuffle: false,
            resume: true,
            audio: None,
            subtitles: Subtitles::Auto,
            recent: Vec::new(),
            window: None,
        }
    }
}

/// The size the player's window had last time.
pub(crate) fn window_size(data: &Path) -> [f32; 2] {
    let [w, h] = Saved::load(&data.join("player.json"))
        .window
        .filter(|size| size.iter().all(|v| v.is_finite()))
        .unwrap_or([1080., 660.]);
    [w.clamp(480., 4000.), h.clamp(360., 2400.)]
}

impl Saved {
    /// Reads the file. Anything odd in it is put right or left out.
    pub(super) fn load(path: &Path) -> Self {
        let read = || -> Option<Self> {
            let file = std::fs::File::open(path).ok()?;
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() as u64 <= MAX_BYTES)
                .then(|| serde_json::from_slice(&bytes).ok())
                .flatten()
        };
        let mut saved = read().unwrap_or_default();
        let or = |v: f64, other: f64| if v.is_finite() { v } else { other };
        saved.volume = or(f64::from(saved.volume), 1.0).clamp(0.0, 2.0) as f32;
        saved.speed = or(saved.speed, 1.0).clamp(0.25, 4.0);
        saved.recent.truncate(MAX_RECENT);
        saved.recent.retain(|r| {
            let sane = r.at.is_finite() && r.length.is_finite();
            sane && r.at >= 0.0 && !r.path.as_os_str().is_empty()
        });
        saved
    }

    /// Where to start this video.
    pub(super) fn start_of(&self, path: &Path) -> f64 {
        let known = self.recent.iter().find(|r| r.path == path);
        known.filter(|_| self.resume).map_or(0.0, |r| r.at)
    }

    /// Notes where a video is. It moves to the top of the list.
    pub(super) fn note(&mut self, path: &Path, at: f64, length: Option<f64>) {
        let length = length.filter(|l| l.is_finite() && *l > 0.0).unwrap_or(0.0);
        // The last moments are the credits: next time it starts from the beginning.
        let left = length - at;
        let ending = length > 0.0 && left < (length * 0.03).clamp(3.0, 60.0);
        let at = if !at.is_finite() || at < FIRST_SECS || ending || !self.resume {
            0.0
        } else {
            at
        };
        let entry = Recent {
            path: path.to_path_buf(),
            at,
            length,
        };
        if self.recent.first().is_some_and(|r| r.path == path) {
            self.recent[0] = entry;
            return;
        }
        self.recent.retain(|r| r.path != path);
        self.recent.insert(0, entry);
        self.recent.truncate(MAX_RECENT);
    }

    pub(super) fn forget_places(&mut self) {
        for recent in &mut self.recent {
            recent.at = 0.0;
        }
    }
}

/// `Saved` and the thread that writes it down.
#[derive(Default)]
pub(super) struct Memory {
    pub saved: Saved,
    written: Saved,
    file: Option<PathBuf>,
    writer: Option<(mpsc::Sender<Vec<u8>>, mpsc::Receiver<()>)>,
}

impl Memory {
    pub(super) fn is_loaded(&self) -> bool {
        self.file.is_some()
    }

    pub(super) fn loaded(&mut self, file: PathBuf, saved: Saved) {
        self.written = saved.clone();
        self.saved = saved;
        self.file = Some(file);
    }

    /// Writes down what changed, without waiting for the disk.
    pub(super) fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if self.saved == self.written {
            return;
        }
        let Ok(bytes) = serde_json::to_vec_pretty(&self.saved) else {
            return;
        };
        self.written = self.saved.clone();
        let (tx, _) = self.writer.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<Vec<u8>>();
            let (done_tx, done) = mpsc::channel();
            let file = file.clone();
            std::thread::spawn(move || {
                while let Ok(bytes) = rx.recv() {
                    // Only the newest one counts.
                    let bytes = rx.try_iter().last().unwrap_or(bytes);
                    let _ = engine::atomic_write(&file, &bytes);
                }
                let _ = done_tx.send(());
            });
            (tx, done)
        });
        let _ = tx.send(bytes);
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.save();
        if let Some((tx, done)) = self.writer.take() {
            drop(tx);
            // Ars is closing. A disk that does not answer must not keep it open.
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
    }
}
