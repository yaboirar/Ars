//! Everything in the player that touches a disk or opens a dialog. It runs on threads of its own
//! and comes back as an `Event`, so the interface never waits.
use super::super::*;
use super::memory::Saved;
use super::playlist::file_name;
use crate::containers::VIDEO_CONTAINERS;
use crate::media::ThumbnailImage;
use crate::media::ffmpeg::FfmpegBackend;
use crate::media::install::FfmpegPaths;
use crate::media::{sandbox, subs};
use crate::video_layer::VideoFrame;

/// More files than this in one list help nobody.
const MAX_LIST: usize = 5_000;
/// Stops the walk through a folder with a whole disk in it.
const MAX_LOOKED_AT: usize = 100_000;

/// Videos that only the player opens. The other tools have their own list.
const MORE_VIDEO: &[&str] = &[
    "mk3d", "mpv", "m1v", "m2p", "mp2v", "mp4v", "m2t", "trp", "tp", "tod", "mod", "vro", "ogx",
    "dv", "ivf", "nut", "wtv", "h264", "264", "h265", "265", "hevc", "av1", "obu", "qt", "xvid",
];
const MUSIC: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "wav", "wma", "mka", "ac3", "eac3",
    "dts", "alac", "aif", "aiff", "ape", "wv", "tta", "mpc", "amr", "mp2", "caf", "au", "weba",
];

const SUBTITLES: &[&str] = &[
    "srt", "ass", "ssa", "vtt", "sub", "sup", "mks", "smi", "sami", "mpl", "jss", "pjs", "stl",
    "scc", "lrc",
];

fn has_extension(path: &Path, list: &[&str]) -> bool {
    let ext = path.extension().and_then(|e| e.to_str());
    ext.is_some_and(|ext| list.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

pub(super) fn is_music(path: &Path) -> bool {
    has_extension(path, MUSIC)
}

pub(super) fn is_playable(path: &Path) -> bool {
    crate::containers::is_supported_video_path(path)
        || has_extension(path, MORE_VIDEO)
        || is_music(path)
}

/// Sorts "Episode 2" before "Episode 10".
fn natural_key(path: &Path) -> String {
    let raw = path.to_string_lossy().to_lowercase();
    let mut out = String::with_capacity(raw.len() + 16);
    let mut digits = String::new();
    for c in raw.chars().chain(Some('\0')) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            out.push_str(&format!("{digits:0>12}"));
            digits.clear();
        }
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

fn in_folder(folder: &Path, depth: usize, wanted: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let walk = walkdir::WalkDir::new(folder)
        .follow_links(false)
        .max_depth(depth);
    let mut files: Vec<PathBuf> = walk
        .into_iter()
        .take(MAX_LOOKED_AT)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .filter(|p| wanted(p) && !engine::is_internal_temp_or_stage_name(p))
        .collect();
    files.sort_by_cached_key(|p| natural_key(p));
    files
}

/// The files next to `path` that are of its kind, with `path` among them.
fn neighbours(path: &Path) -> Vec<PathBuf> {
    let music = is_music(path);
    let kind = |p: &Path| p == path || (is_playable(p) && is_music(p) == music);
    let mut files = path
        .parent()
        .map(|folder| in_folder(folder, 1, kind))
        .unwrap_or_default();
    if files.len() > MAX_LIST {
        let at = files.iter().position(|f| f == path).unwrap_or(0);
        let from = at.saturating_sub(MAX_LIST / 2).min(files.len() - MAX_LIST);
        files = files.split_off(from);
        files.truncate(MAX_LIST);
    }
    files
}

/// What was dropped or picked, sorted into what it is.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Found {
    pub files: Vec<PathBuf>,
    /// The one that came first, however `files` is sorted.
    pub first: Option<PathBuf>,
    pub subtitles: Vec<PathBuf>,
    /// One single file, so the rest of its folder goes into the list too.
    pub alone: bool,
    /// Something was picked that is not there any more.
    pub missing: Vec<PathBuf>,
}

pub(super) fn look_at(paths: Vec<PathBuf>) -> Found {
    let mut found = Found::default();
    let mut folders = false;
    for path in engine::in_real_folders(paths) {
        match std::fs::metadata(engine::extended_path(&path)) {
            Ok(meta) if meta.is_dir() => {
                folders = true;
                found.files.extend(in_folder(&path, 4, is_playable));
            }
            Ok(_) if has_extension(&path, SUBTITLES) => found.subtitles.push(path),
            Ok(_) => found.files.push(path),
            Err(_) => found.missing.push(path),
        }
    }
    found.files.truncate(MAX_LIST);
    found.first = found.files.first().cloned();
    found.alone = !folders && found.files.len() == 1;
    found
}

/// A subtitle file that goes with a video.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SubtitleFile {
    pub path: PathBuf,
    pub language: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    Play,
    Add,
    /// Everything that was sent from outside in one go, and how many times something came.
    Sent(u32),
    Subtitles,
}

