use super::media_pages::scan_result_label;
use super::*;
use crate::media::{
    self, MediaBackend, MediaError, MediaProbe, RemuxPlan, ScanMode, ScanReport, TargetContainer,
    compat,
    ffmpeg::FfmpegBackend,
    install,
    recover::{BrokenAssessment, RecoverOutcome, RecoveryMode},
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

type ThumbQueue = Arc<(
    std::sync::Mutex<VecDeque<(PathBuf, Option<f64>)>>,
    std::sync::Condvar,
)>;
type PreviewSlot = Arc<(
    std::sync::Mutex<Option<(PathBuf, Option<f64>)>>,
    std::sync::Condvar,
)>;
type CollectedPaths = (
    Vec<PathBuf>,
    HashMap<PathBuf, std::collections::HashSet<String>>,
    HashMap<PathBuf, Vec<PathBuf>>,
);

const THUMB_CACHE_CAP: usize = 96;
const PREVIEW_CACHE_CAP: usize = 12;
const TIMELINE_CACHE_CAP: usize = 8;

type TimelineSlot = Arc<(std::sync::Mutex<Option<(PathBuf, f64)>>, std::sync::Condvar)>;
type TimelineTile = (PathBuf, usize, usize, media::ThumbnailImage);
type ScrubSlot = Arc<(std::sync::Mutex<Option<(PathBuf, f64)>>, std::sync::Condvar)>;
type ScrubFrame = (PathBuf, f64, media::ThumbnailImage);

pub(crate) enum TimelineState {
    Pending,
    Streaming {
        frames: Vec<Option<egui::TextureHandle>>,
    },
}

pub(crate) enum ThumbState {
    Pending,
    Ready(egui::TextureHandle),
    Failed,
}

pub(crate) enum PreviewFramesState {
    Pending,
    Ready {
        frames: Vec<egui::TextureHandle>,
        active: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeTool {
    Player,
    Rename,
    Remux,
    Compress,
    TrimJoin,
    Crop,
    Diagnose,
    Recover,
    Tracks,
}

pub(crate) struct CompressItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub plan: Option<media::compress::CompressPlan>,
    pub progress: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub output_size_bytes: Option<u64>,
    pub original_trashed: bool,
}

impl CompressItem {
    fn new(path: PathBuf, status: String) -> Self {
        Self {
            path,
            ticked: true,
            probe: None,
            probe_error: None,
            plan: None,
            progress: None,
            secs_left: None,
            status,
            done: false,
            failed: false,
            output_path: None,
            output_size_bytes: None,
            original_trashed: false,
        }
    }
}

pub(crate) struct TrimItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub start_secs: f64,
    pub end_secs: f64,
    pub progress: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub output_duration_secs: Option<f64>,
    pub original_trashed: bool,
}

impl TrimItem {
    pub(super) fn new(path: PathBuf, status: String) -> Self {
        Self {
            path,
            ticked: true,
            probe: None,
            probe_error: None,
            start_secs: 0.0,
            end_secs: 0.0,
            progress: None,
            secs_left: None,
            status,
            done: false,
            failed: false,
            output_path: None,
            output_duration_secs: None,
            original_trashed: false,
        }
    }
}

pub(crate) struct RemuxItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub plan: Option<RemuxPlan>,
    pub progress: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub original_trashed: bool,
}

pub(crate) struct DiagnoseItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub report: Option<ScanReport>,
    pub error: Option<String>,
    pub scanning: bool,
    pub deep_scanning: bool,
    pub fixing: bool,
    pub progress: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
    pub fixed_output: Option<PathBuf>,
    pub original_trashed: bool,
}

impl RemuxItem {
    fn new(path: PathBuf, status: String) -> Self {
        Self {
            path,
            ticked: true,
            probe: None,
            probe_error: None,
            plan: None,
            progress: None,
            secs_left: None,
            status,
            done: false,
            failed: false,
            output_path: None,
            original_trashed: false,
        }
    }
}

impl DiagnoseItem {
    fn new(path: PathBuf, status: String) -> Self {
        Self {
            path,
            ticked: true,
            report: None,
            error: None,
            scanning: false,
            deep_scanning: false,
            fixing: false,
            progress: None,
            secs_left: None,
            status,
            fixed_output: None,
            original_trashed: false,
        }
    }

    /// A file that will not open has nothing to play through.
    pub(super) fn can_scan(&self) -> bool {
        self.report.is_some() || self.error.is_none()
    }

    pub(super) fn can_fix(&self) -> bool {
        self.fixed_output.is_none()
            && self
                .report
                .as_ref()
                .is_some_and(super::super::media::ScanReport::can_be_fixed)
    }

    /// Something is wrong that Fix can put right.
    pub(super) fn needs_fix(&self) -> bool {
        self.fixed_output.is_none()
            && self
                .report
                .as_ref()
                .is_some_and(super::super::media::ScanReport::has_fixable_issues)
    }
}

pub(crate) struct RecoverItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub assessment: Option<BrokenAssessment>,
    /// The good video whose index this one borrows.
    pub reference: Option<PathBuf>,
    /// The good video that was picked by hand comes from another camera.
    pub mismatch: bool,
    pub progress: Option<f32>,
    pub running: bool,
    pub canceled: bool,
    pub error: Option<String>,
    pub outcome: Option<RecoverOutcome>,
}

impl RecoverItem {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            ticked: true,
            assessment: None,
            reference: None,
            mismatch: false,
            progress: None,
            running: false,
            canceled: false,
            error: None,
            outcome: None,
        }
    }

    /// It cannot be rebuilt by itself, and its folder has nothing to borrow from.
    pub(super) fn needs_video(&self) -> bool {
        self.outcome.is_none()
            && self.reference.is_none()
            && self
                .assessment
                .as_ref()
                .is_some_and(|a| a.mode != RecoveryMode::DirectSalvage)
    }

    pub(super) fn ready(&self) -> bool {
        self.outcome.is_none() && self.assessment.is_some() && !self.needs_video()
    }
}

pub(crate) struct TracksItem {
    pub path: PathBuf,
    /// Its box in "All files".
    pub ticked: bool,
    /// Its box in "This file", once it was clicked. Before that the open file and the files that
    /// were changed are ticked by themselves.
    pub ticked_here: Option<bool>,
    pub edited: bool,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub audio: Vec<media::tracks::TrackEntry>,
    pub subtitles: Vec<media::tracks::TrackEntry>,
    pub external_subs: Vec<media::tracks::ExternalSub>,
    pub strip_subtitle_styling: bool,
    pub subtitle_shift_ms: i64,
    pub remove_tags: bool,
    pub remove_chapters: bool,
    pub progress: Option<f32>,
    pub secs_left: Option<f64>,
    pub status: String,
    pub nearby_subs: Vec<media::tracks::ExternalSub>,
    pub extract_status: Option<String>,
    pub extract_failed: bool,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub original_trashed: bool,
    /// What was chosen before the rules of "All files" changed it.
    before_rules: Option<Box<TrackChoices>>,
}

/// Everything that can be chosen for one file.
#[derive(Clone)]
struct TrackChoices {
    audio: Vec<media::tracks::TrackEntry>,
    subtitles: Vec<media::tracks::TrackEntry>,
    external_subs: Vec<media::tracks::ExternalSub>,
    strip_subtitle_styling: bool,
    subtitle_shift_ms: i64,
    remove_tags: bool,
    remove_chapters: bool,
}

impl TracksItem {
    /// Applies the rules of "All files" on top of what the file has or had chosen. Taking a rule
    /// back, or passing `None`, brings that back.
    fn apply_rules(&mut self, rules: Option<&media::tracks::BatchTrackRules>) {
        if self.probe.is_none() {
            return;
        }
        if let Some(before) = self.before_rules.take() {
            self.audio = before.audio;
            self.subtitles = before.subtitles;
            self.external_subs = before.external_subs;
            self.strip_subtitle_styling = before.strip_subtitle_styling;
            self.subtitle_shift_ms = before.subtitle_shift_ms;
            self.remove_tags = before.remove_tags;
            self.remove_chapters = before.remove_chapters;
        }
        let Some(rules) = rules.filter(|r| **r != media::tracks::BatchTrackRules::default()) else {
            return;
        };
        self.before_rules = Some(Box::new(TrackChoices {
            audio: self.audio.clone(),
            subtitles: self.subtitles.clone(),
            external_subs: self.external_subs.clone(),
            strip_subtitle_styling: self.strip_subtitle_styling,
            subtitle_shift_ms: self.subtitle_shift_ms,
            remove_tags: self.remove_tags,
            remove_chapters: self.remove_chapters,
        }));
        media::tracks::apply_batch_rules_with_nearby(
            &mut self.audio,
            &mut self.subtitles,
            &mut self.external_subs,
            rules,
            &self.nearby_subs,
        );
        self.strip_subtitle_styling |= rules.strip_subtitle_styling;
        self.remove_tags |= rules.remove_tags;
        self.remove_chapters |= rules.remove_chapters;
        if rules.subtitle_shift_ms != 0 {
            self.subtitle_shift_ms = rules.subtitle_shift_ms;
        }
    }

    /// The file was changed by hand, so that is what a rule that is taken back returns to.
    pub(super) fn edited_by_hand(&mut self) {
        self.edited = true;
        self.before_rules = None;
    }

    fn new(path: PathBuf, nearby_subs: Vec<media::tracks::ExternalSub>, status: String) -> Self {
        Self {
            path,
            ticked: true,
            ticked_here: None,
            edited: false,
            probe: None,
            probe_error: None,
            audio: Vec::new(),
            subtitles: Vec::new(),
            external_subs: Vec::new(),
            strip_subtitle_styling: false,
            subtitle_shift_ms: 0,
            remove_tags: false,
            remove_chapters: false,
            progress: None,
            secs_left: None,
            status,
            nearby_subs,
            extract_status: None,
            extract_failed: false,
            done: false,
            failed: false,
            output_path: None,
            original_trashed: false,
            before_rules: None,
        }
    }
}

/// A file in one of the lists that Change Format, Diagnose and Audio & Subtitles share.
pub(super) trait Listed {
    fn path(&self) -> &Path;
    /// Where the file is now: once its original is in the Recycle Bin, it lives on as the new one.
    fn now(&self) -> &Path;
    /// Nobody knows yet what is in it.
    fn is_unread(&self) -> bool;
    fn say(&mut self, status: &str);
    fn progress(&mut self, done: Option<f32>, secs_left: Option<f64>);
}

macro_rules! listed {
    ($item:ty, $output:ident, $content:ident, $error:ident) => {
        impl Listed for $item {
            fn path(&self) -> &Path {
                &self.path
            }

            fn now(&self) -> &Path {
                let output = self.$output.as_deref().filter(|_| self.original_trashed);
                output.unwrap_or(&self.path)
            }

            fn is_unread(&self) -> bool {
                self.$content.is_none() && self.$error.is_none()
            }

            fn say(&mut self, status: &str) {
                status.clone_into(&mut self.status);
            }

            fn progress(&mut self, done: Option<f32>, secs_left: Option<f64>) {
                (self.progress, self.secs_left) = (done, secs_left);
            }
        }
    };
}
listed!(RemuxItem, output_path, probe, probe_error);
listed!(CompressItem, output_path, probe, probe_error);
listed!(TrimItem, output_path, probe, probe_error);
listed!(DiagnoseItem, fixed_output, report, error);
listed!(TracksItem, output_path, probe, probe_error);

/// Adds the files that are not in the list yet.
fn add_new<T: Listed>(items: &mut Vec<T>, files: Vec<PathBuf>, new: impl Fn(PathBuf) -> T) {
    let mut known: std::collections::HashSet<String> =
        items.iter().map(|i| engine::key(i.path())).collect();
    let files = files.into_iter().filter(|f| known.insert(engine::key(f)));
    items.extend(files.map(new));
}

/// Every file that has not been read yet, including files added before FFmpeg was installed and
/// files whose first check was canceled.
fn unread<T: Listed>(items: &mut [T]) -> Vec<(usize, PathBuf)> {
    let unread = items.iter_mut().enumerate().filter(|(_, i)| i.is_unread());
    let queued = unread.map(|(idx, item)| {
        item.say("Queued");
        (idx, item.path().to_owned())
    });
    queued.collect()
}

/// A step of a job on one file of a list.
fn show_step<T: Listed>(items: &mut [T], idx: usize, step: (Option<f32>, Option<f64>, String)) {
    if let Some(item) = items.get_mut(idx) {
        item.progress(step.0, step.1);
        item.say(&step.2);
    }
}

fn places<T: Listed>(items: &[T]) -> Vec<(&Path, &Path)> {
    items.iter().map(|i| (i.path(), i.now())).collect()
}

/// The place of a tool in the lists that Change Format, Compress, Diagnose and Audio & Subtitles share.
fn shared_slot(tool: HomeTool) -> Option<usize> {
    match tool {
        HomeTool::Remux => Some(0),
        HomeTool::Diagnose => Some(1),
        HomeTool::Tracks => Some(2),
        HomeTool::Compress => Some(3),
        HomeTool::Player
        | HomeTool::Rename
        | HomeTool::TrimJoin
        | HomeTool::Crop
        | HomeTool::Recover => None,
    }
}

pub(crate) enum MediaEvent {
    PathsCollected {
        tool: HomeTool,
        paths: Vec<PathBuf>,
        dir_names: HashMap<PathBuf, std::collections::HashSet<String>>,
        dir_subs: HashMap<PathBuf, Vec<PathBuf>>,
        from_folder: bool,
    },
    FfmpegDownloaded(Result<install::FfmpegPaths, String>),
    FfmpegDownloadStatus(String),
    EncodersProbed(media::compress::EncoderCaps),
    RemuxProbed(usize, Result<MediaProbe, String>),
    RemuxProgress(usize, Option<f32>, Option<f64>, String),
    RemuxDone(usize, Result<media::SavedFile, MediaError>),
    RemuxBatchFinished,
    CompressProbed(usize, Result<MediaProbe, String>),
    CompressProgress(usize, Option<f32>, Option<f64>, String),
    CompressDone(usize, Result<media::compress::CompressOutcome, MediaError>),
    CompressBatchFinished,
    TrimProbed(usize, Result<MediaProbe, String>),
    TrimProgress(usize, Option<f32>, Option<f64>, String),
    TrimDone(usize, Result<media::trim::TrimOutcome, MediaError>),
    JoinProgress(Option<f32>, Option<f64>, String),
    JoinDone(Result<media::trim::JoinOutcome, MediaError>),
    TrimBatchFinished,
    DiagnoseProgress(usize, Option<f32>, Option<f64>, String),
    DiagnoseScanned(usize, ScanMode, Result<ScanReport, MediaError>),
    DiagnoseFixed(usize, Result<media::SavedFile, MediaError>),
    DiagnoseBatchFinished,
    RecoverChecked {
        idx: usize,
        assessment: BrokenAssessment,
        reference: Option<PathBuf>,
        mismatch: bool,
    },
    RecoverProgress(usize, Option<f32>),
    RecoverDone(usize, Result<RecoverOutcome, MediaError>),
    RecoverBatchFinished,
    TracksProbed(usize, Result<MediaProbe, String>),
    TracksProgress(usize, Option<f32>, Option<f64>, String),
    TracksDone(usize, Result<media::SavedFile, MediaError>),
    TracksExtracted(usize, Result<Vec<PathBuf>, MediaError>),
    TracksBatchFinished,
}

impl MediaEvent {
    fn is_progress(&self) -> bool {
        matches!(
            self,
            Self::FfmpegDownloadStatus(_)
                | Self::RemuxProgress(..)
                | Self::CompressProgress(..)
                | Self::TrimProgress(..)
                | Self::JoinProgress(..)
                | Self::DiagnoseProgress(..)
                | Self::RecoverProgress(..)
                | Self::TracksProgress(..)
        )
    }
}

/// Work in the background, as seen by the thread that does it.
struct Job {
    id: u64,
    tx: mpsc::Sender<(u64, MediaEvent)>,
    cancel: Arc<AtomicBool>,
    ctx: Context,
    started: Instant,
    last_repaint_ms: AtomicU64,
}

impl Job {
    fn send(&self, event: MediaEvent) {
        let is_progress = event.is_progress();
        if self.tx.send((self.id, event)).is_ok() {
            if !is_progress {
                self.ctx.request_repaint();
            } else {
                let now_ms = (self.started.elapsed().as_millis() as u64).max(1);
                let prev_ms = self.last_repaint_ms.load(Ordering::Relaxed);
                if prev_ms == 0 || now_ms.saturating_sub(prev_ms) >= 50 {
                    self.last_repaint_ms.store(now_ms, Ordering::Relaxed);
                    self.ctx.request_repaint();
                } else {
                    self.ctx
                        .request_repaint_after(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    fn is_canceled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Reads what is in every file, several at once.
    fn probe_all(
        self,
        ffmpeg: install::FfmpegPaths,
        files: Vec<(usize, PathBuf)>,
        probed: fn(usize, Result<MediaProbe, String>) -> MediaEvent,
        finished: MediaEvent,
    ) {
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ffmpeg);
            run_parallel_pool(files, &self.cancel, |(idx, path)| {
                match backend.probe_with_cancel(&path, &self.cancel) {
                    Err(MediaError::Canceled) => {}
                    result => self.send(probed(idx, result.map_err(|e| e.message().to_owned()))),
                }
            });
            self.send(finished);
        });
    }

    /// The encoders of this computer. They are looked for once, which takes a moment.
    fn encoders(
        &self,
        known: Option<media::compress::EncoderCaps>,
        ffmpeg: &Path,
    ) -> Result<media::compress::EncoderCaps, String> {
        if let Some(known) = known {
            return Ok(known);
        }
        let found = media::compress::probe_encoders(ffmpeg)?;
        self.send(MediaEvent::EncodersProbed(found.clone()));
        Ok(found)
    }
}

/// One line above a tool's main button that says why the files just sent to it did not load.
pub(crate) struct ToolNotice {
    tool: HomeTool,
    text: String,
    /// Only true while another job is running, so it goes away with that job.
    until_idle: bool,
}

/// Follows a job over all of its files.
pub(crate) struct JobMeter {
    started: Instant,
    /// The files in the order they are worked on, with their sizes.
    files: Vec<(usize, u64)>,
    done: usize,
}

impl JobMeter {
    fn new(files: Vec<(usize, u64)>) -> Self {
        Self {
            started: Instant::now(),
            files,
            done: 0,
        }
    }

    pub(super) fn total(&self) -> usize {
        self.files.len()
    }

    /// The file being worked on, counted from one.
    pub(super) fn current(&self) -> usize {
        (self.done + 1).min(self.files.len())
    }

    /// How many files still go before this one. `None` when it is not waiting.
    pub(super) fn ahead_of(&self, idx: usize) -> Option<usize> {
        let at = self.files.iter().position(|(i, _)| *i == idx)?;
        at.checked_sub(self.done + 1)
    }

    fn bytes(&self) -> (f64, f64, f64) {
        let size = |part: &[(usize, u64)]| part.iter().map(|(_, b)| (*b).max(1) as f64).sum();
        let done = self.done.min(self.files.len());
        let next = (done + 1).min(self.files.len());
        (
            size(&self.files[..done]),
            size(&self.files[done..next]),
            size(&self.files[next..]),
        )
    }

    /// Progress over all files, when the current one is at `frac`.
    pub(super) fn overall(&self, frac: f32) -> f32 {
        let (before, now, after) = self.bytes();
        let total = before + now + after;
        if total <= 0. {
            return 0.;
        }
        ((before + now * f64::from(frac.clamp(0., 1.))) / total) as f32
    }

    /// Time left for all files. `current` is FFmpeg's own guess for the file it is working on.
    pub(super) fn secs_left(&self, frac: f32, current: Option<f64>) -> Option<f64> {
        let (before, now, after) = self.bytes();
        let read = before + now * f64::from(frac.clamp(0., 1.));
        let spent = self.started.elapsed().as_secs_f64();
        let per_byte = (spent >= 2. && read > 0.).then_some(spent / read);
        match current {
            Some(secs) if after <= 0. => Some(secs),
            Some(secs) => Some(secs + after * per_byte?),
            None => Some((before + now + after - read) * per_byte?),
        }
    }
}

/// How a job ended. Its tool shows this until something in the list changes.
pub(crate) struct Finished {
    pub(super) tool: HomeTool,
    pub(super) worked: usize,
    pub(super) failed: usize,
    pub(super) replaced: bool,
    pub(super) folder: Option<PathBuf>,
}

pub(super) type SampleEstimateKey = (
    PathBuf,
    u64,
    media::compress::CompressPreset,
    media::compress::VideoCodec,
    media::compress::EncodeAccel,
);

pub(crate) struct MediaState {
    pub ffmpeg_paths: Option<install::FfmpegPaths>,
    pub ffmpeg_checked: bool,
    pub ffmpeg_downloading: bool,
    pub ffmpeg_status: String,
    pub ffmpeg_error: Option<String>,
    pub encoder_caps: Option<media::compress::EncoderCaps>,
    pub encoder_caps_probing: bool,
    encoder_caps_rx: Option<mpsc::Receiver<Option<media::compress::EncoderCaps>>>,
    pub remux_items: Vec<RemuxItem>,
    pub remux_selected: Option<usize>,
    pub remux_target: Option<TargetContainer>,
    pub remux_replace: bool,
    pub remux_running: bool,
    pub remux_probing: bool,
    pub remux_active_idx: Option<usize>,
    pub compress_items: Vec<CompressItem>,
    pub compress_selected: Option<usize>,
    pub compress_preset: media::compress::CompressPreset,
    pub compress_codec: media::compress::VideoCodec,
    pub compress_accel: media::compress::EncodeAccel,
    pub compress_target_text: String,
    pub compress_parse_error: Option<String>,
    pub compress_replace: bool,
    pub compress_running: bool,
    pub compress_probing: bool,
    pub compress_active_idx: Option<usize>,
    pub compress_sample_cache: HashMap<SampleEstimateKey, u64>,
    pub compress_sample_in_flight: Option<(SampleEstimateKey, Arc<AtomicBool>)>,
    compress_sample_rx: Option<mpsc::Receiver<(SampleEstimateKey, Option<u64>)>>,
    pub trim_items: Vec<TrimItem>,
    pub trim_selected: Option<usize>,
    pub trim_join_tab: bool,
    pub trim_start_text: String,
    pub trim_end_text: String,
    pub trim_time_error: Option<String>,
    pub trim_mode: media::trim::CutMode,
    pub trim_accuracy: media::trim::CutAccuracy,
    pub trim_replace: bool,
    pub trim_running: bool,
    pub trim_probing: bool,
    pub trim_active_idx: Option<usize>,
    pub join_accuracy: media::trim::CutAccuracy,
    pub join_progress: Option<f32>,
    pub join_output: Option<PathBuf>,
    pub join_duration_secs: Option<f64>,
    pub join_error: Option<String>,
    pub join_note: Option<String>,
    pub timelines: HashMap<PathBuf, TimelineState>,
    timeline_order: VecDeque<PathBuf>,
    timeline_slot: Option<TimelineSlot>,
    timeline_cancel: Arc<AtomicBool>,
    timeline_rx: Option<mpsc::Receiver<TimelineTile>>,
    pub(super) trim_view: super::timeline::TimeView,
    pub(super) zoom_tiles: super::timeline::ZoomTiles,
    pub trim_playhead_secs: f64,
    pub trim_muted: bool,
    pub trim_player: Option<media::player::PreviewPlayer>,
    pub trim_player_tex: Option<(PathBuf, f64, egui::TextureHandle)>,
    pub trim_player_error: Option<String>,
    pub scrub_frame: Option<(PathBuf, f64, egui::TextureHandle)>,
    pub(super) scrub_pending: Option<(PathBuf, f64, Instant)>,
    scrub_slot: Option<ScrubSlot>,
    scrub_rx: Option<mpsc::Receiver<ScrubFrame>>,
    pub diagnose_items: Vec<DiagnoseItem>,
    pub diagnose_selected: Option<usize>,
    pub diagnose_batch_tab: bool,
    pub diagnose_replace: bool,
    pub diagnose_running: bool,
    pub diagnose_active_idx: Option<usize>,
    pub recover_items: Vec<RecoverItem>,
    pub recover_selected: Option<usize>,
    pub recover_running: bool,
    pub recover_checking: bool,
    pub tracks_items: Vec<TracksItem>,
    pub tracks_selected: Option<usize>,
    pub tracks_batch_tab: bool,
    pub tracks_batch: media::tracks::BatchTrackRules,
    pub tracks_replace: bool,
    pub tracks_running: bool,
    pub tracks_probing: bool,
    pub tracks_active_idx: Option<usize>,
    pub crop: super::crop_page::CropState,
    pub meter: Option<JobMeter>,
    pub finished: Option<Finished>,
    /// Counts up when files are added to Change Format, Compress, Diagnose or Audio & Subtitles.
    /// They show the same files, and each tool picks up the new ones when it is opened.
    files_added: u64,
    files_seen: [u64; 4],
    pub(super) notice: Option<ToolNotice>,
    /// Tools whose files still need their first check now that FFmpeg is installed.
    pub(super) waiting_tools: Vec<HomeTool>,
    pub inspector_width: f32,
    pub thumbs: HashMap<PathBuf, ThumbState>,
    thumb_order: VecDeque<PathBuf>,
    thumb_queue: Option<ThumbQueue>,
    thumb_rx: Option<mpsc::Receiver<(PathBuf, Option<media::ThumbnailImage>)>>,
    pub previews: HashMap<PathBuf, PreviewFramesState>,
    preview_order: VecDeque<PathBuf>,
    preview_slot: Option<PreviewSlot>,
    preview_rx: Option<mpsc::Receiver<(PathBuf, Vec<media::ThumbnailImage>, usize)>>,
    pub loading_paths: bool,
    pending_paths: Option<(HomeTool, Vec<PathBuf>)>,
    dir_entries_cache: HashMap<PathBuf, std::collections::HashSet<String>>,
    next_job_id: u64,
    active_job_id: u64,
    pub rx: Option<mpsc::Receiver<(u64, MediaEvent)>>,
    pub cancel: Arc<AtomicBool>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            ffmpeg_paths: None,
            ffmpeg_checked: false,
            ffmpeg_downloading: false,
            ffmpeg_status: String::new(),
            ffmpeg_error: None,
            encoder_caps: None,
            encoder_caps_probing: false,
            encoder_caps_rx: None,
            remux_items: Vec::new(),
            remux_selected: None,
            remux_target: None,
            remux_replace: false,
            remux_running: false,
            remux_probing: false,
            remux_active_idx: None,
            compress_items: Vec::new(),
            compress_selected: None,
            compress_preset: media::compress::CompressPreset::Medium,
            compress_codec: media::compress::VideoCodec::H264,
            compress_accel: media::compress::EncodeAccel::Gpu,
            compress_target_text: "25 MB".into(),
            compress_parse_error: None,
            compress_replace: false,
            compress_running: false,
            compress_probing: false,
            compress_active_idx: None,
            compress_sample_cache: HashMap::new(),
            compress_sample_in_flight: None,
            compress_sample_rx: None,
            trim_items: Vec::new(),
            trim_selected: None,
            trim_join_tab: false,
            trim_start_text: String::new(),
            trim_end_text: String::new(),
            trim_time_error: None,
            trim_mode: media::trim::CutMode::Keep,
            trim_accuracy: media::trim::CutAccuracy::Fast,
            trim_replace: false,
            trim_running: false,
            trim_probing: false,
            trim_active_idx: None,
            join_accuracy: media::trim::CutAccuracy::Fast,
            join_progress: None,
            join_output: None,
            join_duration_secs: None,
            join_error: None,
            join_note: None,
            timelines: HashMap::new(),
            timeline_order: VecDeque::new(),
            timeline_slot: None,
            timeline_cancel: Arc::new(AtomicBool::new(false)),
            timeline_rx: None,
            trim_view: Default::default(),
            zoom_tiles: Default::default(),
            trim_playhead_secs: 0.0,
            trim_muted: false,
            trim_player: None,
            trim_player_tex: None,
            trim_player_error: None,
            scrub_frame: None,
            scrub_pending: None,
            scrub_slot: None,
            scrub_rx: None,
            diagnose_items: Vec::new(),
            diagnose_selected: None,
            diagnose_batch_tab: false,
            diagnose_replace: false,
            diagnose_running: false,
            diagnose_active_idx: None,
            recover_items: Vec::new(),
            recover_selected: None,
            recover_running: false,
            recover_checking: false,
            tracks_items: Vec::new(),
            tracks_selected: None,
            tracks_batch_tab: false,
            tracks_batch: Default::default(),
            tracks_replace: false,
            tracks_running: false,
            tracks_probing: false,
            tracks_active_idx: None,
            crop: Default::default(),
            meter: None,
            finished: None,
            files_added: 0,
            files_seen: [0; 4],
            notice: None,
            waiting_tools: Vec::new(),
            inspector_width: 0.0,
            thumbs: HashMap::new(),
            thumb_order: VecDeque::new(),
            thumb_queue: None,
            thumb_rx: None,
            previews: HashMap::new(),
            preview_order: VecDeque::new(),
            preview_slot: None,
            preview_rx: None,
            loading_paths: false,
            pending_paths: None,
            dir_entries_cache: HashMap::new(),
            next_job_id: 0,
            active_job_id: 0,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

const THUMB_QUEUE_CAP: usize = 32;

impl MediaState {
    pub fn target(&self) -> TargetContainer {
        self.remux_target.unwrap_or(TargetContainer::Mp4)
    }

    pub fn has_running_mutating_job(&self) -> bool {
        self.ffmpeg_downloading
            || self.remux_running
            || self.compress_running
            || self.trim_running
            || self.crop.running
            || self.diagnose_running
            || self.recover_running
            || self.tracks_running
    }

    pub fn is_checking(&self) -> bool {
        self.loading_paths
            || self.remux_probing
            || self.compress_probing
            || self.trim_probing
            || self.crop.checking()
            || self.recover_checking
            || self.tracks_probing
    }

    pub fn is_busy(&self) -> bool {
        self.has_running_mutating_job() || self.is_checking()
    }

    /// Files in the chosen format already have nothing to convert.
    pub(super) fn remux_already(&self, item: &RemuxItem) -> bool {
        !item.done
            && item
                .probe
                .as_ref()
                .is_some_and(|probe| probe.is_already(self.target()))
    }

    pub(super) fn remux_runnable(&self, item: &RemuxItem) -> bool {
        !item.done
            && item.plan.as_ref().is_some_and(|plan| !plan.blocked)
            && !self.remux_already(item)
    }

    pub(super) fn compress_runnable(item: &CompressItem) -> bool {
        !item.done
            && item.probe.is_some()
            && item.probe_error.is_none()
            && item.plan.as_ref().is_some_and(|plan| !plan.blocked)
    }

    pub(super) fn trim_item_ready(&self, idx: usize) -> bool {
        let Some(item) = self.trim_items.get(idx) else {
            return false;
        };
        let Some(dur) = item
            .probe
            .as_ref()
            .and_then(|p| p.duration_secs)
            .filter(|d| d.is_finite() && *d > 0.2)
        else {
            return false;
        };
        if item.probe_error.is_some() || self.trim_time_error.is_some() {
            return false;
        }
        let s = item.start_secs;
        let e = item.end_secs;
        s >= 0.0 && e <= dur && s < e - 0.1 && !(s <= 0.05 && e >= dur - 0.05)
    }

    pub(super) fn sync_trim_inputs_for_selected(&mut self) {
        self.stop_trim_playback();
        self.trim_time_error = None;
        self.trim_view = Default::default();
        if let Some(item) = self.trim_selected.and_then(|i| self.trim_items.get(i)) {
            self.trim_start_text = media::trim::format_timestamp(item.start_secs);
            self.trim_end_text = media::trim::format_timestamp(item.end_secs);
            self.trim_playhead_secs = item.start_secs;
            if self
                .scrub_frame
                .as_ref()
                .is_some_and(|(p, ..)| p != item.now())
            {
                self.scrub_frame = None;
            }
            if self
                .trim_player_tex
                .as_ref()
                .is_some_and(|(p, ..)| p != item.now())
            {
                self.trim_player_tex = None;
            }
        } else {
            self.trim_start_text.clear();
            self.trim_end_text.clear();
            self.trim_playhead_secs = 0.0;
            self.scrub_frame = None;
            self.trim_player_tex = None;
        }
        self.scrub_pending = None;
    }

    pub(super) fn trim_is_playing(&self) -> bool {
        self.trim_player
            .as_ref()
            .is_some_and(|p| !p.paused && !p.ended)
    }

    pub(super) fn pause_trim_playback(&mut self, allow_spawn: bool, ctx: &Context) {
        let paused_at = if let Some(player) = self.trim_player.as_mut() {
            player.set_paused(true);
            self.trim_playhead_secs = player.last_pts;
            Some((player.path.clone(), player.last_pts))
        } else {
            None
        };
        if let Some((path, pts)) = paused_at {
            // Upgrade the frozen playback frame seamlessly to a sharp accurate-seek frame.
            self.request_scrub_frame(&path, pts, true, allow_spawn, ctx);
        }
    }

    pub(super) fn stop_trim_playback(&mut self) {
        if let Some(player) = self.trim_player.take() {
            self.trim_playhead_secs = player.last_pts;
            drop(player);
        }
    }

    pub(super) fn resume_or_start_trim_playback(
        &mut self,
        idx: usize,
        from_secs: f64,
        stop_at: Option<f64>,
        ctx: &Context,
    ) {
        let target_path = self.trim_items.get(idx).map(|i| i.now().to_path_buf());
        if let (Some(player), Some(tp)) = (self.trim_player.as_mut(), target_path.as_ref())
            && player.paused
            && !player.ended
            && &player.path == tp
            && (player.last_pts - from_secs).abs() < 0.08
            && player.stop_at_secs == stop_at
        {
            player.set_paused(false);
            ctx.request_repaint();
            return;
        }
        self.start_trim_playback(idx, from_secs, stop_at, ctx);
    }

    pub(super) fn start_trim_playback(
        &mut self,
        idx: usize,
        from_secs: f64,
        stop_at: Option<f64>,
        ctx: &Context,
    ) {
        self.stop_trim_playback();
        self.trim_player_error = None;
        let Some(ff_paths) = self.ffmpeg_paths.clone() else {
            return;
        };
        let Some(item) = self.trim_items.get(idx) else {
            return;
        };
        let Some(probe) = item.probe.as_ref() else {
            return;
        };
        let Some(dur) = probe.duration_secs.filter(|d| d.is_finite() && *d > 0.2) else {
            return;
        };
        let v = probe
            .streams
            .iter()
            .find(|s| s.kind == media::StreamKind::Video && !s.is_attached_pic);
        let has_audio = probe
            .streams
            .iter()
            .any(|s| s.kind == media::StreamKind::Audio);
        let (src_w, src_h) = (
            v.and_then(|s| s.width).unwrap_or(640),
            v.and_then(|s| s.height).unwrap_or(360),
        );
        let src_fps = v.and_then(super::super::media::StreamInfo::fps_f64);
        let path = item.now().to_path_buf();
        let start = from_secs.clamp(0.0, (dur - 0.05).max(0.0));
        match media::player::PreviewPlayer::start(
            &ff_paths.ffmpeg,
            &path,
            start,
            stop_at,
            dur,
            src_w,
            src_h,
            src_fps,
            has_audio,
            self.trim_muted,
        ) {
            Ok(player) => {
                self.trim_playhead_secs = start;
                self.trim_player = Some(player);
                ctx.request_repaint();
            }
            Err(e) => {
                self.trim_player_error = Some(e);
            }
        }
    }

    pub(super) fn request_scrub_frame(
        &mut self,
        path: &Path,
        ts_secs: f64,
        immediate: bool,
        allow_spawn: bool,
        ctx: &Context,
    ) {
        if !allow_spawn || self.ffmpeg_paths.is_none() {
            return;
        }
        let ts = ts_secs.max(0.0);
        if immediate {
            self.scrub_pending = None;
            self.dispatch_scrub_frame(path, ts, ctx);
        } else {
            self.scrub_pending = Some((
                path.to_path_buf(),
                ts,
                Instant::now() + Duration::from_millis(55),
            ));
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn dispatch_scrub_frame(&mut self, path: &Path, ts_secs: f64, ctx: &Context) {
        let Some(ff_paths) = self.ffmpeg_paths.clone() else {
            return;
        };
        if self.scrub_slot.is_none() {
            let slot: ScrubSlot =
                Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
            let worker_slot = Arc::clone(&slot);
            let (done_tx, done_rx) = mpsc::channel::<ScrubFrame>();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let backend = FfmpegBackend::new(ff_paths);
                while let Some((p, ts)) = next_wanted(&worker_slot) {
                    if let Some(img) = backend.extract_exact_frame(&p, ts, 960) {
                        if done_tx.send((p, ts, img)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                }
            });
            self.scrub_slot = Some(slot);
            self.scrub_rx = Some(done_rx);
        }
        if let Some(slot) = &self.scrub_slot
            && let Ok(mut guard) = slot.0.lock()
        {
            *guard = Some((path.to_path_buf(), ts_secs));
            slot.1.notify_one();
        }
    }

    pub(super) fn current_trim_preview(
        &self,
        path: &Path,
        dur: f64,
    ) -> Option<&egui::TextureHandle> {
        // 1. Live active playback displays the real-time decoded player texture once it reaches
        //    the current playhead window (preserving any scrubbed frame during pre-roll).
        if self.trim_is_playing()
            && self.trim_player.as_ref().is_some_and(|p| p.path == path)
            && let Some((tp, pts, tex)) = &self.trim_player_tex
            && tp == path
            && (*pts - self.trim_playhead_secs).abs() <= 0.5
        {
            return Some(tex);
        }
        let target = self.trim_playhead_secs;
        let scrub_match = self.scrub_frame.as_ref().filter(|(sp, _, _)| sp == path);
        let player_match = self
            .trim_player_tex
            .as_ref()
            .filter(|(tp, _, _)| tp == path);

        // 2. Exact sharp scrub frame already decoded for the current playhead.
        if let Some((_, sts, stex)) = scrub_match
            && (*sts - target).abs() <= 0.15
        {
            return Some(stex);
        }
        // 3. Frozen last playback frame right where the user paused (never flashes black!).
        if let Some((_, pts, ptex)) = player_match
            && (*pts - target).abs() <= 0.45
        {
            return Some(ptex);
        }
        // 4. While dragging across the timeline before the debounced 960px frame lands, use the
        //    closest already-decoded timeline tile if it's nearer than stale scrub/player frames.
        let tile_step = (dur / 16.0).max(0.25);
        if let Some(frames) = self.timeline_textures(path)
            && !frames.is_empty()
        {
            let frac = (target / dur.max(0.1)).clamp(0.0, 0.999) as f32;
            let idx = (frac * frames.len() as f32).floor() as usize;
            if let Some(Some(t)) = frames.get(idx.min(frames.len() - 1)) {
                let best_exact_dist = scrub_match
                    .map(|(_, ts, _)| (*ts - target).abs())
                    .into_iter()
                    .chain(player_match.map(|(_, ts, _)| (*ts - target).abs()))
                    .fold(f64::INFINITY, f64::min);
                if best_exact_dist > tile_step {
                    return Some(t);
                }
            }
        }
        if let Some((_, _, stex)) = scrub_match {
            return Some(stex);
        }
        if let Some((_, _, ptex)) = player_match {
            return Some(ptex);
        }
        if let Some(frames) = self.timeline_textures(path)
            && let Some(first) = frames.iter().flatten().next()
        {
            return Some(first);
        }
        match self.thumbs.get(path) {
            Some(ThumbState::Ready(t)) => Some(t),
            _ => None,
        }
    }

    pub(super) fn apply_trim_text_inputs(&mut self, idx: usize, dur: f64) {
        let start = match media::trim::parse_timestamp(&self.trim_start_text) {
            Ok(v) => v,
            Err(e) => {
                self.trim_time_error = Some(e);
                return;
            }
        };
        let end = match media::trim::parse_timestamp(&self.trim_end_text) {
            Ok(v) => v,
            Err(e) => {
                self.trim_time_error = Some(e);
                return;
            }
        };
        if start >= end - 0.1 || end > dur + 0.05 {
            self.trim_time_error = Some("Start must be before End within the video length.".into());
            return;
        }
        self.trim_time_error = None;
        if let Some(item) = self.trim_items.get_mut(idx) {
            item.start_secs = start.clamp(0.0, dur);
            item.end_secs = end.clamp(0.0, dur);
        }
        self.forget_finished(HomeTool::TrimJoin);
    }

    pub(super) fn move_trim_item(&mut self, idx: usize, delta: isize) {
        let Some(new_idx) = idx.checked_add_signed(delta) else {
            return;
        };
        if idx >= self.trim_items.len() || new_idx >= self.trim_items.len() {
            return;
        }
        self.trim_items.swap(idx, new_idx);
        if self.trim_selected == Some(idx) {
            self.trim_selected = Some(new_idx);
        } else if self.trim_selected == Some(new_idx) {
            self.trim_selected = Some(idx);
        }
        self.join_output = None;
        self.join_error = None;
        self.forget_finished(HomeTool::TrimJoin);
    }

    /// Whether this file is part of what "Apply" does, in the open tab.
    pub(super) fn tracks_ticked(&self, idx: usize) -> bool {
        let Some(item) = self.tracks_items.get(idx) else {
            return false;
        };
        if self.tracks_batch_tab {
            item.ticked
        } else {
            let open = self.tracks_selected == Some(idx);
            item.ticked_here.unwrap_or(item.edited || open)
        }
    }

    /// A file replaced under its own name no longer matches what was read from it.
    pub(super) fn tracks_editable(item: &TracksItem) -> bool {
        item.probe.is_some()
            && !(item.done
                && item
                    .output_path
                    .as_ref()
                    .is_some_and(|o| engine::key(o) == engine::key(&item.path)))
    }

    /// What finished is only worth showing until the list changes.
    pub(super) fn forget_finished(&mut self, tool: HomeTool) {
        self.finished.take_if(|f| f.tool == tool);
        if tool == HomeTool::TrimJoin {
            self.join_note = None;
            self.join_duration_secs = None;
        } else if tool == HomeTool::Crop {
            self.crop.done_summary = None;
        }
    }

    pub(super) fn notice_for(&self, tool: HomeTool) -> Option<&str> {
        self.notice
            .as_ref()
            .filter(|n| n.tool == tool)
            .map(|n| n.text.as_str())
    }

    /// Files left mid-task would otherwise look busy forever. They only say "Canceled" when
    /// someone canceled: before FFmpeg is installed they are simply not checked yet.
    fn release_unfinished_items(&mut self, canceled: &str) {
        let canceled = if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            canceled
        } else {
            ""
        };
        for item in &mut self.diagnose_items {
            if item.scanning || item.deep_scanning || item.fixing {
                item.scanning = false;
                item.deep_scanning = false;
                item.fixing = false;
                item.progress = None;
                item.secs_left = None;
                item.status = canceled.to_owned();
            }
        }
        for item in &mut self.remux_items {
            if item.probe.is_none() && item.probe_error.is_none() {
                item.status = canceled.to_owned();
            }
        }
        for item in &mut self.compress_items {
            if item.probe.is_none() && item.probe_error.is_none() {
                item.status = canceled.to_owned();
            }
        }
        for item in &mut self.trim_items {
            if item.probe.is_none() && item.probe_error.is_none() {
                item.status = canceled.to_owned();
            }
            item.progress = None;
            item.secs_left = None;
        }
        self.join_progress = None;
        for item in &mut self.tracks_items {
            if item.probe.is_none() && item.probe_error.is_none() {
                item.status = canceled.to_owned();
            }
        }
        for item in &mut self.recover_items {
            let unfinished = item.running || (item.assessment.is_none() && item.outcome.is_none());
            item.canceled |= unfinished && !canceled.is_empty();
            item.running = false;
            item.progress = None;
        }
        for item in &mut self.crop.items {
            item.detecting = false;
            item.progress = None;
        }
    }

    fn file_done(&mut self) {
        if let Some(meter) = &mut self.meter {
            meter.done += 1;
        }
    }

    /// Everything before it no longer counts.
    fn start_job(&mut self, ctx: &Context) -> Job {
        self.notice.take_if(|n| !n.until_idle);
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        self.active_job_id = self.next_job_id;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.cancel = Arc::new(AtomicBool::new(false));
        Job {
            id: self.next_job_id,
            tx,
            cancel: Arc::clone(&self.cancel),
            ctx: ctx.clone(),
            started: Instant::now(),
            last_repaint_ms: AtomicU64::new(0),
        }
    }

    pub(super) fn insert_thumb(&mut self, path: PathBuf, state: ThumbState) {
        if !self.thumbs.contains_key(&path) {
            // Evict the oldest finished thumbnail. Pending ones are still queued or being
            // extracted; dropping them would waste that FFmpeg work and re-request the row.
            let mut rotations = self.thumb_order.len();
            while self.thumbs.len() >= THUMB_CACHE_CAP {
                let Some(oldest) = self.thumb_order.pop_front() else {
                    break;
                };
                if rotations > 0 && matches!(self.thumbs.get(&oldest), Some(ThumbState::Pending)) {
                    rotations -= 1;
                    self.thumb_order.push_back(oldest);
                    continue;
                }
                self.thumbs.remove(&oldest);
            }
            self.thumb_order.push_back(path.clone());
        }
        self.thumbs.insert(path, state);
    }

    pub(super) fn clear_thumb_queue(&mut self) {
        if let Some(q_arc) = &self.thumb_queue
            && let Ok(mut q) = q_arc.0.lock()
        {
            for (dropped, _) in q.drain(..) {
                if matches!(self.thumbs.get(&dropped), Some(ThumbState::Pending)) {
                    self.thumbs.remove(&dropped);
                }
            }
        }
        self.thumb_order.retain(|p| self.thumbs.contains_key(p));
    }

    pub fn ensure_ffmpeg_checked(&mut self, data_dir: &Path) {
        if !self.ffmpeg_checked {
            self.ffmpeg_paths = if crate::IS_PLAYER.load(Ordering::Relaxed) {
                install::discover_ffmpeg_for_player(data_dir)
            } else {
                install::discover_ffmpeg(data_dir)
            };
            self.ffmpeg_checked = true;
        }
    }

    pub fn request_thumbs_batch(
        &mut self,
        reqs: Vec<(PathBuf, Option<f64>)>,
        allow_spawn: bool,
        ctx: &Context,
    ) {
        if !allow_spawn || reqs.is_empty() {
            return;
        }
        let mut seen = std::collections::HashSet::with_capacity(reqs.len());
        let pending: Vec<(PathBuf, Option<f64>)> = reqs
            .into_iter()
            .filter(|(p, _)| !self.thumbs.contains_key(p) && seen.insert(p.clone()))
            .collect();
        if pending.is_empty() {
            return;
        }
        let Some(ff_paths) = self.ffmpeg_paths.clone() else {
            return;
        };
        if self.thumb_queue.is_none() {
            let shared: ThumbQueue = Arc::new((
                std::sync::Mutex::new(VecDeque::<(PathBuf, Option<f64>)>::new()),
                std::sync::Condvar::new(),
            ));
            let (done_tx, done_rx) = mpsc::channel::<(PathBuf, Option<media::ThumbnailImage>)>();
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 2));
            for _ in 0..workers {
                let worker_q = Arc::clone(&shared);
                let tx = done_tx.clone();
                let paths = ff_paths.clone();
                let repaint = ctx.clone();
                std::thread::spawn(move || {
                    let backend = FfmpegBackend::new(paths);
                    loop {
                        let item = {
                            let Ok(mut q) = worker_q.0.lock() else {
                                break;
                            };
                            while q.is_empty() {
                                match worker_q.1.wait(q) {
                                    Ok(guard) => q = guard,
                                    Err(_) => return,
                                }
                            }
                            q.pop_front()
                        };
                        let Some((p, dur)) = item else {
                            continue;
                        };
                        let img = backend.extract_thumbnail(&p, dur);
                        if tx.send((p, img)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                });
            }
            self.thumb_queue = Some(shared);
            self.thumb_rx = Some(done_rx);
        }
        let dropped: Vec<PathBuf> = if let Some(q_arc) = &self.thumb_queue
            && let Ok(mut q) = q_arc.0.lock()
        {
            for item in pending.iter().rev() {
                q.push_front(item.clone());
            }
            let mut evicted = Vec::new();
            while q.len() > THUMB_QUEUE_CAP {
                if let Some((old_p, _)) = q.pop_back() {
                    evicted.push(old_p);
                }
            }
            q_arc.1.notify_all();
            evicted
        } else {
            return;
        };
        for old_p in dropped {
            if matches!(self.thumbs.get(&old_p), Some(ThumbState::Pending)) {
                self.thumbs.remove(&old_p);
                self.thumb_order.retain(|p| p != &old_p);
            }
        }
        for (key, _) in pending {
            self.insert_thumb(key, ThumbState::Pending);
        }
    }

    pub fn request_preview_frames(
        &mut self,
        path: &Path,
        duration_secs: Option<f64>,
        allow_spawn: bool,
        ctx: &Context,
    ) {
        if !allow_spawn || self.previews.contains_key(path) {
            return;
        }
        let Some(ff_paths) = self.ffmpeg_paths.clone() else {
            return;
        };
        if self.preview_slot.is_none() {
            let slot: PreviewSlot =
                Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
            let worker_slot = Arc::clone(&slot);
            let (done_tx, done_rx) =
                mpsc::channel::<(PathBuf, Vec<media::ThumbnailImage>, usize)>();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let backend = FfmpegBackend::new(ff_paths);
                while let Some((p, dur)) = next_wanted(&worker_slot) {
                    let (frames, best_idx) = backend.extract_preview_frames(&p, dur);
                    if done_tx.send((p, frames, best_idx)).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            });
            self.preview_slot = Some(slot);
            self.preview_rx = Some(done_rx);
        }
        let key = path.to_path_buf();
        let replaced = if let Some(slot) = &self.preview_slot
            && let Ok(mut guard) = slot.0.lock()
        {
            let prev = guard.replace((key.clone(), duration_secs));
            slot.1.notify_one();
            prev
        } else {
            return;
        };
        if let Some((old_p, _)) = replaced
            && old_p != key
            && matches!(self.previews.get(&old_p), Some(PreviewFramesState::Pending))
        {
            self.previews.remove(&old_p);
            self.preview_order.retain(|p| p != &old_p);
        }
        while self.previews.len() >= PREVIEW_CACHE_CAP {
            if let Some(oldest) = self.preview_order.pop_front() {
                self.previews.remove(&oldest);
            } else {
                break;
            }
        }
        self.previews
            .insert(key.clone(), PreviewFramesState::Pending);
        self.preview_order.push_back(key);
    }

    pub fn request_timeline_frames(
        &mut self,
        path: &Path,
        duration_secs: f64,
        allow_spawn: bool,
        ctx: &Context,
    ) {
        if !allow_spawn || self.timelines.contains_key(path) {
            return;
        }
        let Some(ff_paths) = self.ffmpeg_paths.clone() else {
            return;
        };
        if self.timeline_slot.is_none() {
            let slot: TimelineSlot =
                Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
            let worker_slot = Arc::clone(&slot);
            let cancel_flag = Arc::clone(&self.timeline_cancel);
            let (done_tx, done_rx) = mpsc::channel::<TimelineTile>();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let backend = FfmpegBackend::new(ff_paths);
                while let Some((p, dur)) = next_wanted(&worker_slot) {
                    cancel_flag.store(false, Ordering::Release);
                    let tx = &done_tx;
                    let rp = &repaint;
                    let p_ref = &p;
                    backend.extract_timeline_frames_streaming(
                        p_ref,
                        dur,
                        16,
                        &cancel_flag,
                        |total, idx, _ts, img| {
                            if tx.send((p_ref.clone(), total, idx, img)).is_ok() {
                                rp.request_repaint();
                            }
                        },
                    );
                }
            });
            self.timeline_slot = Some(slot);
            self.timeline_rx = Some(done_rx);
        }
        // Immediately cancel any previous clip's FFmpeg filmstrip pipe so switching clips is instant.
        self.timeline_cancel.store(true, Ordering::Release);
        let key = path.to_path_buf();
        let replaced = if let Some(slot) = &self.timeline_slot
            && let Ok(mut guard) = slot.0.lock()
        {
            let prev = guard.replace((key.clone(), duration_secs));
            slot.1.notify_one();
            prev
        } else {
            return;
        };
        if let Some((old_p, _)) = replaced
            && old_p != key
            && matches!(self.timelines.get(&old_p), Some(TimelineState::Pending))
        {
            self.timelines.remove(&old_p);
            self.timeline_order.retain(|p| p != &old_p);
        }
        while self.timelines.len() >= TIMELINE_CACHE_CAP {
            if let Some(oldest) = self.timeline_order.pop_front() {
                self.timelines.remove(&oldest);
            } else {
                break;
            }
        }
        self.timelines.insert(key.clone(), TimelineState::Pending);
        self.timeline_order.push_back(key);
    }

    pub(super) fn timeline_textures(&self, path: &Path) -> Option<&[Option<egui::TextureHandle>]> {
        match self.timelines.get(path) {
            Some(TimelineState::Streaming { frames }) if !frames.is_empty() => Some(frames),
            _ => None,
        }
    }

    pub(super) fn prune_dir_entries_cache(&mut self) {
        let mut keep = std::collections::HashSet::new();
        for p in self
            .remux_items
            .iter()
            .map(|i| &i.path)
            .chain(self.compress_items.iter().map(|i| &i.path))
            .chain(self.trim_items.iter().map(|i| &i.path))
            .chain(self.diagnose_items.iter().map(|i| &i.path))
            .chain(self.tracks_items.iter().map(|i| &i.path))
        {
            if let Some(par) = p.parent() {
                keep.insert(par);
            }
        }
        self.dir_entries_cache
            .retain(|dir, _| keep.contains(dir.as_path()));
    }

    pub fn recompute_remux_plans(&mut self) {
        let target = self.target();
        let replace = self.remux_replace;
        let mut reserved_by_dir: HashMap<PathBuf, std::collections::HashSet<String>> =
            self.dir_entries_cache.clone();
        for item in &mut self.remux_items {
            if let Some(probe) = &item.probe {
                let parent = item
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let reserved = reserved_by_dir.entry(parent).or_default();
                item.plan = Some(compat::plan_remux_with_reserved(
                    probe, target, &item.path, replace, reserved,
                ));
            }
        }
    }

    pub(super) fn ensure_encoders_probed(&mut self, ctx: &Context) {
        if self.encoder_caps.is_some() || self.encoder_caps_probing {
            return;
        }
        let Some(ff) = self.ffmpeg_paths.clone() else {
            return;
        };
        self.encoder_caps_probing = true;
        let (tx, rx) = mpsc::channel();
        self.encoder_caps_rx = Some(rx);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let found = media::compress::probe_encoders(&ff.ffmpeg).ok();
            let _ = tx.send(found);
            repaint.request_repaint();
        });
    }

    pub(super) fn cancel_compress_sample(&mut self) {
        if let Some((_, cancel)) = self.compress_sample_in_flight.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn is_compress_sampling(&self, idx: usize) -> bool {
        let Some((in_flight_key, _)) = &self.compress_sample_in_flight else {
            return false;
        };
        let Some(item) = self.compress_items.get(idx) else {
            return false;
        };
        let Some(probe) = &item.probe else {
            return false;
        };
        in_flight_key.0 == item.path
            && in_flight_key.1 == probe.size_bytes
            && in_flight_key.2 == self.compress_preset
            && in_flight_key.3 == self.compress_codec
            && in_flight_key.4 == self.compress_accel
    }

    pub(super) fn ensure_compress_sample(&mut self, idx: usize, ctx: &Context) {
        use media::compress::CompressPreset;
        if self.compress_running
            || self.compress_probing
            || self.compress_preset == CompressPreset::TargetSize
        {
            return;
        }
        let Some(caps) = self.encoder_caps.clone() else {
            return;
        };
        let Some(ff) = self.ffmpeg_paths.clone() else {
            return;
        };
        let Some(item) = self.compress_items.get(idx) else {
            return;
        };
        let (Some(probe), Some(plan)) = (item.probe.clone(), item.plan.clone()) else {
            return;
        };
        let source = item.path.clone();
        if plan.blocked {
            return;
        }
        let key: SampleEstimateKey = (
            source.clone(),
            probe.size_bytes,
            plan.preset,
            plan.codec,
            plan.accel,
        );
        if self.compress_sample_cache.contains_key(&key) {
            return;
        }
        if self
            .compress_sample_in_flight
            .as_ref()
            .is_some_and(|(k, _)| k == &key)
        {
            return;
        }
        self.cancel_compress_sample();
        let cancel = Arc::new(AtomicBool::new(false));
        self.compress_sample_in_flight = Some((key.clone(), Arc::clone(&cancel)));
        let (tx, rx) = mpsc::channel();
        self.compress_sample_rx = Some(rx);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let est = media::compress::estimate_compressed_size(
                &ff.ffmpeg, &source, &probe, &plan, &caps, &cancel,
            )
            .ok();
            let _ = tx.send((key, est));
            repaint.request_repaint();
        });
    }

    pub fn recompute_compress_plans(&mut self) {
        use media::compress::CompressPreset;
        let preset = self.compress_preset;
        let codec = self.compress_codec;
        let accel = self.compress_accel;
        let replace = self.compress_replace;
        let (target_bytes, parse_err) = if preset == CompressPreset::TargetSize {
            match media::compress::parse_target_size_bytes(&self.compress_target_text) {
                Ok(b) => (Some(b), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, None)
        };
        self.compress_parse_error = parse_err;
        let mut reserved_by_dir: HashMap<PathBuf, std::collections::HashSet<String>> =
            self.dir_entries_cache.clone();
        for item in &mut self.compress_items {
            if let Some(probe) = &item.probe {
                let parent = item
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let reserved = reserved_by_dir.entry(parent).or_default();
                let sampled = if preset == CompressPreset::TargetSize {
                    None
                } else {
                    self.compress_sample_cache
                        .get(&(item.path.clone(), probe.size_bytes, preset, codec, accel))
                        .copied()
                };
                let plan = media::compress::plan_compress_with_options(
                    probe,
                    preset,
                    target_bytes,
                    replace,
                    Some(reserved),
                    codec,
                    accel,
                    sampled,
                );
                if !plan.blocked {
                    reserved.insert(engine::key(&plan.output_path));
                }
                item.plan = Some(plan);
            }
        }
    }
}