pub(super) enum Event {
    Loaded(PathBuf, Box<Saved>),
    Found(Found, Pick),
    Neighbours(PathBuf, Vec<PathBuf>),
    Subtitles(PathBuf, Vec<SubtitleFile>),
    Picked(Pick, Vec<PathBuf>),
    PictureSaved(bool),
    Cover(PathBuf, ThumbnailImage),
}

pub(super) struct Jobs {
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    dialog_open: bool,
    pub asked_to_load: bool,
    /// How many jobs are still out.
    #[cfg(test)]
    pub running: usize,
}

impl Default for Jobs {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            dialog_open: false,
            asked_to_load: false,
            #[cfg(test)]
            running: 0,
        }
    }
}

impl Jobs {
    fn run(&mut self, ctx: &Context, job: impl FnOnce() -> Event + Send + 'static) {
        #[cfg(test)]
        {
            self.running += 1;
        }
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if tx.send(job()).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn next(&mut self) -> Option<Event> {
        let event = self.rx.try_recv().ok()?;
        #[cfg(test)]
        {
            self.running -= 1;
        }
        if matches!(event, Event::Picked(..)) {
            self.dialog_open = false;
        }
        Some(event)
    }

    pub(super) fn load(&mut self, file: PathBuf, ctx: &Context) {
        self.asked_to_load = true;
        self.run(ctx, move || {
            let saved = Box::new(Saved::load(&file));
            Event::Loaded(file, saved)
        });
    }

    pub(super) fn look_at(&mut self, paths: Vec<PathBuf>, pick: Pick, ctx: &Context) {
        self.run(ctx, move || {
            let mut found = look_at(paths);
            // They come in any order. A single command has the order it was given.
            if matches!(pick, Pick::Sent(2..)) {
                found.files.sort_by_cached_key(|file| natural_key(file));
                found.files.dedup();
            }
            Event::Found(found, pick)
        });
    }

    pub(super) fn find_neighbours(&mut self, path: PathBuf, ctx: &Context) {
        self.run(ctx, move || {
            let files = neighbours(&path);
            Event::Neighbours(path, files)
        });
    }

    pub(super) fn find_subtitles(&mut self, path: PathBuf, ctx: &Context) {
        self.run(ctx, move || {
            let files = subs::beside(&path);
            let files = files
                .into_iter()
                .map(|(path, language)| SubtitleFile { path, language })
                .collect();
            Event::Subtitles(path, files)
        });
    }

    /// Opens a file dialog in front of the window `owner`. The video goes on behind it.
    pub(super) fn ask(&mut self, pick: Pick, owner: Option<usize>, ctx: &Context) {
        if std::mem::replace(&mut self.dialog_open, true) {
            return;
        }
        self.run(ctx, move || {
            let mut dialog = rfd::FileDialog::new();
            if let Some(owner) = owner.and_then(Owner::new) {
                dialog = dialog.set_parent(&owner);
            }
            Event::Picked(pick, dialog.pick_files().unwrap_or_default())
        });
    }

    pub(super) fn save_picture(&mut self, frame: VideoFrame, video: &Path, at: f64, ctx: &Context) {
        let name = picture_name(video, at);
        self.run(ctx, move || {
            let saved = pictures_folder()
                .map(|folder| folder.join("Ars"))
                .is_some_and(|folder| write_picture(&frame, &folder, &name).is_some());
            Event::PictureSaved(saved)
        });
    }

    pub(super) fn find_cover(&mut self, path: PathBuf, ffmpeg: FfmpegPaths, ctx: &Context) {
        let none = ThumbnailImage {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
        self.run(ctx, move || {
            let cover = FfmpegBackend::new(ffmpeg).extract_exact_frame(&path, 0.0, 480);
            Event::Cover(path, cover.unwrap_or(none))
        });
    }
}

/// The window a dialog belongs to. It is kept in front of it, also when Ars is always on top.
struct Owner(raw_window_handle::RawWindowHandle);

impl Owner {
    #[cfg(windows)]
    fn new(window: usize) -> Option<Self> {
        let window = std::num::NonZeroIsize::new(window as isize)?;
        let handle = raw_window_handle::Win32WindowHandle::new(window);
        Some(Self(handle.into()))
    }
    #[cfg(not(windows))]
    fn new(_window: usize) -> Option<Self> {
        None
    }
}

impl raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        // Safety: the main window lives until Ars closes, and Windows checks the handle itself.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(self.0) })
    }
}