fn collect_video_paths_and_dirs(
    inputs: Vec<PathBuf>,
    scan_subs: bool,
    cancel: &AtomicBool,
) -> CollectedPaths {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut parents = std::collections::HashSet::new();
    let inputs = engine::in_real_folders(inputs);
    for p in inputs.iter().map(|p| engine::real_folder(p)) {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return (Vec::new(), HashMap::new(), HashMap::new());
        }
        let Ok(meta) = std::fs::symlink_metadata(engine::extended_path(&p)) else {
            continue;
        };
        if engine::is_reparse_or_symlink(&p, &meta) {
            continue;
        }
        if meta.file_type().is_dir() {
            for entry in walkdir::WalkDir::new(&p)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return (Vec::new(), HashMap::new(), HashMap::new());
                }
                let ep = entry.path();
                if engine::is_internal_temp_or_stage_name(ep) {
                    continue;
                }
                if let Ok(em) = std::fs::symlink_metadata(engine::extended_path(ep))
                    && em.file_type().is_file()
                    && !engine::is_reparse_or_symlink(ep, &em)
                    && crate::containers::is_supported_video_path(ep)
                {
                    let k = engine::key(ep);
                    if seen.insert(k) {
                        if let Some(par) = ep.parent() {
                            parents.insert(par.to_path_buf());
                        }
                        out.push(ep.to_path_buf());
                    }
                }
            }
        } else if meta.file_type().is_file() && !engine::is_internal_temp_or_stage_name(&p) {
            let k = engine::key(&p);
            if seen.insert(k) {
                if let Some(par) = p.parent() {
                    parents.insert(par.to_path_buf());
                }
                out.push(p);
            }
        }
    }

    let mut dir_names = HashMap::with_capacity(parents.len());
    let mut dir_subs = HashMap::new();
    for dir in parents {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return (Vec::new(), HashMap::new(), HashMap::new());
        }
        crate::media::fs_safe::sweep_stale_temps_in_dir(&dir);
        let mut names = std::collections::HashSet::new();
        let mut subs = Vec::new();
        if let Ok(entries) = std::fs::read_dir(engine::extended_path(&dir)) {
            for entry in entries.filter_map(Result::ok) {
                let ep = entry.path();
                names.insert(engine::key(&ep));
                if scan_subs
                    && media::tracks::is_subtitle_file(&ep)
                    && let Ok(em) = std::fs::symlink_metadata(engine::extended_path(&ep))
                    && em.file_type().is_file()
                    && !engine::is_reparse_or_symlink(&ep, &em)
                {
                    subs.push(ep);
                }
            }
        }
        dir_names.insert(dir.clone(), names);
        if scan_subs {
            dir_subs.insert(dir, subs);
        }
    }
    (out, dir_names, dir_subs)
}

/// Keeps the same file open when another one is removed from the list, and moves to the
/// next one when the open file itself is removed.
pub(super) fn selected_after_removal(
    selected: Option<usize>,
    removed: usize,
    left: usize,
) -> Option<usize> {
    let last = left.checked_sub(1)?;
    selected.map(|s| if s > removed { s - 1 } else { s }.min(last))
}

/// Waits for the next thing that is wanted. Only the last one counts, so scrolling and dragging
/// never leave a queue behind.
fn next_wanted<T>(slot: &(std::sync::Mutex<Option<T>>, std::sync::Condvar)) -> Option<T> {
    let mut wanted = slot.0.lock().ok()?;
    loop {
        if let Some(wanted) = wanted.take() {
            return Some(wanted);
        }
        wanted = slot.1.wait(wanted).ok()?;
    }
}

fn run_parallel_pool<T: Send, F: Fn(T) + Sync>(items: Vec<T>, cancel: &AtomicBool, f: F) {
    if items.is_empty() {
        return;
    }
    let workers = std::thread::available_parallelism()
        .map_or(3, |n| n.get().clamp(2, 4))
        .min(items.len());
    let queue = std::sync::Mutex::new(VecDeque::from(items));
    std::thread::scope(|s| {
        for _ in 0..workers {
            let q = &queue;
            let f_ref = &f;
            s.spawn(move || {
                loop {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let next = {
                        let Ok(mut guard) = q.lock() else {
                            break;
                        };
                        guard.pop_front()
                    };
                    let Some(item) = next else {
                        break;
                    };
                    f_ref(item);
                }
            });
        }
    });
}

impl App {
    pub(crate) fn media_busy(&self) -> bool {
        self.media.is_busy()
    }

    pub(crate) fn cancel_media_job(&mut self) {
        self.media.stop_trim_playback();
        self.media.crop.cancel_job();
        self.media
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn load_files_for_rename(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.home_tool = HomeTool::Rename;
        if self.busy || self.preview.is_some() || paths.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        self.receiver = Some(rx);
        self.busy = true;
        self.clear_error();
        std::thread::spawn(move || {
            let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
            let first_dir = if files.is_empty() {
                paths.into_iter().find(|p| p.is_dir())
            } else {
                None
            };
            let _ = tx.send(Work::RenameDropped { files, first_dir });
            repaint.request_repaint();
        });
    }

    fn refuse_while_busy(&mut self, tool: HomeTool, ctx: &Context) {
        self.home_tool = tool;
        self.media.notice = Some(ToolNotice {
            tool,
            text: tr(ctx, "Wait for the current task to finish first.").to_owned(),
            until_idle: true,
        });
    }

    /// Videos opened from Explorer during a job are not lost, they only have to wait.
    pub(crate) fn say_files_wait(&mut self, ctx: &Context) {
        let tool = self.home_tool;
        if self.media.notice_for(tool).is_none() {
            self.media.notice = Some(ToolNotice {
                tool,
                text: tr(ctx, "The new videos open when this is done.").to_owned(),
                until_idle: true,
            });
        }
    }

    /// Opens a tool with the reason its files could not be loaded.
    pub(crate) fn show_tool_error(&mut self, tool: HomeTool, error: String) {
        self.home_tool = tool;
        self.media.notice = Some(ToolNotice {
            tool,
            text: error,
            until_idle: false,
        });
    }

    fn enqueue_path_load(&mut self, tool: HomeTool, paths: Vec<PathBuf>, ctx: &Context) {
        if paths.is_empty() {
            return;
        }
        self.media.ensure_ffmpeg_checked(&self.data);
        if self.media.ffmpeg_downloading {
            // They are loaded as soon as FFmpeg is there.
            self.home_tool = tool;
            match &mut self.media.pending_paths {
                Some((waiting, list)) if *waiting == tool => list.extend(paths),
                waiting => *waiting = Some((tool, paths)),
            }
            return;
        }
        if self.media.has_running_mutating_job() {
            self.refuse_while_busy(tool, ctx);
            return;
        }
        if self.media.is_checking() {
            let same_tool = match &self.media.pending_paths {
                Some((t, _)) => *t == tool,
                None => {
                    (self.media.remux_probing && tool == HomeTool::Remux)
                        || (self.media.compress_probing && tool == HomeTool::Compress)
                        || (self.media.trim_probing && tool == HomeTool::TrimJoin)
                        || (self.media.crop.checking() && tool == HomeTool::Crop)
                        || (self.media.tracks_probing && tool == HomeTool::Tracks)
                        || (self.media.recover_checking && tool == HomeTool::Recover)
                        || (self.media.loading_paths && self.home_tool == tool)
                }
            };
            if same_tool {
                if let Some((_, list)) = &mut self.media.pending_paths {
                    list.extend(paths);
                } else {
                    self.media.pending_paths = Some((tool, paths));
                }
            } else {
                self.refuse_while_busy(tool, ctx);
            }
            return;
        }
        self.home_tool = tool;
        self.media.loading_paths = true;
        let job = self.media.start_job(ctx);
        let scan_subs = tool == HomeTool::Tracks;
        std::thread::spawn(move || {
            let from_folder = paths.iter().any(|p| p.is_dir());
            let (collected, dir_names, dir_subs) =
                collect_video_paths_and_dirs(paths, scan_subs, &job.cancel);
            job.send(MediaEvent::PathsCollected {
                tool,
                paths: collected,
                dir_names,
                dir_subs,
                from_folder,
            });
        });
    }

    pub(crate) fn load_files_for_remux(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Remux, paths, ctx);
    }