impl raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        #[cfg(windows)]
        {
            Ok(raw_window_handle::DisplayHandle::windows())
        }
        #[cfg(not(windows))]
        {
            Err(raw_window_handle::HandleError::Unavailable)
        }
    }
}

/// The Pictures folder of this user, wherever it was moved to.
#[cfg(windows)]
fn pictures_folder() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Shell::{CSIDL_MYPICTURES, SHGetFolderPathW};
    let mut buffer = [0_u16; 260];
    // Safety: the buffer has the length the function asks for and outlives the call.
    let result = unsafe {
        SHGetFolderPathW(
            std::ptr::null_mut(),
            CSIDL_MYPICTURES as i32,
            std::ptr::null_mut(),
            0,
            buffer.as_mut_ptr(),
        )
    };
    let end = buffer.iter().position(|c| *c == 0)?;
    (result == 0 && end > 0)
        .then(|| PathBuf::from(std::ffi::OsString::from_wide(&buffer[..end])))
        .or_else(|| Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join("Pictures")))
}

#[cfg(not(windows))]
fn pictures_folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let named = std::fs::read_to_string(config.join("user-dirs.dirs")).ok();
    let named = named.as_deref().and_then(|text| {
        let line = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR="))?;
        let path = line.trim().trim_matches('"');
        let path = match path.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(path),
        };
        path.is_absolute().then_some(path)
    });
    Some(named.unwrap_or_else(|| home.join("Pictures")))
}

/// "Episode 01 0-12-33", without the ending.
fn picture_name(video: &Path, at: f64) -> String {
    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
    let stem: String = stem.chars().take(120).collect();
    let time = super::clock(at).replace(':', "-");
    format!("{} {time}", stem.trim_end())
}

/// Writes a picture under a name that is still free.
fn write_picture(frame: &VideoFrame, folder: &Path, name: &str) -> Option<PathBuf> {
    use image::ImageEncoder;
    let pixels = (frame.width as usize).checked_mul(frame.height as usize)?;
    let rgb: Vec<u8> = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    if pixels == 0 || rgb.len() != pixels.checked_mul(3)? {
        return None;
    }
    std::fs::create_dir_all(folder).ok()?;
    for i in 1..1000 {
        let file_name = match i {
            1 => format!("{name}.png"),
            n => format!("{name} ({n}).png"),
        };
        let path = folder.join(file_name);
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        let out = std::io::BufWriter::new(file);
        let written = image::codecs::png::PngEncoder::new(out).write_image(
            &rgb,
            frame.width,
            frame.height,
            image::ExtendedColorType::Rgb8,
        );
        if written.is_err() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        return Some(path);
    }
    None
}

/// Finds out how much can be taken away from FFmpeg, before the first video needs to know.
pub(super) fn prepare(ffmpeg: FfmpegPaths) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        sandbox::prepare(&ffmpeg.ffmpeg);
        sandbox::prepare(&ffmpeg.ffprobe);
    });
}

/// The files the other tools take.
pub(super) fn other_tools_open(path: &Path) -> bool {
    let known: Vec<&str> = VIDEO_CONTAINERS.iter().map(|(ext, _)| *ext).collect();
    has_extension(path, &known)
}

/// What a subtitle file is called in the list: its name without the part it shares with the video.
pub(super) fn subtitle_file_label(file: &Path, video: &Path) -> String {
    let name = file_name(file);
    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
    match name.strip_prefix(stem.as_ref()) {
        Some(rest) if rest.len() > 4 => rest.trim_start_matches(['.', '-', '_', ' ']).to_owned(),
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ars-player-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_file_brings_the_rest_of_its_folder_in_natural_order() {
        let root = folder("neighbours");
        for name in ["E10.mkv", "E2.MKV", "E1.mp4", "song.mp3", "notes.txt"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        std::fs::create_dir(root.join("Extras")).unwrap();
        std::fs::write(root.join("Extras").join("E0.mkv"), b"x").unwrap();
        let names = |files: Vec<PathBuf>| files.iter().map(|f| file_name(f)).collect::<Vec<_>>();
        let around = names(neighbours(&root.join("E2.MKV")));
        assert_eq!(around, ["E1.mp4", "E2.MKV", "E10.mkv"]);
        assert_eq!(names(neighbours(&root.join("song.mp3"))), ["song.mp3"]);
        // A file with an unknown ending still plays when it was picked by hand.
        assert!(names(neighbours(&root.join("notes.txt"))).contains(&"notes.txt".into()));

        std::fs::write(root.join("E1.srt"), b"x").unwrap();
        let picked = [root.join("E1.mp4"), root.join("E1.srt"), root.join("gone")];
        let found = look_at(picked.to_vec());
        assert!(found.alone);
        assert_eq!(names(found.files), ["E1.mp4"]);
        assert_eq!(names(found.subtitles), ["E1.srt"]);
        assert_eq!(names(found.missing), ["gone"]);
        let all = look_at(vec![root.clone()]);
        assert_eq!(all.files.len(), 5);
        assert!(!all.alone);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_picture_never_replaces_another_one() {
        let root = folder("pictures");
        let frame = VideoFrame {
            id: 1,
            width: 2,
            height: 1,
            pixels: Arc::new(vec![1, 2, 3, 255, 4, 5, 6, 255]),
            gpu: None,
        };
        let name = picture_name(Path::new("Show S01E01.mkv"), 753.4);
        assert_eq!(name, "Show S01E01 0-12-33");
        let first = write_picture(&frame, &root, &name).unwrap();
        let second = write_picture(&frame, &root, &name).unwrap();
        assert_ne!(first, second);
        let read = image::open(&first).unwrap().to_rgb8();
        assert_eq!(read.into_raw(), [3, 2, 1, 6, 5, 4]);
        let broken = VideoFrame { width: 3, ..frame };
        assert!(write_picture(&broken, &root, "x").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subtitle_files_are_named_by_what_sets_them_apart() {
        let video = Path::new("Show 01.mkv");
        let label = |file| subtitle_file_label(Path::new(file), video);
        assert_eq!(label("Show 01.en.forced.srt"), "en.forced.srt");
        assert_eq!(label("Show 01.srt"), "Show 01.srt");
        assert_eq!(label("Other.ass"), "Other.ass");
    }
}