    pub(crate) fn load_files_for_compress(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Compress, paths, ctx);
    }

    pub(crate) fn load_files_for_trim(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::TrimJoin, paths, ctx);
    }

    pub(crate) fn load_files_for_crop(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Crop, paths, ctx);
    }

    pub(crate) fn load_files_for_diagnose(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Diagnose, paths, ctx);
    }

    pub(crate) fn load_files_for_tracks(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Tracks, paths, ctx);
    }

    pub(crate) fn load_files_for_recover(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Recover, paths, ctx);
    }

    /// Notes that a tool has new files, which the two other tools will pick up when opened.
    fn mark_files_added(&mut self, tool: HomeTool) {
        let Some(slot) = shared_slot(tool) else {
            return;
        };
        let up_to_date = self.media.files_seen[slot] == self.media.files_added;
        self.media.files_added += 1;
        if up_to_date {
            self.media.files_seen[slot] = self.media.files_added;
        }
        self.media.forget_finished(tool);
    }

    /// Change Format, Diagnose and Audio & Subtitles show the same files, so nobody has to add
    /// them again. Called while nothing else is running.
    fn pick_up_shared_files(&mut self, ctx: &Context) {
        let tool = self.home_tool;
        let Some(slot) = shared_slot(tool).filter(|_| self.page == Page::Home) else {
            return;
        };
        if self.media.files_seen[slot] == self.media.files_added {
            return;
        }
        self.media.files_seen[slot] = self.media.files_added;
        let media = &self.media;
        let lists = [
            (HomeTool::Remux, places(&media.remux_items)),
            (HomeTool::Compress, places(&media.compress_items)),
            (HomeTool::Diagnose, places(&media.diagnose_items)),
            (HomeTool::Tracks, places(&media.tracks_items)),
        ];
        let own = lists.iter().filter(|(of, _)| *of == tool);
        let own: std::collections::HashSet<String> = own
            .flat_map(|(_, list)| list)
            .flat_map(|(path, now)| [engine::key(path), engine::key(now)])
            .collect();
        let missing: Vec<PathBuf> = lists
            .iter()
            .flat_map(|(_, list)| list)
            .map(|(_, now)| now)
            .filter(|now| !own.contains(&engine::key(now)))
            .map(|now| now.to_path_buf())
            .collect();
        if !missing.is_empty() {
            self.enqueue_path_load(tool, missing, ctx);
        }
    }

    /// A job replaced a file. The other tools must not keep what they read from the old one.
    fn file_replaced(&mut self, tool: HomeTool, old: &Path, new: &Path) {
        let old = engine::key(old);
        let queued = || "Queued".to_owned();
        let media = &mut self.media;
        media
            .compress_sample_cache
            .retain(|k, _| engine::key(&k.0) != old);
        if tool != HomeTool::Remux {
            for item in media
                .remux_items
                .iter_mut()
                .filter(|i| engine::key(&i.path) == old)
            {
                *item = RemuxItem::new(new.to_path_buf(), queued());
            }
        }
        if tool != HomeTool::Compress {
            for item in media
                .compress_items
                .iter_mut()
                .filter(|i| engine::key(&i.path) == old)
            {
                *item = CompressItem::new(new.to_path_buf(), queued());
            }
        }
        if tool != HomeTool::Diagnose {
            for item in media
                .diagnose_items
                .iter_mut()
                .filter(|i| engine::key(&i.path) == old)
            {
                *item = DiagnoseItem::new(new.to_path_buf(), queued());
            }
        }
        if tool != HomeTool::Tracks {
            for item in media
                .tracks_items
                .iter_mut()
                .filter(|i| engine::key(&i.path) == old)
            {
                // The subtitle files beside it still belong to it.
                let nearby = std::mem::take(&mut item.nearby_subs);
                *item = TracksItem::new(new.to_path_buf(), nearby, queued());
            }
        }
        if tool != HomeTool::Crop {
            for item in media
                .crop
                .items
                .iter_mut()
                .filter(|i| engine::key(&i.path) == old)
            {
                *item = super::crop_page::CropItem::new(new.to_path_buf());
            }
        }
        media.previews.remove(new);
        media.timelines.remove(new);
        media.zoom_tiles.clear();
        media.thumbs.remove(new);
        for other in [
            HomeTool::Remux,
            HomeTool::Compress,
            HomeTool::Diagnose,
            HomeTool::Tracks,
            HomeTool::Crop,
        ] {
            if other != tool && !media.waiting_tools.contains(&other) {
                media.waiting_tools.push(other);
            }
        }
    }

    /// Takes a file out of every list it is shown in.
    pub(super) fn remove_file(&mut self, tool: HomeTool, idx: usize) {
        fn drop_file<T: Listed>(
            items: &mut Vec<T>,
            selected: &mut Option<usize>,
            gone: &[String; 2],
        ) {
            while let Some(i) = items.iter().position(|i| {
                [i.path(), i.now()]
                    .iter()
                    .any(|p| gone.contains(&engine::key(p)))
            }) {
                items.remove(i);
                *selected = selected_after_removal(*selected, i, items.len());
            }
        }
        fn names<T: Listed>(items: &[T], idx: usize) -> Option<[String; 2]> {
            let item = items.get(idx)?;
            Some([engine::key(item.path()), engine::key(item.now())])
        }
        let media = &mut self.media;
        media.forget_finished(tool);
        let gone = match tool {
            HomeTool::Remux => names(&media.remux_items, idx),
            HomeTool::Compress => names(&media.compress_items, idx),
            HomeTool::Diagnose => names(&media.diagnose_items, idx),
            HomeTool::Tracks => names(&media.tracks_items, idx),
            HomeTool::TrimJoin => {
                if idx < media.trim_items.len() {
                    media.trim_items.remove(idx);
                    let left = media.trim_items.len();
                    media.trim_selected = selected_after_removal(media.trim_selected, idx, left);
                    media.sync_trim_inputs_for_selected();
                }
                None
            }
            HomeTool::Recover => {
                if idx < media.recover_items.len() {
                    media.recover_items.remove(idx);
                    let left = media.recover_items.len();
                    media.recover_selected =
                        selected_after_removal(media.recover_selected, idx, left);
                }
                None
            }
            HomeTool::Crop => {
                media.crop.remove(idx);
                None
            }
            HomeTool::Rename | HomeTool::Player => None,
        };
        let Some(gone) = gone else { return };
        drop_file(&mut media.remux_items, &mut media.remux_selected, &gone);
        drop_file(
            &mut media.compress_items,
            &mut media.compress_selected,
            &gone,
        );
        let selected = &mut media.diagnose_selected;
        drop_file(&mut media.diagnose_items, selected, &gone);
        drop_file(&mut media.tracks_items, &mut media.tracks_selected, &gone);
    }

    pub(super) fn clear_files(&mut self, tool: HomeTool) {
        let media = &mut self.media;
        media.finished = None;
        if tool == HomeTool::Recover {
            media.recover_items.clear();
            media.recover_selected = None;
        } else if tool == HomeTool::Crop {
            media.crop.clear();
        } else if tool == HomeTool::TrimJoin {
            media.trim_items.clear();
            media.trim_selected = None;
            media.trim_start_text.clear();
            media.trim_end_text.clear();
            media.trim_time_error = None;
            media.join_output = None;
            media.join_duration_secs = None;
            media.join_error = None;
            media.join_progress = None;
            media.timelines.clear();
            media.timeline_order.clear();
            media.zoom_tiles.clear();
            media.trim_view = Default::default();
            media.stop_trim_playback();
            media.trim_player_tex = None;
            media.trim_player_error = None;
            media.scrub_frame = None;
            media.scrub_pending = None;
            media.trim_playhead_secs = 0.0;
            media.prune_dir_entries_cache();
        } else {
            media.remux_items.clear();
            media.remux_selected = None;
            media.compress_items.clear();
            media.compress_selected = None;
            media.cancel_compress_sample();
            media.compress_sample_cache.clear();
            media.diagnose_items.clear();
            media.diagnose_selected = None;
            media.diagnose_batch_tab = false;
            media.tracks_items.clear();
            media.tracks_selected = None;
            media.tracks_batch_tab = false;
            media.files_seen = [media.files_added; 4];
            media.prune_dir_entries_cache();
        }
        media.clear_thumb_queue();
    }

    fn finish_collect_remux(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        add_new(&mut self.media.remux_items, collected, |p| {
            RemuxItem::new(p, "Queued".into())
        });
        if self.media.remux_selected.is_none() && !self.media.remux_items.is_empty() {
            self.media.remux_selected = Some(0);
        }
        self.mark_files_added(HomeTool::Remux);
        self.check_waiting_remux(ctx);
    }

    /// Reads every file in the list that has not been read yet, including files added before
    /// FFmpeg was installed and files whose first check was canceled.
    fn check_waiting_remux(&mut self, ctx: &Context) {
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let work = unread(&mut self.media.remux_items);
        if !work.is_empty() {
            self.media.remux_probing = true;
            let finished = MediaEvent::RemuxBatchFinished;
            let job = self.media.start_job(ctx);
            job.probe_all(ff_paths, work, MediaEvent::RemuxProbed, finished);
        }
    }

    fn finish_collect_diagnose(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        add_new(&mut self.media.diagnose_items, collected, |p| {
            DiagnoseItem::new(p, "Queued".into())
        });
        if self.media.diagnose_selected.is_none() && !self.media.diagnose_items.is_empty() {
            self.media.diagnose_selected = Some(0);
        }
        self.mark_files_added(HomeTool::Diagnose);
        self.check_waiting_diagnose(ctx);
    }

    /// Same as [`Self::check_waiting_remux`], for the quick check.
    fn check_waiting_diagnose(&mut self, ctx: &Context) {
        let added: Vec<(usize, PathBuf)> = self
            .media
            .diagnose_items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.report.is_none() && i.error.is_none())
            .map(|(idx, i)| (idx, i.path.clone()))
            .collect();
        if added.is_empty() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let job = self.media.start_job(ctx);
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = added.first().map(|(i, _)| *i);
        for (idx, _) in &added {
            self.media.diagnose_items[*idx].scanning = true;
            self.media.diagnose_items[*idx].status = "Queued".into();
        }
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            run_parallel_pool(added, &job.cancel, |(idx, p)| {
                let mut progress_cb = |pr: media::JobProgress| {
                    job.send(MediaEvent::DiagnoseProgress(
                        idx,
                        pr.fraction,
                        pr.secs_left,
                        pr.status,
                    ));
                };
                let res = backend.scan(&p, ScanMode::Quick, &job.cancel, &mut progress_cb);
                job.send(MediaEvent::DiagnoseScanned(idx, ScanMode::Quick, res));
            });
            job.send(MediaEvent::DiagnoseBatchFinished);
        });
    }

    fn finish_collect_tracks(
        &mut self,
        collected: Vec<PathBuf>,
        dir_subs: &HashMap<PathBuf, Vec<PathBuf>>,
        ctx: &Context,
    ) {
        add_new(&mut self.media.tracks_items, collected, |p| {
            let nearby = p.parent().and_then(|folder| dir_subs.get(folder));
            let nearby = nearby.map(|l| media::tracks::find_matching_external_subs_in_list(&p, l));
            TracksItem::new(p, nearby.unwrap_or_default(), "Queued".into())
        });
        if self.media.tracks_selected.is_none() && !self.media.tracks_items.is_empty() {
            self.media.tracks_selected = Some(0);
        }
        self.mark_files_added(HomeTool::Tracks);
        self.check_waiting_tracks(ctx);
    }

    fn check_waiting_tracks(&mut self, ctx: &Context) {
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let work = unread(&mut self.media.tracks_items);
        if !work.is_empty() {
            self.media.tracks_probing = true;
            let finished = MediaEvent::TracksBatchFinished;
            let job = self.media.start_job(ctx);
            job.probe_all(ff_paths, work, MediaEvent::TracksProbed, finished);
        }
    }

    /// FFmpeg comes with Ars. If it is missing anyway, Ars gets it by itself instead of asking.
    fn fetch_missing_ffmpeg(&mut self, ctx: &Context) {
        let wanted = self.page == Page::Home && self.home_tool != HomeTool::Rename;
        let media = &self.media;
        if wanted
            && self.smoke.is_none()
            && media.ffmpeg_checked
            && media.ffmpeg_paths.is_none()
            && media.ffmpeg_error.is_none()
        {
            self.start_ffmpeg_download(ctx);
        }
    }

    pub(super) fn start_ffmpeg_download(&mut self, ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let job = self.media.start_job(ctx);
        self.media.ffmpeg_downloading = true;
        self.media.ffmpeg_error = None;
        self.media.ffmpeg_status = "Starting download…".into();
        let data = self.data.clone();
        std::thread::spawn(move || {
            let mut status_cb = |msg: &str| {
                job.send(MediaEvent::FfmpegDownloadStatus(msg.to_owned()));
            };
            let res = install::download_ffmpeg(&data, &job.cancel, &mut status_cb);
            job.send(MediaEvent::FfmpegDownloaded(res));
        });
    }

    pub(super) fn start_remux_jobs(&mut self, wanted: &[usize], ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        self.media.recompute_remux_plans();
        let jobs: Vec<(usize, media::RemuxRequest)> = self
            .media
            .remux_items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if !wanted.contains(&idx) || !self.media.remux_runnable(item) {
                    return None;
                }
                let plan = item.plan.clone()?;
                Some((
                    idx,
                    media::RemuxRequest {
                        source: item.path.clone(),
                        plan,
                        replace_original: self.media.remux_replace,
                        expected_duration_secs: item.probe.as_ref().and_then(|p| p.duration_secs),
                    },
                ))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let job = self.media.start_job(ctx);
        self.media.remux_running = true;
        self.media.remux_active_idx = jobs.first().map(|(i, _)| *i);
        self.begin_meter(HomeTool::Remux, jobs.iter().map(|(i, _)| *i).collect());
        for (idx, _) in &jobs {
            let item = &mut self.media.remux_items[*idx];
            if item.failed {
                item.failed = false;
                item.status = "Ready".into();
            }
        }
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, req) in jobs {
                if job.is_canceled() {
                    break;
                }
                let mut cb = |pr: media::JobProgress| {
                    job.send(MediaEvent::RemuxProgress(
                        idx,
                        pr.fraction,
                        pr.secs_left,
                        pr.status,
                    ));
                };
                let res = backend.remux(&req, &job.cancel, &mut cb);
                job.send(MediaEvent::RemuxDone(idx, res));
            }
            job.send(MediaEvent::RemuxBatchFinished);
        });
    }

    fn finish_collect_compress(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        add_new(&mut self.media.compress_items, collected, |p| {
            CompressItem::new(p, "Queued".into())
        });
        if self.media.compress_selected.is_none() && !self.media.compress_items.is_empty() {
            self.media.compress_selected = Some(0);
        }
        self.mark_files_added(HomeTool::Compress);
        self.check_waiting_compress(ctx);
    }

    fn check_waiting_compress(&mut self, ctx: &Context) {
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let work = unread(&mut self.media.compress_items);
        if !work.is_empty() {
            self.media.compress_probing = true;
            let finished = MediaEvent::CompressBatchFinished;
            let job = self.media.start_job(ctx);
            job.probe_all(ff_paths, work, MediaEvent::CompressProbed, finished);
        }
    }

    pub(super) fn start_compress_jobs(&mut self, wanted: &[usize], ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        self.media.recompute_compress_plans();
        if self.media.compress_parse_error.is_some() {
            return;
        }
        let cached_caps = self.media.encoder_caps.clone();
        let jobs: Vec<(usize, media::compress::CompressRequest)> = self
            .media
            .compress_items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if !wanted.contains(&idx) || !MediaState::compress_runnable(item) {
                    return None;
                }
                let plan = item.plan.clone()?;
                Some((
                    idx,
                    media::compress::CompressRequest {
                        source: item.path.clone(),
                        plan,
                        caps: cached_caps.clone().unwrap_or_default(),
                        replace_original: self.media.compress_replace,
                        expected_duration_secs: item.probe.as_ref().and_then(|p| p.duration_secs),
                    },
                ))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        self.media.cancel_compress_sample();
        let job = self.media.start_job(ctx);
        self.media.compress_running = true;
        self.media.compress_active_idx = jobs.first().map(|(i, _)| *i);
        self.begin_meter(HomeTool::Compress, jobs.iter().map(|(i, _)| *i).collect());
        for (idx, _) in &jobs {
            let item = &mut self.media.compress_items[*idx];
            item.output_size_bytes = None;
            if item.failed {
                item.failed = false;
                item.status = "Ready".into();
            }
        }
        std::thread::spawn(move || {
            let caps = match job.encoders(cached_caps, &ff_paths.ffmpeg) {
                Ok(caps) => caps,
                Err(e) => {
                    for (idx, _) in &jobs {
                        job.send(MediaEvent::CompressDone(
                            *idx,
                            Err(MediaError::Failed(e.clone())),
                        ));
                    }
                    job.send(MediaEvent::CompressBatchFinished);
                    return;
                }
            };
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, mut req) in jobs {
                if job.is_canceled() {
                    break;
                }
                req.caps = caps.clone();
                let mut cb = |pr: media::JobProgress| {
                    job.send(MediaEvent::CompressProgress(
                        idx,
                        pr.fraction,
                        pr.secs_left,
                        pr.status,
                    ));
                };
                let res = backend.compress(&req, &job.cancel, &mut cb);
                job.send(MediaEvent::CompressDone(idx, res));
            }
            job.send(MediaEvent::CompressBatchFinished);
        });
    }

    fn finish_collect_trim(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        let first_new = self.media.trim_items.len();
        add_new(&mut self.media.trim_items, collected, |p| {
            TrimItem::new(p, "Queued".into())
        });
        if self.media.trim_selected.is_none() && self.media.trim_items.len() > first_new {
            self.media.trim_selected = Some(first_new);
        }
        self.media.join_output = None;
        self.media.join_error = None;
        self.media.forget_finished(HomeTool::TrimJoin);
        self.check_waiting_trim(ctx);
    }

    fn check_waiting_trim(&mut self, ctx: &Context) {
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let work = unread(&mut self.media.trim_items);
        if !work.is_empty() {
            self.media.trim_probing = true;
            let finished = MediaEvent::TrimBatchFinished;
            let job = self.media.start_job(ctx);
            job.probe_all(ff_paths, work, MediaEvent::TrimProbed, finished);
        }
    }

    pub(super) fn start_trim_job(&mut self, idx: usize, ctx: &Context) {
        if self.media.is_busy() || !self.media.trim_item_ready(idx) {
            return;
        }
        self.media.stop_trim_playback();
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let item = &self.media.trim_items[idx];
        let Some(probe) = item.probe.as_ref() else {
            return;
        };
        let Some(dur) = probe.duration_secs.filter(|d| d.is_finite() && *d > 0.2) else {
            return;
        };
        let ext = media::trim::trim_output_ext(&item.path);
        let replace = self.media.trim_replace;
        let out_path = media::trim::unique_output_path(&item.path, "trimmed", ext, replace);
        let has_audio = probe
            .streams
            .iter()
            .any(|s| s.kind == media::StreamKind::Audio);
        let cached_caps = self.media.encoder_caps.clone();
        let req = media::trim::TrimRequest {
            source: item.path.clone(),
            output_path: out_path,
            output_ext: ext,
            start_secs: item.start_secs,
            end_secs: item.end_secs,
            total_duration_secs: dur,
            has_audio,
            mode: self.media.trim_mode,
            accuracy: self.media.trim_accuracy,
            caps: cached_caps.clone().unwrap_or_default(),
            replace_original: replace,
        };
        let job = self.media.start_job(ctx);
        self.media.trim_running = true;
        self.media.trim_active_idx = Some(idx);
        self.begin_meter(HomeTool::TrimJoin, vec![idx]);
        let item = &mut self.media.trim_items[idx];
        item.failed = false;
        item.done = false;
        item.status = "Trimming…".into();
        std::thread::spawn(move || {
            let mut req = req;
            if req.accuracy == media::trim::CutAccuracy::Exact {
                let caps = match job.encoders(cached_caps, &ff_paths.ffmpeg) {
                    Ok(caps) => caps,
                    Err(e) => {
                        job.send(MediaEvent::TrimDone(idx, Err(MediaError::Failed(e))));
                        job.send(MediaEvent::TrimBatchFinished);
                        return;
                    }
                };
                req.caps = caps;
            }
            let backend = FfmpegBackend::new(ff_paths);
            let mut cb = |pr: media::JobProgress| {
                job.send(MediaEvent::TrimProgress(
                    idx,
                    pr.fraction,
                    pr.secs_left,
                    pr.status,
                ));
            };
            let res = backend.trim(&req, &job.cancel, &mut cb);
            job.send(MediaEvent::TrimDone(idx, res));
            job.send(MediaEvent::TrimBatchFinished);
        });
    }

    pub(super) fn start_join_job(&mut self, indices: &[usize], ctx: &Context) {
        if self.media.is_busy() || indices.len() < 2 {
            return;
        }
        self.media.stop_trim_playback();
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let sources: Vec<(PathBuf, MediaProbe)> = indices
            .iter()
            .filter_map(|&i| {
                let it = self.media.trim_items.get(i)?;
                Some((it.path.clone(), it.probe.clone()?))
            })
            .collect();
        if sources.len() < 2 {
            return;
        }
        let probe_refs: Vec<&MediaProbe> = sources.iter().map(|(_, p)| p).collect();
        let compat = media::trim::check_join_compat(&probe_refs);
        let accuracy = if compat.lossless_ok {
            self.media.join_accuracy
        } else {
            media::trim::CutAccuracy::Exact
        };
        let first_path = sources[0].0.clone();
        let ext = media::trim::trim_output_ext(&first_path);
        let output_path = media::trim::unique_output_path(&first_path, "joined", ext, false);
        let cached_caps = self.media.encoder_caps.clone();
        let req = media::trim::JoinRequest {
            sources,
            output_path,
            output_ext: ext,
            accuracy,
            caps: cached_caps.clone().unwrap_or_default(),
        };
        let job = self.media.start_job(ctx);
        self.media.trim_running = true;
        self.media.trim_active_idx = None;
        self.media.meter = None;
        self.media.finished = None;
        self.media.join_progress = Some(0.0);
        self.media.join_error = None;
        self.media.join_output = None;
        self.media.join_note = None;
        std::thread::spawn(move || {
            let mut req = req;
            if req.accuracy == media::trim::CutAccuracy::Exact {
                let caps = match job.encoders(cached_caps, &ff_paths.ffmpeg) {
                    Ok(caps) => caps,
                    Err(e) => {
                        job.send(MediaEvent::JoinDone(Err(MediaError::Failed(e))));
                        job.send(MediaEvent::TrimBatchFinished);
                        return;
                    }
                };
                req.caps = caps;
            }
            let backend = FfmpegBackend::new(ff_paths);
            let mut cb = |pr: media::JobProgress| {
                job.send(MediaEvent::JoinProgress(
                    pr.fraction,
                    pr.secs_left,
                    pr.status,
                ));
            };
            let res = backend.join(&req, &job.cancel, &mut cb);
            job.send(MediaEvent::JoinDone(res));
            job.send(MediaEvent::TrimBatchFinished);
        });
    }

    /// Starts following a job over these files of a tool.
    fn begin_meter(&mut self, tool: HomeTool, files: Vec<usize>) {
        let size = |idx: usize| {
            let media = &self.media;
            let (path, probe) = match tool {
                HomeTool::Remux => {
                    let item = &media.remux_items[idx];
                    (&item.path, item.probe.as_ref())
                }
                HomeTool::Compress => {
                    let item = &media.compress_items[idx];
                    (&item.path, item.probe.as_ref())
                }
                HomeTool::TrimJoin => {
                    let item = &media.trim_items[idx];
                    (&item.path, item.probe.as_ref())
                }
                HomeTool::Diagnose => {
                    let item = &media.diagnose_items[idx];
                    (&item.path, item.report.as_ref().map(|r| &r.probe))
                }
                HomeTool::Tracks => {
                    let item = &media.tracks_items[idx];
                    (&item.path, item.probe.as_ref())
                }
                _ => {
                    let item = &media.recover_items[idx];
                    let size = item.assessment.as_ref().map_or(0, |a| a.size_bytes);
                    return (idx, size);
                }
            };
            let read = || std::fs::metadata(engine::extended_path(path)).map_or(0, |m| m.len());
            (idx, probe.map_or_else(read, |p| p.size_bytes))
        };
        let files = files.into_iter().map(size).collect();
        self.media.finished = None;
        self.media.meter = Some(JobMeter::new(files));
    }

    /// Keeps what a job did for the bar, unless it was canceled.
    fn end_meter(&mut self, tool: HomeTool) {
        let Some(meter) = self.media.meter.take() else {
            return;
        };
        if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let media = &self.media;
        // For each file: whether it worked, where the new file is, and whether the original went
        // to the Recycle Bin.
        let result = |idx: usize| match tool {
            HomeTool::Remux => {
                let item = media.remux_items.get(idx)?;
                let trashed = item.original_trashed;
                Some((item.done, item.output_path.clone(), trashed))
            }
            HomeTool::Compress => {
                let item = media.compress_items.get(idx)?;
                let trashed = item.original_trashed;
                Some((item.done, item.output_path.clone(), trashed))
            }
            HomeTool::TrimJoin => {
                let item = media.trim_items.get(idx)?;
                let trashed = item.original_trashed;
                Some((item.done, item.output_path.clone(), trashed))
            }
            HomeTool::Diagnose => {
                let item = media.diagnose_items.get(idx)?;
                let output = item.fixed_output.clone();
                Some((output.is_some(), output, item.original_trashed))
            }
            HomeTool::Tracks => {
                let item = media.tracks_items.get(idx)?;
                let trashed = item.original_trashed;
                Some((item.done, item.output_path.clone(), trashed))
            }
            _ => {
                let outcome = media.recover_items.get(idx)?.outcome.as_ref();
                let output = outcome.map(|o| o.output_path.clone());
                Some((output.is_some(), output, false))
            }
        };
        let results: Vec<_> = meter.files.iter().filter_map(|(i, _)| result(*i)).collect();
        let worked = results.iter().filter(|(ok, ..)| *ok).count();
        self.media.finished = Some(Finished {
            tool,
            worked,
            failed: results.len() - worked,
            replaced: results.iter().all(|(ok, _, trashed)| !ok || *trashed),
            folder: results.into_iter().find_map(|(_, output, _)| output),
        });
    }

    pub(super) fn start_deep_scan(&mut self, idx: usize, ctx: &Context) {
        if self.media.is_busy() || idx >= self.media.diagnose_items.len() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let path = self.media.diagnose_items[idx].path.clone();
        self.media.diagnose_items[idx].deep_scanning = true;
        self.media.diagnose_items[idx].progress = Some(0.0);
        self.media.diagnose_items[idx].error = None;
        self.media.diagnose_items[idx].status = "Deep scanning…".into();
        let job = self.media.start_job(ctx);
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = Some(idx);
        self.begin_meter(HomeTool::Diagnose, vec![idx]);
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let mut cb = |pr: media::JobProgress| {
                job.send(MediaEvent::DiagnoseProgress(
                    idx,
                    pr.fraction,
                    pr.secs_left,
                    pr.status,
                ));
            };
            let res = backend.scan(&path, ScanMode::Deep, &job.cancel, &mut cb);
            job.send(MediaEvent::DiagnoseScanned(idx, ScanMode::Deep, res));
            job.send(MediaEvent::DiagnoseBatchFinished);
        });
    }

    pub(super) fn start_fix_items(&mut self, indices: Vec<usize>, ctx: &Context) {
        if self.media.is_busy() || indices.is_empty() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let jobs: Vec<(usize, media::FixRequest)> = indices
            .into_iter()
            .filter_map(|idx| {
                let item = self.media.diagnose_items.get(idx)?;
                Some((
                    idx,
                    media::FixRequest {
                        source: item.path.clone(),
                        replace_original: self.media.diagnose_replace,
                        expected_duration_secs: item
                            .report
                            .as_ref()
                            .and_then(|r| r.probe.duration_secs),
                    },
                ))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (idx, _) in &jobs {
            let item = &mut self.media.diagnose_items[*idx];
            item.fixing = true;
            item.error = None;
            item.status = "Queued".into();
        }
        let job = self.media.start_job(ctx);
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = Some(jobs[0].0);
        self.begin_meter(HomeTool::Diagnose, jobs.iter().map(|(i, _)| *i).collect());
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, req) in jobs {
                if job.is_canceled() {
                    break;
                }
                let mut cb = |pr: media::JobProgress| {
                    job.send(MediaEvent::DiagnoseProgress(
                        idx,
                        pr.fraction,
                        pr.secs_left,
                        pr.status,
                    ));
                };
                let res = backend.fix(&req, &job.cancel, &mut cb);
                job.send(MediaEvent::DiagnoseFixed(idx, res));
            }
            job.send(MediaEvent::DiagnoseBatchFinished);
        });
    }

    fn finish_collect_recover(
        &mut self,
        collected: Vec<PathBuf>,
        from_folder: bool,
        ctx: &Context,
    ) {
        let items = &mut self.media.recover_items;
        let mut existing: std::collections::HashSet<String> =
            items.iter().map(|i| engine::key(&i.path)).collect();
        let first_new = items.len();
        for p in collected {
            // A folder can hold what an earlier recovery saved.
            let own_work = p
                .file_stem()
                .is_some_and(|s| s.to_string_lossy().contains(" (recovered)"));
            if !(from_folder && own_work) && existing.insert(engine::key(&p)) {
                items.push(RecoverItem {
                    ticked: !from_folder,
                    ..RecoverItem::new(p)
                });
            }
        }
        if items.len() > first_new {
            self.media.recover_selected = Some(first_new);
            self.media.forget_finished(HomeTool::Recover);
        }
        self.check_waiting_recover(ctx);
    }

    /// Finds out what each new file needs, and looks in its folder for a good video to use.
    fn check_waiting_recover(&mut self, ctx: &Context) {
        let work: Vec<(usize, PathBuf)> = self
            .media
            .recover_items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.assessment.is_none() && i.outcome.is_none())
            .map(|(idx, i)| (idx, i.path.clone()))
            .collect();
        self.check_recover_files(work, None, ctx);
    }

    /// Uses a video that was picked by hand for every file that still needs one.
    pub(super) fn offer_reference(&mut self, picked: PathBuf, ctx: &Context) {
        let work = self
            .media
            .recover_items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.needs_video())
            .map(|(idx, i)| (idx, i.path.clone()))
            .collect();
        self.check_recover_files(work, Some(picked), ctx);
    }

    fn check_recover_files(
        &mut self,
        work: Vec<(usize, PathBuf)>,
        picked: Option<PathBuf>,
        ctx: &Context,
    ) {
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        if work.is_empty() || self.media.is_busy() {
            return;
        }
        let mut known: Vec<PathBuf> = Vec::new();
        for item in &self.media.recover_items {
            if let Some(good) = item.reference.as_ref().filter(|g| !known.contains(g)) {
                known.push(good.clone());
            }
        }
        for (idx, _) in &work {
            self.media.recover_items[*idx].assessment = None;
            self.media.recover_items[*idx].canceled = false;
        }
        let job = self.media.start_job(ctx);
        self.media.recover_checking = true;
        std::thread::spawn(move || {
            for (idx, path) in work {
                if job.is_canceled() {
                    break;
                }
                let assessment = media::recover::inspect_broken(&path);
                let mut reference = None;
                if assessment.mode != RecoveryMode::DirectSalvage {
                    reference = match &picked {
                        Some(good) => {
                            media::recover::reference_fit(good, &path, &ff_paths, &job.cancel)
                                .map(|_| good.clone())
                        }
                        None => {
                            media::recover::find_reference(&path, &known, &ff_paths, &job.cancel)
                        }
                    };
                    if let Some(good) = reference.as_ref().filter(|g| !known.contains(g)) {
                        known.insert(0, good.clone());
                    }
                }
                if job.is_canceled() {
                    break;
                }
                job.send(MediaEvent::RecoverChecked {
                    idx,
                    mismatch: picked.is_some() && reference.is_none(),
                    assessment,
                    reference,
                });
            }
            job.send(MediaEvent::RecoverBatchFinished);
        });
    }

    pub(super) fn start_recover_jobs(&mut self, wanted: &[usize], ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let ff_paths = self.media.ffmpeg_paths.clone();
        let jobs: Vec<(usize, PathBuf, Option<PathBuf>)> = self
            .media
            .recover_items
            .iter()
            .enumerate()
            .filter(|(idx, item)| wanted.contains(idx) && item.ready())
            .map(|(idx, item)| (idx, item.path.clone(), item.reference.clone()))
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (idx, ..) in &jobs {
            let item = &mut self.media.recover_items[*idx];
            item.running = true;
            item.canceled = false;
            item.error = None;
        }
        let job = self.media.start_job(ctx);
        self.media.recover_running = true;
        self.begin_meter(HomeTool::Recover, jobs.iter().map(|(i, ..)| *i).collect());
        std::thread::spawn(move || {
            for (idx, broken, reference) in jobs {
                if job.is_canceled() {
                    break;
                }
                let mut progress = |fraction: Option<f32>| {
                    job.send(MediaEvent::RecoverProgress(idx, fraction));
                };
                let res = media::recover::recover_video(
                    reference.as_deref(),
                    &broken,
                    ff_paths.as_ref(),
                    &job.cancel,
                    &mut progress,
                );
                job.send(MediaEvent::RecoverDone(idx, res));
            }
            job.send(MediaEvent::RecoverBatchFinished);
        });
    }

    pub(super) fn apply_tracks_batch_rules(&mut self) {
        let media = &mut self.media;
        for item in &mut media.tracks_items {
            let rules = item.ticked.then_some(&media.tracks_batch);
            item.apply_rules(rules);
        }
    }

    pub(super) fn start_tracks_jobs(&mut self, wanted: &[usize], ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let replace = self.media.tracks_replace;
        let jobs: Vec<(usize, media::tracks::TrackEditPlan)> = self
            .media
            .tracks_items
            .iter()
            .enumerate()
            .filter(|(idx, item)| wanted.contains(idx) && MediaState::tracks_editable(item))
            .filter_map(|(idx, item)| {
                let probe = item.probe.as_ref()?;
                Some((
                    idx,
                    media::tracks::TrackEditPlan {
                        source: item.path.clone(),
                        audio: item.audio.clone(),
                        subtitles: item.subtitles.clone(),
                        external_subs: item.external_subs.clone(),
                        strip_subtitle_styling: item.strip_subtitle_styling,
                        subtitle_shift_ms: item.subtitle_shift_ms,
                        remove_tags: item.remove_tags,
                        remove_chapters: item.remove_chapters,
                        replace_original: replace,
                        expected_duration_secs: probe.duration_secs,
                    },
                ))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (idx, _) in &jobs {
            if let Some(it) = self.media.tracks_items.get_mut(*idx) {
                it.done = false;
                it.failed = false;
                it.progress = None;
                it.secs_left = None;
                it.status = "Queued".into();
            }
        }
        let job = self.media.start_job(ctx);
        self.media.tracks_running = true;
        self.media.tracks_active_idx = None;
        self.begin_meter(HomeTool::Tracks, jobs.iter().map(|(i, _)| *i).collect());
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, plan) in jobs {
                if job.is_canceled() {
                    job.send(MediaEvent::TracksDone(idx, Err(MediaError::Canceled)));
                    break;
                }
                let mut cb = |pr: media::JobProgress| {
                    job.send(MediaEvent::TracksProgress(
                        idx,
                        pr.fraction,
                        pr.secs_left,
                        pr.status,
                    ));
                };
                let res = media::tracks::apply_tracks(&backend, &plan, &job.cancel, &mut cb);
                job.send(MediaEvent::TracksDone(idx, res));
            }
            job.send(MediaEvent::TracksBatchFinished);
        });
    }

    pub(super) fn start_extract_subs(&mut self, idx: usize, ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let Some(item) = self.media.tracks_items.get_mut(idx) else {
            return;
        };
        let source = item.path.clone();
        let subs = item.subtitles.clone();
        let strip_styling = item.strip_subtitle_styling;
        let shift_ms = item.subtitle_shift_ms;
        item.extract_status = Some("Extracting…".into());
        item.extract_failed = false;

        let job = self.media.start_job(ctx);
        self.media.tracks_running = true;
        self.media.tracks_active_idx = Some(idx);
        self.media.finished = None;
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let mut cb = |pr: media::JobProgress| {
                job.send(MediaEvent::TracksProgress(
                    idx,
                    pr.fraction,
                    pr.secs_left,
                    pr.status,
                ));
            };
            let res = media::tracks::extract_subtitles(
                &backend,
                &source,
                &subs,
                strip_styling,
                shift_ms,
                &job.cancel,
                &mut cb,
            );
            job.send(MediaEvent::TracksExtracted(idx, res));
            job.send(MediaEvent::TracksBatchFinished);
        });
    }

    pub(crate) fn poll_media(&mut self, ctx: &Context) {
        self.media.ensure_ffmpeg_checked(&self.data);
        for (old, new) in self.media.crop.poll() {
            self.file_replaced(HomeTool::Crop, &old, &new);
        }
        if let Some(rx) = &self.media.encoder_caps_rx {
            match rx.try_recv() {
                Ok(found) => {
                    self.media.encoder_caps_probing = false;
                    self.media.encoder_caps_rx = None;
                    if let Some(caps) = found {
                        self.media.encoder_caps = Some(caps);
                        self.media.recompute_compress_plans();
                    }
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.media.encoder_caps_probing = false;
                    self.media.encoder_caps_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.media.compress_sample_rx {
            match rx.try_recv() {
                Ok((key, opt_bytes)) => {
                    if self
                        .media
                        .compress_sample_in_flight
                        .as_ref()
                        .is_some_and(|(k, _)| k == &key)
                    {
                        self.media.compress_sample_in_flight = None;
                    }
                    self.media.compress_sample_rx = None;
                    if let Some(bytes) = opt_bytes {
                        const COMPRESS_SAMPLE_CACHE_CAP: usize = 64;
                        if self.media.compress_sample_cache.len() >= COMPRESS_SAMPLE_CACHE_CAP {
                            let keep: std::collections::HashSet<_> = self
                                .media
                                .compress_items
                                .iter()
                                .filter_map(|item| {
                                    item.probe.as_ref().map(|probe| {
                                        (
                                            item.path.clone(),
                                            probe.size_bytes,
                                            self.media.compress_preset,
                                            self.media.compress_codec,
                                            self.media.compress_accel,
                                        )
                                    })
                                })
                                .collect();
                            self.media
                                .compress_sample_cache
                                .retain(|k, _| keep.contains(k));
                            if self.media.compress_sample_cache.len() >= COMPRESS_SAMPLE_CACHE_CAP
                                && let Some(evict) =
                                    self.media.compress_sample_cache.keys().next().cloned()
                            {
                                self.media.compress_sample_cache.remove(&evict);
                            }
                        }
                        self.media.compress_sample_cache.insert(key, bytes);
                        self.media.recompute_compress_plans();
                    }
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.media.compress_sample_in_flight = None;
                    self.media.compress_sample_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.media.thumb_rx.is_some() {
            let mut loaded = Vec::new();
            let mut thumb_dead = false;
            if let Some(rx) = &self.media.thumb_rx {
                for _ in 0..16 {
                    match rx.try_recv() {
                        Ok(pair) => loaded.push(pair),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            thumb_dead = true;
                            break;
                        }
                    }
                }
            }
            if !loaded.is_empty() {
                for (path, opt_img) in loaded {
                    if !self.media.thumbs.contains_key(&path) {
                        continue;
                    }
                    let state = if let Some(img) = opt_img {
                        let ci = egui::ColorImage::from_rgba_unmultiplied(
                            [img.width as usize, img.height as usize],
                            &img.rgba,
                        );
                        let handle = ctx.load_texture(
                            format!("thumb:{}", path.display()),
                            ci,
                            egui::TextureOptions::LINEAR,
                        );
                        ThumbState::Ready(handle)
                    } else {
                        ThumbState::Failed
                    };
                    self.media.insert_thumb(path, state);
                }
                ctx.request_repaint();
            }
            if thumb_dead {
                self.media.thumb_rx = None;
                self.media.thumb_queue = None;
            }
        }
        if self.media.preview_rx.is_some() {
            let mut loaded_prev = Vec::new();
            let mut prev_dead = false;
            if let Some(rx) = &self.media.preview_rx {
                for _ in 0..8 {
                    match rx.try_recv() {
                        Ok(item) => loaded_prev.push(item),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            prev_dead = true;
                            break;
                        }
                    }
                }
            }
            if !loaded_prev.is_empty() {
                for (path, imgs, best_idx) in loaded_prev {
                    if !self.media.previews.contains_key(&path) {
                        continue;
                    }
                    let mut handles = Vec::with_capacity(imgs.len());
                    for (fi, img) in imgs.into_iter().enumerate() {
                        let ci = egui::ColorImage::from_rgba_unmultiplied(
                            [img.width as usize, img.height as usize],
                            &img.rgba,
                        );
                        handles.push(ctx.load_texture(
                            format!("prev:{}:{fi}", path.display()),
                            ci,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                    if let Some(best_handle) = handles.get(best_idx) {
                        self.media
                            .insert_thumb(path.clone(), ThumbState::Ready(best_handle.clone()));
                    }
                    let active = if handles.is_empty() {
                        0
                    } else {
                        best_idx.min(handles.len() - 1)
                    };
                    self.media.previews.insert(
                        path,
                        PreviewFramesState::Ready {
                            frames: handles,
                            active,
                        },
                    );
                }
                ctx.request_repaint();
            }
            if prev_dead {
                self.media.preview_rx = None;
                self.media.preview_slot = None;
            }
        }
        if self.media.timeline_rx.is_some() {
            let mut loaded_tl = Vec::new();
            let mut tl_dead = false;
            if let Some(rx) = &self.media.timeline_rx {
                for _ in 0..16 {
                    match rx.try_recv() {
                        Ok(item) => loaded_tl.push(item),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            tl_dead = true;
                            break;
                        }
                    }
                }
            }
            if !loaded_tl.is_empty() {
                for (path, total, fi, img) in loaded_tl {
                    if !self.media.timelines.contains_key(&path) {
                        continue;
                    }
                    let ci = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    let handle = ctx.load_texture(
                        format!("tl:{}:{fi}", path.display()),
                        ci,
                        egui::TextureOptions::LINEAR,
                    );
                    if !matches!(self.media.thumbs.get(&path), Some(ThumbState::Ready(_))) {
                        self.media
                            .insert_thumb(path.clone(), ThumbState::Ready(handle.clone()));
                    }
                    let entry = self.media.timelines.entry(path).or_insert_with(|| {
                        TimelineState::Streaming {
                            frames: vec![None; total],
                        }
                    });
                    if matches!(entry, TimelineState::Pending) {
                        *entry = TimelineState::Streaming {
                            frames: vec![None; total],
                        };
                    }
                    if let TimelineState::Streaming { frames } = entry {
                        if frames.len() < total {
                            frames.resize(total, None);
                        }
                        if fi < frames.len() {
                            frames[fi] = Some(handle);
                        }
                    }
                }
                ctx.request_repaint();
            }
            if tl_dead {
                self.media.timeline_rx = None;
                self.media.timeline_slot = None;
            }
        }
        self.media.zoom_tiles.poll(ctx);
        // Stop playback automatically if the user left the Trim tab.
        if self.page != Page::Home
            || self.home_tool != HomeTool::TrimJoin
            || self.media.trim_join_tab
        {
            self.media.stop_trim_playback();
        }
        // Poll active Trim live preview player.
        let mut ended_at: Option<(PathBuf, f64)> = None;
        if let Some(player) = self.media.trim_player.as_mut() {
            let (frame, wait) = player.poll();
            let pts_now = player.last_pts;
            let ended = player.ended;
            let paused = player.paused;
            let p_path = player.path.clone();
            let dims = [player.width as usize, player.height as usize];
            if !paused {
                self.media.trim_playhead_secs = pts_now;
            }
            if let Some((f_pts, rgba)) = frame {
                let ci = egui::ColorImage::from_rgba_unmultiplied(dims, &rgba);
                player.recycle_frame(rgba);
                match &mut self.media.trim_player_tex {
                    Some((tp, ts, tex)) => {
                        *tp = p_path.clone();
                        *ts = f_pts;
                        tex.set(ci, egui::TextureOptions::LINEAR);
                    }
                    slot @ None => {
                        let tex =
                            ctx.load_texture("trim_live_player", ci, egui::TextureOptions::LINEAR);
                        *slot = Some((p_path.clone(), f_pts, tex));
                    }
                }
            }
            if ended {
                ended_at = Some((p_path, pts_now));
            } else if let Some(d) = wait {
                ctx.request_repaint_after(d);
            }
        }
        if let Some((end_path, end_pts)) = ended_at {
            self.media.stop_trim_playback();
            self.media
                .request_scrub_frame(&end_path, end_pts, true, self.smoke.is_none(), ctx);
            ctx.request_repaint();
        }
        // Flush debounced single-frame scrub request.
        if let Some((path, ts, due)) = self.media.scrub_pending.clone() {
            let now = Instant::now();
            if now >= due {
                self.media.scrub_pending = None;
                self.media
                    .request_scrub_frame(&path, ts, true, self.smoke.is_none(), ctx);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        // Drain completed exact scrub frame.
        if self.media.scrub_rx.is_some() {
            let mut latest_scrub = None;
            let mut scrub_dead = false;
            if let Some(rx) = &self.media.scrub_rx {
                loop {
                    match rx.try_recv() {
                        Ok(item) => latest_scrub = Some(item),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            scrub_dead = true;
                            break;
                        }
                    }
                }
            }
            if let Some((path, ts, img)) = latest_scrub {
                let ci = egui::ColorImage::from_rgba_unmultiplied(
                    [img.width as usize, img.height as usize],
                    &img.rgba,
                );
                let tex = match self.media.scrub_frame.take() {
                    Some((_, _, mut existing)) => {
                        existing.set(ci, egui::TextureOptions::LINEAR);
                        existing
                    }
                    None => ctx.load_texture("trim_scrub_frame", ci, egui::TextureOptions::LINEAR),
                };
                self.media.scrub_frame = Some((path, ts, tex));
                ctx.request_repaint();
            }
            if scrub_dead {
                self.media.scrub_rx = None;
                self.media.scrub_slot = None;
            }
        }
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.media.rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        let active_id = self.media.active_job_id;
        let had_events = !events.is_empty();
        for (jid, ev) in events {
            if jid != active_id {
                continue;
            }
            match ev {
                MediaEvent::PathsCollected {
                    tool,
                    paths,
                    dir_names,
                    dir_subs,
                    from_folder,
                } => {
                    self.media.loading_paths = false;
                    self.media.rx = None;
                    self.media.dir_entries_cache.extend(dir_names);
                    match tool {
                        HomeTool::Remux => self.finish_collect_remux(paths, ctx),
                        HomeTool::Compress => self.finish_collect_compress(paths, ctx),
                        HomeTool::TrimJoin => self.finish_collect_trim(paths, ctx),
                        HomeTool::Diagnose => self.finish_collect_diagnose(paths, ctx),
                        HomeTool::Tracks => self.finish_collect_tracks(paths, &dir_subs, ctx),
                        HomeTool::Recover => self.finish_collect_recover(paths, from_folder, ctx),
                        HomeTool::Crop => self.finish_collect_crop(paths, ctx),
                        HomeTool::Rename | HomeTool::Player => {}
                    }
                    self.media.prune_dir_entries_cache();
                }
                MediaEvent::FfmpegDownloadStatus(s) => {
                    self.media.ffmpeg_status = s;
                }
                MediaEvent::FfmpegDownloaded(res) => {
                    self.media.ffmpeg_downloading = false;
                    self.media.rx = None;
                    match res {
                        Ok(paths) => {
                            self.media.ffmpeg_paths = Some(paths);
                            self.media.ffmpeg_error = None;
                            self.media.ffmpeg_status = "FFmpeg ready.".into();
                            // The open tool goes last because the list is read from the end.
                            let open = self.home_tool;
                            self.media.waiting_tools = vec![
                                HomeTool::Remux,
                                HomeTool::Compress,
                                HomeTool::TrimJoin,
                                HomeTool::Diagnose,
                                HomeTool::Tracks,
                                HomeTool::Recover,
                                HomeTool::Crop,
                            ];
                            self.media.waiting_tools.sort_by_key(|tool| *tool == open);
                        }
                        Err(e) => {
                            self.media.ffmpeg_error = Some(e);
                            self.media.ffmpeg_status.clear();
                        }
                    }
                }
                MediaEvent::EncodersProbed(caps) => {
                    self.media.encoder_caps = Some(caps);
                }
                MediaEvent::RemuxProbed(idx, res) => {
                    let target = self.media.target();
                    let replace = self.media.remux_replace;
                    if let Some(item) = self.media.remux_items.get_mut(idx) {
                        match res {
                            Ok(probe) => {
                                let parent = item
                                    .path
                                    .parent()
                                    .map(Path::to_path_buf)
                                    .unwrap_or_default();
                                let taken = self.media.dir_entries_cache.entry(parent).or_default();
                                let before = taken.len();
                                let plan = compat::plan_remux_with_reserved(
                                    &probe, target, &item.path, replace, taken,
                                );
                                // Names are only given out for good once every file is read.
                                if taken.len() > before {
                                    taken.remove(&engine::key(&plan.output_path));
                                }
                                item.plan = Some(plan);
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = "Ready".into();
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = "Error".into();
                                item.failed = true;
                            }
                        }
                    }
                }
                MediaEvent::RemuxProgress(idx, frac, secs_left, status) => {
                    self.media.remux_active_idx = Some(idx);
                    show_step(&mut self.media.remux_items, idx, (frac, secs_left, status));
                }
                MediaEvent::RemuxDone(idx, res) => {
                    self.media.file_done();
                    let mut replaced = None;
                    if let Some(item) = self.media.remux_items.get_mut(idx) {
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(outcome) => {
                                if outcome.original_trashed {
                                    replaced =
                                        Some((item.path.clone(), outcome.output_path.clone()));
                                }
                                item.done = true;
                                item.failed = false;
                                let taken = outcome
                                    .output_path
                                    .parent()
                                    .and_then(|dir| self.media.dir_entries_cache.get_mut(dir));
                                if let Some(taken) = taken {
                                    taken.insert(engine::key(&outcome.output_path));
                                }
                                item.output_path = Some(outcome.output_path);
                                item.original_trashed = outcome.original_trashed;
                                item.status =
                                    outcome.trash_warning.unwrap_or_else(|| "Done".into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                    if let Some((old, new)) = replaced {
                        self.file_replaced(HomeTool::Remux, &old, &new);
                    }
                }
                MediaEvent::RemuxBatchFinished => {
                    self.end_meter(HomeTool::Remux);
                    self.media.remux_running = false;
                    self.media.remux_probing = false;
                    self.media.remux_active_idx = None;
                    self.media.rx = None;
                    self.media.recompute_remux_plans();
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.release_unfinished_items("Canceled");
                    }
                }
                MediaEvent::CompressProbed(idx, res) => {
                    if let Some(item) = self.media.compress_items.get_mut(idx) {
                        match res {
                            Ok(probe) => {
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = "Ready".into();
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = "Error".into();
                                item.failed = true;
                            }
                        }
                    }
                }
                MediaEvent::CompressProgress(idx, frac, secs_left, status) => {
                    self.media.compress_active_idx = Some(idx);
                    show_step(
                        &mut self.media.compress_items,
                        idx,
                        (frac, secs_left, status),
                    );
                }
                MediaEvent::CompressDone(idx, res) => {
                    self.media.file_done();
                    let mut replaced = None;
                    if let Some(item) = self.media.compress_items.get_mut(idx) {
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(outcome) => {
                                if outcome.original_trashed {
                                    replaced =
                                        Some((item.path.clone(), outcome.output_path.clone()));
                                }
                                item.done = true;
                                item.failed = false;
                                if let Some(taken) = outcome
                                    .output_path
                                    .parent()
                                    .and_then(|dir| self.media.dir_entries_cache.get_mut(dir))
                                {
                                    taken.insert(engine::key(&outcome.output_path));
                                }
                                item.output_path = Some(outcome.output_path);
                                item.output_size_bytes = Some(outcome.output_size_bytes);
                                item.original_trashed = outcome.original_trashed;
                                item.status = outcome
                                    .trash_warning
                                    .or(outcome.note)
                                    .unwrap_or_else(|| "Done".into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                    if let Some((old, new)) = replaced {
                        self.file_replaced(HomeTool::Compress, &old, &new);
                    }
                }
                MediaEvent::CompressBatchFinished => {
                    self.end_meter(HomeTool::Compress);
                    self.media.compress_running = false;
                    self.media.compress_probing = false;
                    self.media.compress_active_idx = None;
                    self.media.rx = None;
                    self.media.recompute_compress_plans();
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.release_unfinished_items("Canceled");
                    }
                }
                MediaEvent::TrimProbed(idx, res) => {
                    if let Some(item) = self.media.trim_items.get_mut(idx) {
                        match res {
                            Ok(probe) => {
                                if let Some(dur) =
                                    probe.duration_secs.filter(|d| d.is_finite() && *d > 0.2)
                                {
                                    item.start_secs = 0.0;
                                    item.end_secs = dur;
                                }
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = "Ready".into();
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = "Error".into();
                                item.failed = true;
                            }
                        }
                    }
                    if self.media.trim_selected == Some(idx) {
                        self.media.sync_trim_inputs_for_selected();
                    }
                }
                MediaEvent::TrimProgress(idx, frac, secs_left, status) => {
                    self.media.trim_active_idx = Some(idx);
                    show_step(&mut self.media.trim_items, idx, (frac, secs_left, status));
                }
                MediaEvent::TrimDone(idx, res) => {
                    self.media.file_done();
                    let mut replaced = None;
                    if let Some(item) = self.media.trim_items.get_mut(idx) {
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(outcome) => {
                                if outcome.original_trashed {
                                    replaced =
                                        Some((item.path.clone(), outcome.output_path.clone()));
                                }
                                item.done = true;
                                item.failed = false;
                                item.output_path = Some(outcome.output_path);
                                item.output_duration_secs = outcome.duration_secs;
                                item.original_trashed = outcome.original_trashed;
                                item.status = outcome
                                    .trash_warning
                                    .or(outcome.note)
                                    .unwrap_or_else(|| "Done".into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                    if let Some((old, new)) = replaced {
                        self.file_replaced(HomeTool::TrimJoin, &old, &new);
                    }
                }
                MediaEvent::JoinProgress(frac, _secs_left, _status) => {
                    self.media.join_progress = frac;
                }
                MediaEvent::JoinDone(res) => {
                    self.media.join_progress = None;
                    match res {
                        Ok(outcome) => {
                            self.media.join_output = Some(outcome.output_path.clone());
                            self.media.join_duration_secs = outcome.duration_secs;
                            self.media.join_error = None;
                            self.media.join_note = outcome.note;
                            self.media.finished = Some(Finished {
                                tool: HomeTool::TrimJoin,
                                worked: 1,
                                failed: 0,
                                replaced: false,
                                folder: Some(outcome.output_path),
                            });
                        }
                        Err(MediaError::Canceled) => {
                            self.media.join_error = Some("Canceled".into());
                        }
                        Err(MediaError::Failed(e)) => {
                            self.media.join_error = Some(e);
                        }
                    }
                }
                MediaEvent::TrimBatchFinished => {
                    self.end_meter(HomeTool::TrimJoin);
                    self.media.trim_running = false;
                    self.media.trim_probing = false;
                    self.media.trim_active_idx = None;
                    self.media.join_progress = None;
                    self.media.rx = None;
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.release_unfinished_items("Canceled");
                    }
                }
                MediaEvent::DiagnoseProgress(idx, frac, secs_left, status) => {
                    self.media.diagnose_active_idx = Some(idx);
                    show_step(
                        &mut self.media.diagnose_items,
                        idx,
                        (frac, secs_left, status),
                    );
                }
                MediaEvent::DiagnoseScanned(idx, mode, res) => {
                    if let Some(item) = self.media.diagnose_items.get_mut(idx) {
                        item.scanning = false;
                        item.deep_scanning = false;
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(report) => {
                                item.status = scan_result_label(&report, mode).into();
                                item.error = None;
                                let first = item.report.is_none();
                                let knew = item.needs_fix();
                                item.report = Some(report);
                                // Ticked by itself only when a scan finds something wrong.
                                if first || !knew {
                                    item.ticked = item.needs_fix() || (item.ticked && !first);
                                }
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.error = Some(e);
                                item.status = "Error".into();
                            }
                        }
                    }
                }
                MediaEvent::DiagnoseFixed(idx, res) => {
                    self.media.file_done();
                    let mut replaced = None;
                    if let Some(item) = self.media.diagnose_items.get_mut(idx) {
                        item.fixing = false;
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(out) => {
                                if out.original_trashed {
                                    replaced = Some((item.path.clone(), out.output_path.clone()));
                                }
                                item.fixed_output = Some(out.output_path);
                                item.original_trashed = out.original_trashed;
                                item.status = out.trash_warning.unwrap_or_else(|| "Fixed".into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.error = Some(e);
                                item.status = "Fix failed".into();
                            }
                        }
                    }
                    if let Some((old, new)) = replaced {
                        self.file_replaced(HomeTool::Diagnose, &old, &new);
                    }
                }
                MediaEvent::DiagnoseBatchFinished => {
                    let deep_scan = self.media.meter.as_ref().is_some_and(|m| m.done == 0);
                    if deep_scan {
                        self.media.meter = None;
                    }
                    self.end_meter(HomeTool::Diagnose);
                    self.media.diagnose_running = false;
                    self.media.diagnose_active_idx = None;
                    self.media.rx = None;
                    self.media.release_unfinished_items("Canceled");
                }
                MediaEvent::RecoverChecked {
                    idx,
                    assessment,
                    reference,
                    mismatch,
                } => {
                    if let Some(item) = self.media.recover_items.get_mut(idx) {
                        // From a folder, only the files that are broken for sure.
                        item.ticked |= assessment.cut_off;
                        item.assessment = Some(assessment);
                        item.reference = reference;
                        item.mismatch = mismatch;
                    }
                }
                MediaEvent::RecoverProgress(idx, frac) => {
                    if let Some(item) = self.media.recover_items.get_mut(idx) {
                        item.progress = frac.or(item.progress).or(Some(0.));
                    }
                }
                MediaEvent::RecoverDone(idx, res) => {
                    self.media.file_done();
                    if let Some(item) = self.media.recover_items.get_mut(idx) {
                        item.running = false;
                        item.progress = None;
                        match res {
                            Ok(outcome) => item.outcome = Some(outcome),
                            Err(MediaError::Canceled) => item.canceled = true,
                            Err(MediaError::Failed(e)) => item.error = Some(e),
                        }
                    }
                }
                MediaEvent::RecoverBatchFinished => {
                    self.end_meter(HomeTool::Recover);
                    self.media.recover_running = false;
                    self.media.recover_checking = false;
                    self.media.rx = None;
                    self.media.release_unfinished_items("Canceled");
                }
                MediaEvent::TracksProbed(idx, res) => {
                    let rules = self.media.tracks_batch.clone();
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        match res {
                            Ok(probe) => {
                                (item.audio, item.subtitles) =
                                    media::tracks::tracks_from_probe(&probe);
                                item.external_subs.clear();
                                item.before_rules = None;
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = "Ready".into();
                                item.apply_rules(item.ticked.then_some(&rules));
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = "Error".into();
                                item.failed = true;
                            }
                        }
                    }
                }
                MediaEvent::TracksProgress(idx, frac, secs_left, status) => {
                    self.media.tracks_active_idx = Some(idx);
                    show_step(&mut self.media.tracks_items, idx, (frac, secs_left, status));
                }
                MediaEvent::TracksDone(idx, res) => {
                    self.media.file_done();
                    let mut replaced = None;
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(outcome) => {
                                if outcome.original_trashed {
                                    replaced =
                                        Some((item.path.clone(), outcome.output_path.clone()));
                                }
                                item.done = true;
                                item.failed = false;
                                item.edited = false;
                                item.ticked_here = None;
                                item.output_path = Some(outcome.output_path);
                                item.original_trashed = outcome.original_trashed;
                                item.status =
                                    outcome.trash_warning.unwrap_or_else(|| "Done".into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                    if let Some((old, new)) = replaced {
                        self.file_replaced(HomeTool::Tracks, &old, &new);
                    }
                }
                MediaEvent::TracksExtracted(idx, res) => {
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        item.progress = None;
                        item.secs_left = None;
                        match res {
                            Ok(paths) => {
                                item.extract_status = Some(match paths.len() {
                                    1 => "1 subtitle file saved.".into(),
                                    n => format!("{n} subtitle files saved."),
                                });
                                item.status = "Ready".into();
                            }
                            Err(MediaError::Canceled) => {
                                item.extract_status = Some("Canceled".into());
                                item.status = "Canceled".into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.extract_status = Some(e);
                                item.extract_failed = true;
                                item.status = "Error".into();
                            }
                        }
                    }
                }
                MediaEvent::TracksBatchFinished => {
                    self.end_meter(HomeTool::Tracks);
                    self.media.tracks_running = false;
                    self.media.tracks_probing = false;
                    self.media.tracks_active_idx = None;
                    self.media.rx = None;
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.release_unfinished_items("Canceled");
                    }
                }
            }
        }
        if had_events || disconnected {
            ctx.request_repaint();
        }
        if disconnected && self.media.active_job_id == active_id {
            self.media.loading_paths = false;
            if self.media.ffmpeg_downloading {
                self.media.ffmpeg_downloading = false;
                self.media.ffmpeg_error = Some("The download stopped.".into());
            }
            self.media.remux_running = false;
            self.media.remux_probing = false;
            self.media.remux_active_idx = None;
            self.media.compress_running = false;
            self.media.compress_probing = false;
            self.media.compress_active_idx = None;
            self.media.trim_running = false;
            self.media.trim_probing = false;
            self.media.trim_active_idx = None;
            self.media.join_progress = None;
            self.media.diagnose_running = false;
            self.media.diagnose_active_idx = None;
            self.media.recover_running = false;
            self.media.recover_checking = false;
            self.media.meter = None;
            self.media.tracks_running = false;
            self.media.tracks_probing = false;
            self.media.tracks_active_idx = None;
            self.media.rx = None;
            self.media.release_unfinished_items("Canceled");
        }
        if !self.media.is_busy()
            && let Some((tool, pending)) = self.media.pending_paths.take()
        {
            self.enqueue_path_load(tool, pending, ctx);
        }
        while !self.media.is_busy()
            && let Some(tool) = self.media.waiting_tools.pop()
        {
            match tool {
                HomeTool::Remux => self.check_waiting_remux(ctx),
                HomeTool::Compress => self.check_waiting_compress(ctx),
                HomeTool::TrimJoin => self.check_waiting_trim(ctx),
                HomeTool::Diagnose => self.check_waiting_diagnose(ctx),
                HomeTool::Tracks => self.check_waiting_tracks(ctx),
                HomeTool::Recover => self.check_waiting_recover(ctx),
                HomeTool::Crop => self.check_waiting_crop(ctx),
                HomeTool::Rename | HomeTool::Player => {}
            }
        }
        if !self.media.is_busy() {
            self.media.notice.take_if(|n| n.until_idle);
            self.pick_up_shared_files(ctx);
        }
        if !self.media.is_busy() {
            self.fetch_missing_ffmpeg(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::media_pages::{already_label, open_error_line, row_status};
    use super::super::media_parts::{
        PaneLayout, SHORT_LIST_H, pane_layout, split_media_panes, time_left,
    };
    use super::*;

    fn app(name: &str) -> (Context, App, PathBuf) {
        let root = std::env::temp_dir().join(format!("ars-media-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(root.join("app")));
        app.media.ffmpeg_checked = true;
        app.media.ffmpeg_paths = None;
        (ctx, app, root)
    }

    fn settle(app: &mut App, ctx: &Context) {
        for _ in 0..500 {
            app.poll_media(ctx);
            if !app.media.is_busy() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the job never finished");
    }

    fn video(name: &str, format_name: &str) -> MediaProbe {
        MediaProbe {
            path: PathBuf::from(name),
            format_name: format_name.into(),
            duration_secs: Some(10.),
            size_bytes: 1000,
            start_time_secs: None,
            streams: vec![media::StreamInfo {
                index: 0,
                kind: media::StreamKind::Video,
                codec: "h264".into(),
                language: None,
                title: None,
                width: Some(1280),
                height: Some(720),
                channels: None,
                fps: Some((30, 1)),
                pix_fmt: Some("yuv420p".into()),
                sample_rate: None,
                bit_rate: None,
                is_attached_pic: false,
                is_default: true,
                is_forced: false,
            }],
            mp4_faststart: None,
        }
    }

    #[test]
    fn files_already_in_the_chosen_format_are_skipped() {
        let (ctx, mut app, root) = app("already");
        for (name, format) in [
            ("a.mkv", "matroska,webm"),
            ("b.mp4", "mov,mp4,m4a,3gp"),
            // Named MP4 but really an MKV, so converting it does something.
            ("c.mp4", "matroska,webm"),
        ] {
            let probe = video(name, format);
            app.media.remux_items.push(RemuxItem {
                probe: Some(probe.clone()),
                ..RemuxItem::new(probe.path, "Ready".into())
            });
        }
        let runnable = |app: &mut App, target| {
            app.media.remux_target = Some(target);
            app.media.recompute_remux_plans();
            let items = app.media.remux_items.iter();
            items
                .map(|i| app.media.remux_runnable(i))
                .collect::<Vec<_>>()
        };
        let mp4 = runnable(&mut app, TargetContainer::Mp4);
        assert_eq!(mp4, [true, false, true]);
        let mkv = runnable(&mut app, TargetContainer::Mkv);
        assert_eq!(mkv, [false, true, true]);
        assert_eq!(already_label(&ctx, TargetContainer::Mkv), "Already MKV");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_messages_leave_the_status_column() {
        let ctx = Context::default();
        let split = |status, outcome| row_status(&ctx, status, outcome);
        assert_eq!(split("Ready", None), ("Ready".into(), None));
        assert_eq!(split("Done", Some("Done")), ("Done".into(), None));
        assert_eq!(split("", Some("Error")), (String::new(), None));
        assert_eq!(
            split("No room left on this drive.", Some("Error")),
            ("Error".into(), Some("No room left on this drive.".into()))
        );
        assert_eq!(
            open_error_line(&ctx, media::CANNOT_OPEN),
            "Damaged, can't be opened"
        );
    }

    #[test]
    fn a_short_window_leaves_room_for_the_settings() {
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (app_ctx, app, root) = app("short");
                drop(app_ctx);
                let p = app.palette();
                let avail = Vec2::new(384., 292.);
                assert!(pane_layout(avail) == PaneLayout::Short);
                let (list, settings) =
                    split_media_panes(ui, "test", avail, Pos2::ZERO, true, &mut 0., p);
                assert_eq!(list.height(), SHORT_LIST_H);
                assert!(settings.top() >= list.bottom());
                // The format with its title, and the bar with the button.
                assert!(settings.height() >= 60. + 58., "{}", settings.height());
                let _ = std::fs::remove_dir_all(&root);
            });
        });
    }

    #[test]
    fn files_sent_during_a_job_open_their_tool_and_say_why_nothing_loaded() {
        let (ctx, mut app, root) = app("busy");
        let video = root.join("clip.mkv");
        std::fs::write(&video, b"not really a video").unwrap();
        app.home_tool = HomeTool::Remux;
        app.media.remux_running = true;

        app.load_files_for_tracks(vec![video.clone()], &ctx);
        assert!(app.home_tool == HomeTool::Tracks);
        assert!(app.media.tracks_items.is_empty());
        assert!(app.media.notice_for(HomeTool::Tracks).is_some());
        assert!(app.media.notice_for(HomeTool::Remux).is_none());
        app.poll_media(&ctx);
        assert!(app.media.notice_for(HomeTool::Tracks).is_some());

        app.load_files_for_recover(vec![video], &ctx);
        assert!(app.media.recover_items.is_empty());
        assert!(app.media.notice_for(HomeTool::Recover).is_some());

        app.media.remux_running = false;
        app.poll_media(&ctx);
        assert!(app.media.notice.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removing_a_file_keeps_the_open_one_open() {
        assert_eq!(selected_after_removal(Some(3), 1, 4), Some(2));
        assert_eq!(selected_after_removal(Some(1), 3, 4), Some(1));
        assert_eq!(selected_after_removal(Some(2), 2, 2), Some(1));
        assert_eq!(selected_after_removal(Some(0), 0, 0), None);
    }

    #[test]
    fn the_progress_bar_message_and_button_never_touch() {
        let (ctx, mut app, root) = app("gaps");
        app.page = Page::Home;
        app.home_tool = HomeTool::Remux;
        app.media.remux_running = true;
        app.media.meter = Some(JobMeter::new(vec![(0, 100)]));
        let accent = app.palette().accent_control;
        for (width, height) in [(1080., 740.), (640., 480.)] {
            for busy_note in [false, true] {
                app.media.notice = None;
                if busy_note {
                    app.refuse_while_busy(HomeTool::Remux, &ctx);
                }
                app.media.remux_active_idx = Some(0);
                if app.media.remux_items.is_empty() {
                    app.finish_collect_remux(vec![root.join("clip.mkv")], &ctx);
                    app.media.remux_items[0].progress = Some(0.5);
                }
                let mut shapes = Vec::new();
                for _ in 0..3 {
                    shapes = ctx
                        .run(
                            egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    Pos2::ZERO,
                                    Vec2::new(width, height),
                                )),
                                ..Default::default()
                            },
                            |ctx| {
                                egui::CentralPanel::default().show(ctx, |ui| app.remux_ui(ui));
                            },
                        )
                        .shapes;
                }
                let text_rect = |wanted: &str| {
                    shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == wanted => {
                            Some(t.visual_bounding_rect())
                        }
                        _ => None,
                    })
                };
                let bar = shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.fill == accent && r.rect.height() == 6. => {
                            Some(r.rect)
                        }
                        _ => None,
                    })
                    .max_by(|a, b| a.top().total_cmp(&b.top()))
                    .expect("no progress bar");
                let button_h = 38.;
                let button_top = text_rect("Cancel").expect("no button").center().y - button_h / 2.;
                assert!(button_top - bar.bottom() >= 6., "bar touches the button");
                let note = text_rect("Wait for the current task to finish first.");
                assert_eq!(note.is_some(), busy_note);
                if let Some(note) = note {
                    assert!(note.top() - bar.bottom() >= 4., "message touches the bar");
                    assert!(
                        button_top - note.bottom() >= 6.,
                        "message touches the button"
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    fn shown(ctx: &Context, app: &mut App, events: Vec<egui::Event>) -> Vec<(String, Rect)> {
        fn texts(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Vec(all) => all.iter().for_each(|s| texts(s, out)),
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_owned(), t.visual_bounding_rect()));
                }
                _ => {}
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1080., 740.))),
            events,
            ..Default::default()
        };
        let mut out = Vec::new();
        for shape in ctx.run(input, |ctx| app.update_ui(ctx)).shapes {
            texts(&shape.shape, &mut out);
        }
        out
    }

    fn click(ctx: &Context, app: &mut App, pos: Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        shown(ctx, app, vec![egui::Event::PointerMoved(pos)]);
        shown(ctx, app, vec![button(true)]);
        shown(ctx, app, vec![button(false)]);
        shown(ctx, app, vec![]);
    }

    fn text_at(texts: &[(String, Rect)], wanted: &str) -> Rect {
        let found = texts.iter().find(|(text, _)| text == wanted);
        found.unwrap_or_else(|| panic!("no '{wanted}' on screen")).1
    }

    #[test]
    fn only_ticked_files_are_converted_and_the_boxes_line_up_with_the_title() {
        let (ctx, mut app, root) = app("ticks");
        app.page = Page::Home;
        app.home_tool = HomeTool::Remux;
        for name in ["a.mkv", "b.mkv", "c.mp4"] {
            let format = if name == "c.mp4" {
                "mov,mp4"
            } else {
                "matroska,webm"
            };
            let probe = video(name, format);
            app.media.remux_items.push(RemuxItem {
                probe: Some(probe.clone()),
                ..RemuxItem::new(probe.path, "Ready".into())
            });
        }
        app.media.ffmpeg_paths = Some(install::FfmpegPaths {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
        });
        app.media.remux_selected = Some(0);
        app.media.recompute_remux_plans();
        shown(&ctx, &mut app, vec![]);
        let texts = shown(&ctx, &mut app, vec![]);
        text_at(&texts, "Convert 2 files");
        text_at(&texts, "Already MP4");

        let tick = |i: usize| ctx.read_response(Id::new(("remux", "tick", i))).unwrap();
        let title = text_at(&texts, "Videos");
        let row = tick(1).rect;
        assert!((row.center().x - 9. - title.left()).abs() < 1.5);
        click(&ctx, &mut app, row.center());
        assert!(!app.media.remux_items[1].ticked);
        assert_eq!(
            app.media.remux_selected,
            Some(0),
            "a tick must not open the file"
        );
        text_at(&shown(&ctx, &mut app, vec![]), "Convert 1 file");
        // There is nothing to do with a file that is an MP4 already.
        let locked = tick(2).rect.center();
        click(&ctx, &mut app, locked);
        assert!(app.media.remux_items[2].ticked);
        text_at(&shown(&ctx, &mut app, vec![]), "Convert 1 file");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_follow_you_between_the_three_tools_and_leave_together() {
        let (ctx, mut app, root) = app("shared");
        app.page = Page::Home;
        let files: Vec<PathBuf> = ["a.mkv", "b.mkv"].map(|n| root.join(n)).into();
        for file in &files {
            std::fs::write(file, b"not really a video").unwrap();
        }
        app.load_files_for_remux(files.clone(), &ctx);
        settle(&mut app, &ctx);
        assert_eq!(app.media.remux_items.len(), 2);
        assert!(app.media.tracks_items.is_empty());
        for tool in [HomeTool::Tracks, HomeTool::Diagnose] {
            app.home_tool = tool;
            app.poll_media(&ctx);
            settle(&mut app, &ctx);
        }
        assert_eq!(app.media.tracks_items.len(), 2);
        assert_eq!(app.media.diagnose_items.len(), 2);

        app.remove_file(HomeTool::Diagnose, 0);
        assert_eq!(app.media.remux_items.len(), 1);
        assert_eq!(app.media.tracks_items.len(), 1);
        app.home_tool = HomeTool::Remux;
        app.poll_media(&ctx);
        settle(&mut app, &ctx);
        assert_eq!(
            app.media.remux_items.len(),
            1,
            "a removed file must not return"
        );

        app.file_replaced(HomeTool::Remux, &files[1], &root.join("b.mp4"));
        assert_eq!(app.media.tracks_items[0].path, root.join("b.mp4"));
        app.clear_files(HomeTool::Tracks);
        assert!(app.media.remux_items.is_empty() && app.media.diagnose_items.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_replaced_file_is_listed_once_and_leaves_under_both_names() {
        let (ctx, mut app, root) = app("replaced");
        app.page = Page::Home;
        let old = root.join("a.mkv");
        let new = root.join("a.mp4");
        std::fs::write(&new, b"not really a video").unwrap();
        app.home_tool = HomeTool::Remux;
        app.media.remux_items.push(RemuxItem {
            done: true,
            output_path: Some(new.clone()),
            original_trashed: true,
            ..RemuxItem::new(old, "Done".into())
        });
        app.media.files_added = 1;
        app.media.files_seen = [1, 0, 0, 0];
        for tool in [HomeTool::Diagnose, HomeTool::Remux, HomeTool::Tracks] {
            app.home_tool = tool;
            app.poll_media(&ctx);
            settle(&mut app, &ctx);
        }
        app.home_tool = HomeTool::Remux;
        app.poll_media(&ctx);
        settle(&mut app, &ctx);
        assert_eq!(app.media.remux_items.len(), 1, "it is there already");
        assert_eq!(app.media.diagnose_items[0].path, new);
        assert_eq!(app.media.tracks_items[0].path, new);
        app.remove_file(HomeTool::Remux, 0);
        assert!(app.media.diagnose_items.is_empty() && app.media.tracks_items.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_bar_only_says_recycle_bin_when_every_original_went_there() {
        let (_, mut app, root) = app("recycle");
        for trashed in [true, false] {
            app.media.remux_items.push(RemuxItem {
                done: true,
                output_path: Some(root.join("new.mp4")),
                original_trashed: trashed,
                ..RemuxItem::new(root.join("old.mkv"), "Done".into())
            });
        }
        app.begin_meter(HomeTool::Remux, vec![0]);
        app.end_meter(HomeTool::Remux);
        assert!(app.media.finished.as_ref().unwrap().replaced);
        app.begin_meter(HomeTool::Remux, vec![0, 1]);
        app.end_meter(HomeTool::Remux);
        let finished = app.media.finished.as_ref().unwrap();
        assert!(!finished.replaced && finished.worked == 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_canceled_check_does_not_look_busy_forever() {
        let (_, mut app, root) = app("recover-cancel");
        let media = &mut app.media;
        media
            .recover_items
            .push(RecoverItem::new(root.join("a.mp4")));
        media.release_unfinished_items("Canceled");
        assert!(!media.recover_items[0].canceled, "nobody canceled yet");
        media
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        media.release_unfinished_items("Canceled");
        assert!(media.recover_items[0].canceled);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_dropped_while_ffmpeg_is_fetched_wait_for_it() {
        let (ctx, mut app, root) = app("fetching");
        app.media.ffmpeg_checked = true;
        app.media.ffmpeg_downloading = true;
        app.load_files_for_tracks(vec![root.join("a.mkv")], &ctx);
        app.load_files_for_tracks(vec![root.join("b.mkv")], &ctx);
        assert!(app.media.notice.is_none(), "nothing was refused");
        let waiting = app.media.pending_paths.as_ref().unwrap();
        assert_eq!((waiting.0, waiting.1.len()), (HomeTool::Tracks, 2));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_files_are_ticked_by_themselves() {
        let (_, mut app, root) = app("auto-tick");
        for name in ["a.mkv", "b.mkv", "c.mkv"] {
            let probe = video(name, "matroska,webm");
            app.media.tracks_items.push(TracksItem {
                probe: Some(probe.clone()),
                ..TracksItem::new(probe.path, Vec::new(), "Ready".into())
            });
        }
        let media = &mut app.media;
        media.tracks_selected = Some(0);
        let ticked = |m: &MediaState| [0, 1, 2].map(|i| m.tracks_ticked(i));
        assert_eq!(ticked(media), [true, false, false]);
        media.tracks_items[1].edited = true;
        assert_eq!(ticked(media), [true, true, false]);
        media.tracks_items[0].ticked_here = Some(false);
        assert_eq!(ticked(media), [false, true, false]);
        media.tracks_batch_tab = true;
        assert_eq!(ticked(media), [true, true, true]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn taking_a_rule_back_brings_back_what_was_chosen() {
        use media::tracks::{TrackEntry, TrackFilter};
        let (_, mut app, root) = app("rules");
        let track = |index, language: &str, is_default| TrackEntry {
            stream_index: index,
            codec: "aac".into(),
            language: Some(language.into()),
            title: None,
            channels: Some(2),
            keep: true,
            is_default,
            is_forced: false,
        };
        let probe = video("a.mkv", "matroska,webm");
        app.media.tracks_items.push(TracksItem {
            probe: Some(probe.clone()),
            audio: vec![track(1, "jpn", true), track(2, "eng", false)],
            subtitles: vec![track(3, "eng", true), track(4, "spa", false)],
            ..TracksItem::new(probe.path, Vec::new(), "Ready".into())
        });
        // Chosen by hand: no Spanish subtitles, and the rest half a second later.
        let item = &mut app.media.tracks_items[0];
        item.subtitles[1].keep = false;
        item.subtitle_shift_ms = 500;
        item.edited_by_hand();
        let chosen = |app: &App| {
            let item = &app.media.tracks_items[0];
            let tracks = |list: &[TrackEntry]| -> Vec<(u32, bool, bool)> {
                let one = |t: &TrackEntry| (t.stream_index, t.keep, t.is_default);
                list.iter().map(one).collect()
            };
            (
                tracks(&item.audio),
                tracks(&item.subtitles),
                item.subtitle_shift_ms,
            )
        };
        let before = chosen(&app);

        app.media.tracks_batch.remove_chapters = true;
        app.apply_tracks_batch_rules();
        assert_eq!(chosen(&app), before, "other choices must not change");
        assert!(app.media.tracks_items[0].remove_chapters);
        app.media.tracks_batch.preferred_audio_lang = Some("eng".into());
        app.media.tracks_batch.sub_filter = TrackFilter::RemoveAll;
        app.apply_tracks_batch_rules();
        let item = &app.media.tracks_items[0];
        assert_eq!(item.audio[0].stream_index, 2);
        assert!(item.audio[0].is_default && !item.subtitles.iter().any(|t| t.keep));

        app.media.tracks_items[0].ticked = false;
        app.apply_tracks_batch_rules();
        assert_eq!(chosen(&app), before, "an unticked file is left alone");
        app.media.tracks_items[0].ticked = true;
        app.media.tracks_batch = Default::default();
        app.apply_tracks_batch_rules();
        assert_eq!(chosen(&app), before);
        assert!(!app.media.tracks_items[0].remove_chapters);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn progress_counts_every_file_by_its_size() {
        let mut meter = JobMeter::new(vec![(4, 100), (7, 300), (9, 600)]);
        assert_eq!((meter.current(), meter.total()), (1, 3));
        assert!((meter.overall(0.5) - 0.05).abs() < 1e-4);
        assert_eq!(meter.ahead_of(4), None);
        assert_eq!(meter.ahead_of(7), Some(0));
        assert_eq!(meter.ahead_of(9), Some(1));
        meter.done = 1;
        assert!((meter.overall(0.) - 0.1).abs() < 1e-4);
        assert_eq!((meter.current(), meter.ahead_of(9)), (2, Some(0)));
        assert_eq!(meter.secs_left(0.5, None), None, "too early to tell");
        meter.started = Instant::now() - Duration::from_secs(25);
        // 250 of 1000 parts took 25 seconds, so 750 more take 75.
        assert!((meter.secs_left(0.5, None).unwrap() - 75.).abs() < 1.);
        assert!((meter.secs_left(0.5, Some(15.)).unwrap() - 75.).abs() < 1.);
        meter.done = 2;
        assert_eq!(meter.secs_left(0.5, Some(8.)), Some(8.));
    }

    #[test]
    fn broken_videos_find_their_good_neighbour_and_come_back() {
        let Some(paths) = install::discover_ffmpeg(&engine::data_dir()) else {
            return;
        };
        let (ctx, mut app, root) = app("recover-batch");
        let make = |name: &str, seconds: &str| {
            let file = root.join(name);
            let source = format!("testsrc=s=320x180:r=30:d={seconds}");
            let made = std::process::Command::new(&paths.ffmpeg)
                .args([
                    "-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i", &source,
                ])
                .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                .arg(&file)
                .status()
                .unwrap();
            assert!(made.success());
            file
        };
        make("good.mp4", "2");
        let mut broken = Vec::new();
        for name in ["one.mp4", "two.mp4"] {
            let file = make(name, "3");
            let bytes = std::fs::read(&file).unwrap();
            std::fs::write(&file, &bytes[..bytes.len() * 4 / 5]).unwrap();
            broken.push(file);
        }
        app.media.ffmpeg_paths = Some(paths.clone());
        app.load_files_for_recover(vec![root.clone()], &ctx);
        settle(&mut app, &ctx);
        // The app's own folder may hold files too; only the three videos count.
        assert_eq!(app.media.recover_items.len(), 3);
        let state = |app: &App, name: &str| {
            let items = app.media.recover_items.iter();
            let item = items.clone().find(|i| i.path.ends_with(name)).unwrap();
            (item.ticked, item.ready(), item.reference.clone())
        };
        assert_eq!(
            state(&app, "good.mp4"),
            (false, true, None),
            "a healthy file is left alone"
        );
        assert_eq!(
            state(&app, "one.mp4"),
            (true, true, Some(root.join("good.mp4")))
        );
        app.start_recover_jobs(&[0, 1, 2], &ctx);
        assert_eq!(app.media.meter.as_ref().unwrap().total(), 3);
        settle(&mut app, &ctx);
        let done = app.media.finished.as_ref().unwrap();
        assert_eq!((done.worked, done.failed), (3, 0));
        assert!(root.join("one (recovered).mp4").is_file());
        assert!(broken.iter().all(|b| b.is_file()), "the originals stay");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn time_left_is_whole_minutes() {
        let ctx = Context::default();
        assert_eq!(time_left(&ctx, 3.), "Under 1 min left");
        assert_eq!(time_left(&ctx, 61.), "2 min left");
        assert_eq!(time_left(&ctx, 59.5 * 60.), "1 hr 0 min left");
        assert_eq!(time_left(&ctx, 95. * 60.), "1 hr 35 min left");
    }

    #[test]
    fn a_failed_request_is_shown_until_the_next_one() {
        let (ctx, mut app, root) = app("error");
        app.show_tool_error(HomeTool::Diagnose, "Missing file.".into());
        app.poll_media(&ctx);
        assert_eq!(
            app.media.notice_for(HomeTool::Diagnose),
            Some("Missing file.")
        );
        let video = root.join("clip.mkv");
        std::fs::write(&video, b"not really a video").unwrap();
        app.load_files_for_diagnose(vec![video], &ctx);
        assert!(app.media.notice.is_none());
        settle(&mut app, &ctx);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_added_before_ffmpeg_are_checked_in_every_tool_without_switching_tabs() {
        let Some(paths) = install::discover_ffmpeg(&engine::data_dir()) else {
            return;
        };
        let (ctx, mut app, root) = app("late-ffmpeg");
        let video = root.join("clip.mkv");
        let made = std::process::Command::new(&paths.ffmpeg)
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .args(["testsrc2=s=160x120:r=25:d=1", "-c:v", "mpeg4"])
            .arg(&video)
            .status()
            .unwrap();
        assert!(made.success());
        app.load_files_for_remux(vec![video.clone()], &ctx);
        settle(&mut app, &ctx);
        app.load_files_for_tracks(vec![video.clone()], &ctx);
        settle(&mut app, &ctx);
        app.load_files_for_diagnose(vec![video], &ctx);
        settle(&mut app, &ctx);
        assert!(app.media.remux_items[0].probe.is_none());
        assert_ne!(app.media.remux_items[0].status, "Canceled");
        assert_ne!(app.media.tracks_items[0].status, "Canceled");
        assert_ne!(app.media.diagnose_items[0].status, "Canceled");

        let job = app.media.start_job(&ctx);
        app.media.ffmpeg_downloading = true;
        job.send(MediaEvent::FfmpegDownloaded(Ok(paths)));
        settle(&mut app, &ctx);
        assert!(app.media.remux_items[0].probe.is_some());
        assert!(app.media.tracks_items[0].probe.is_some());
        assert!(app.media.diagnose_items[0].report.is_some());
        assert!(app.home_tool == HomeTool::Diagnose);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn canceling_releases_every_file_and_adding_one_checks_them_again() {
        let (ctx, mut app, root) = app("cancel");
        let video = root.join("clip.mkv");
        std::fs::write(&video, b"not really a video").unwrap();
        app.load_files_for_diagnose(vec![video.clone()], &ctx);
        settle(&mut app, &ctx);
        let job = app.media.start_job(&ctx);
        app.media.diagnose_running = true;
        app.media.diagnose_items[0].fixing = true;
        app.media.diagnose_items[0].progress = Some(0.4);
        app.cancel_media_job();
        job.send(MediaEvent::DiagnoseBatchFinished);
        settle(&mut app, &ctx);
        let item = &app.media.diagnose_items[0];
        assert!(!item.fixing && item.progress.is_none());
        assert_eq!(item.status, "Canceled");

        if let Some(paths) = install::discover_ffmpeg(&engine::data_dir()) {
            app.media.ffmpeg_paths = Some(paths);
            app.load_files_for_diagnose(vec![video], &ctx);
            settle(&mut app, &ctx);
            assert_eq!(app.media.diagnose_items.len(), 1);
            let item = &app.media.diagnose_items[0];
            assert!(item.report.is_some() || item.error.is_some());
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
