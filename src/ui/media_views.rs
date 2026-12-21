use super::*;
use crate::media::{
    self, AdvisorySeverity, IssueSeverity, MediaBackend, MediaError, MediaProbe, RemuxPlan,
    ScanMode, ScanReport, TargetContainer, compat, ffmpeg::FfmpegBackend, format_bytes,
    format_duration, install,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;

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

const THUMB_CACHE_CAP: usize = 200;
const PREVIEW_CACHE_CAP: usize = 32;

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
    Rename,
    Remux,
    Diagnose,
    Recover,
    Tracks,
}

pub(crate) struct RemuxItem {
    pub path: PathBuf,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub plan: Option<RemuxPlan>,
    pub progress: Option<f32>,
    pub speed: Option<String>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub original_trashed: bool,
}

pub(crate) struct DiagnoseItem {
    pub path: PathBuf,
    pub report: Option<ScanReport>,
    pub error: Option<String>,
    pub scanning: bool,
    pub deep_scanning: bool,
    pub fixing: bool,
    pub progress: Option<f32>,
    pub speed: Option<String>,
    pub status: String,
    pub fixed_output: Option<PathBuf>,
    pub original_trashed: bool,
}

pub(crate) struct TracksItem {
    pub path: PathBuf,
    pub probe: Option<MediaProbe>,
    pub probe_error: Option<String>,
    pub audio: Vec<media::tracks::TrackEntry>,
    pub subtitles: Vec<media::tracks::TrackEntry>,
    pub external_subs: Vec<media::tracks::ExternalSub>,
    pub strip_subtitle_styling: bool,
    pub subtitle_shift_ms: i64,
    pub metadata_strip: media::tracks::MetadataStrip,
    pub progress: Option<f32>,
    pub speed: Option<String>,
    pub status: String,
    pub nearby_subs: Vec<media::tracks::ExternalSub>,
    pub extract_status: Option<String>,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub original_trashed: bool,
}

pub(crate) enum MediaEvent {
    PathsCollected {
        tool: HomeTool,
        paths: Vec<PathBuf>,
        dir_names: HashMap<PathBuf, std::collections::HashSet<String>>,
        dir_subs: HashMap<PathBuf, Vec<PathBuf>>,
    },
    FfmpegDownloaded(Result<install::FfmpegPaths, String>),
    FfmpegDownloadStatus(String),
    RemuxProbed(usize, Result<MediaProbe, String>),
    RemuxProgress(usize, Option<f32>, Option<String>, String),
    RemuxDone(usize, Result<media::RemuxOutcome, MediaError>),
    RemuxBatchFinished,
    DiagnoseProgress(usize, Option<f32>, Option<String>, String),
    DiagnoseScanned(usize, ScanMode, Result<ScanReport, MediaError>),
    DiagnoseFixed(usize, Result<media::FixOutcome, MediaError>),
    DiagnoseBatchFinished,
    RecoverProgress(Option<f32>, String),
    RecoverInspected(PathBuf, media::recover::BrokenAssessment),
    RecoverDone(Result<media::recover::RecoverOutcome, MediaError>),
    TracksProbed(usize, Result<MediaProbe, String>),
    TracksProgress(usize, Option<f32>, Option<String>, String),
    TracksDone(usize, Result<media::tracks::TrackOutcome, MediaError>),
    TracksExtracted(usize, Result<Vec<PathBuf>, MediaError>),
    TracksBatchFinished,
}

#[derive(Default)]
pub(crate) struct MediaState {
    pub ffmpeg_paths: Option<install::FfmpegPaths>,
    pub ffmpeg_checked: bool,
    pub ffmpeg_downloading: bool,
    pub ffmpeg_status: String,
    pub ffmpeg_error: Option<String>,
    pub remux_items: Vec<RemuxItem>,
    pub remux_selected: Option<usize>,
    pub remux_batch_tab: bool,
    pub remux_target: Option<TargetContainer>,
    pub remux_replace: bool,
    pub remux_running: bool,
    pub remux_probing: bool,
    pub remux_active_idx: Option<usize>,
    pub remux_batch_total: usize,
    pub remux_batch_done: usize,
    pub remux_status: String,
    pub diagnose_items: Vec<DiagnoseItem>,
    pub diagnose_selected: Option<usize>,
    pub diagnose_batch_tab: bool,
    pub diagnose_replace: bool,
    pub diagnose_running: bool,
    pub diagnose_active_idx: Option<usize>,
    pub diagnose_status: String,
    pub recover_broken: Option<PathBuf>,
    pub recover_assessment: Option<media::recover::BrokenAssessment>,
    pub recover_reference: Option<PathBuf>,
    pub recover_running: bool,
    pub recover_progress: Option<f32>,
    pub recover_status: String,
    pub recover_outcome: Option<media::recover::RecoverOutcome>,
    pub recover_error: Option<String>,
    pub tracks_items: Vec<TracksItem>,
    pub tracks_selected: Option<usize>,
    pub tracks_batch_tab: bool,
    pub tracks_batch: media::tracks::BatchTrackRules,
    pub tracks_replace: bool,
    pub tracks_running: bool,
    pub tracks_probing: bool,
    pub tracks_active_idx: Option<usize>,
    pub tracks_batch_total: usize,
    pub tracks_batch_done: usize,
    pub tracks_status: String,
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

const THUMB_QUEUE_CAP: usize = 32;

impl MediaState {
    pub fn target(&self) -> TargetContainer {
        self.remux_target.unwrap_or(TargetContainer::Mp4)
    }

    pub fn has_running_mutating_job(&self) -> bool {
        self.ffmpeg_downloading
            || self.remux_running
            || self.diagnose_running
            || self.recover_running
            || self.tracks_running
    }

    pub fn is_busy(&self) -> bool {
        self.loading_paths
            || self.ffmpeg_downloading
            || self.remux_running
            || self.remux_probing
            || self.diagnose_running
            || self.recover_running
            || self.tracks_running
            || self.tracks_probing
    }

    fn spawn_job_channel(&mut self) -> (u64, mpsc::Sender<(u64, MediaEvent)>, Arc<AtomicBool>) {
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        let id = self.next_job_id;
        self.active_job_id = id;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.cancel = Arc::new(AtomicBool::new(false));
        (id, tx, self.cancel.clone())
    }

    fn insert_thumb(&mut self, path: PathBuf, state: ThumbState) {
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

    fn clear_thumb_queue(&mut self) {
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
            self.ffmpeg_paths = install::discover_ffmpeg(data_dir);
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
            let workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 4))
                .unwrap_or(3);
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
                loop {
                    let next = {
                        let Ok(mut guard) = worker_slot.0.lock() else {
                            break;
                        };
                        while guard.is_none() {
                            match worker_slot.1.wait(guard) {
                                Ok(g) => guard = g,
                                Err(_) => return,
                            }
                        }
                        guard.take()
                    };
                    let Some((p, dur)) = next else {
                        continue;
                    };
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

    fn prune_dir_entries_cache(&mut self) {
        let mut keep = std::collections::HashSet::new();
        for p in self
            .remux_items
            .iter()
            .map(|i| &i.path)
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
}

fn collect_video_paths_and_dirs(
    inputs: Vec<PathBuf>,
    scan_subs: bool,
    cancel: &AtomicBool,
) -> CollectedPaths {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut parents = std::collections::HashSet::new();
    for p in inputs {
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

fn run_parallel_pool<T: Send, F: Fn(T) + Sync>(items: Vec<T>, cancel: &AtomicBool, f: F) {
    if items.is_empty() {
        return;
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(3)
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
        self.status = "Loading selected videos...".into();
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

    fn enqueue_path_load(&mut self, tool: HomeTool, paths: Vec<PathBuf>, ctx: &Context) {
        if paths.is_empty() {
            return;
        }
        self.media.ensure_ffmpeg_checked(&self.data);
        if self.media.has_running_mutating_job() {
            let msg = tr(ctx, "Wait for the current task to finish first.").to_owned();
            match tool {
                HomeTool::Remux => self.media.remux_status = msg,
                HomeTool::Diagnose => self.media.diagnose_status = msg,
                HomeTool::Recover => self.media.recover_status = msg,
                HomeTool::Tracks => self.media.tracks_status = msg,
                HomeTool::Rename => {}
            }
            return;
        }
        if self.media.loading_paths || self.media.remux_probing || self.media.tracks_probing {
            let same_tool = match &self.media.pending_paths {
                Some((t, _)) => *t == tool,
                None => {
                    (self.media.remux_probing && tool == HomeTool::Remux)
                        || (self.media.tracks_probing && tool == HomeTool::Tracks)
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
                let msg = tr(ctx, "Wait for the current task to finish first.").to_owned();
                match tool {
                    HomeTool::Remux => self.media.remux_status = msg,
                    HomeTool::Diagnose => self.media.diagnose_status = msg,
                    HomeTool::Recover => self.media.recover_status = msg,
                    HomeTool::Tracks => self.media.tracks_status = msg,
                    HomeTool::Rename => {}
                }
            }
            return;
        }
        self.home_tool = tool;
        self.media.loading_paths = true;
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        let repaint = ctx.clone();
        let scan_subs = tool == HomeTool::Tracks;
        std::thread::spawn(move || {
            let (collected, dir_names, dir_subs) =
                collect_video_paths_and_dirs(paths, scan_subs, &cancel);
            let _ = tx.send((
                job_id,
                MediaEvent::PathsCollected {
                    tool,
                    paths: collected,
                    dir_names,
                    dir_subs,
                },
            ));
            repaint.request_repaint();
        });
    }

    pub(crate) fn load_files_for_remux(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Remux, paths, ctx);
    }

    pub(crate) fn load_files_for_diagnose(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Diagnose, paths, ctx);
    }

    pub(crate) fn load_files_for_tracks(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.enqueue_path_load(HomeTool::Tracks, paths, ctx);
    }

    fn finish_collect_remux(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        if collected.is_empty() {
            return;
        }
        let mut added_indices = Vec::new();
        let mut existing: std::collections::HashSet<String> = self
            .media
            .remux_items
            .iter()
            .map(|i| engine::key(&i.path))
            .collect();
        let mut new_paths = Vec::new();
        for p in collected {
            let k = engine::key(&p);
            if existing.insert(k) {
                let idx = self.media.remux_items.len();
                self.media.remux_items.push(RemuxItem {
                    path: p.clone(),
                    probe: None,
                    probe_error: None,
                    plan: None,
                    progress: None,
                    speed: None,
                    status: tr(ctx, "Queued").into(),
                    done: false,
                    failed: false,
                    output_path: None,
                    original_trashed: false,
                });
                added_indices.push(idx);
                new_paths.push(p);
            }
        }
        if added_indices.is_empty() {
            return;
        }
        if self.media.remux_selected.is_none() {
            self.media.remux_selected = added_indices.first().copied();
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            self.media.remux_status = tr(ctx, "Download FFmpeg to check and convert files.").into();
            return;
        };
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.remux_probing = true;
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let tx_mu = std::sync::Mutex::new(tx);
            let work: Vec<_> = added_indices.into_iter().zip(new_paths).collect();
            run_parallel_pool(work, &cancel, |(idx, p)| {
                let res = backend
                    .probe_with_cancel(&p, &cancel)
                    .map_err(|e| e.message().to_owned());
                if let Ok(t) = tx_mu.lock() {
                    let _ = t.send((job_id, MediaEvent::RemuxProbed(idx, res)));
                }
                repaint.request_repaint();
            });
            if let Ok(t) = tx_mu.into_inner() {
                let _ = t.send((job_id, MediaEvent::RemuxBatchFinished));
            }
            repaint.request_repaint();
        });
    }

    fn finish_collect_diagnose(&mut self, collected: Vec<PathBuf>, ctx: &Context) {
        if collected.is_empty() {
            return;
        }
        let mut added = Vec::new();
        let mut existing: std::collections::HashSet<String> = self
            .media
            .diagnose_items
            .iter()
            .map(|i| engine::key(&i.path))
            .collect();
        for p in collected {
            let k = engine::key(&p);
            if existing.insert(k) {
                let idx = self.media.diagnose_items.len();
                self.media.diagnose_items.push(DiagnoseItem {
                    path: p.clone(),
                    report: None,
                    error: None,
                    scanning: true,
                    deep_scanning: false,
                    fixing: false,
                    progress: None,
                    speed: None,
                    status: tr(ctx, "Queued").into(),
                    fixed_output: None,
                    original_trashed: false,
                });
                added.push((idx, p));
            }
        }
        if added.is_empty() {
            return;
        }
        if self.media.diagnose_selected.is_none() {
            self.media.diagnose_selected = added.first().map(|(i, _)| *i);
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            for (idx, _) in &added {
                self.media.diagnose_items[*idx].scanning = false;
            }
            self.media.diagnose_status =
                tr(ctx, "Download FFmpeg to check and convert files.").into();
            return;
        };
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = added.first().map(|(i, _)| *i);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let tx_mu = std::sync::Mutex::new(tx);
            run_parallel_pool(added, &cancel, |(idx, p)| {
                let mut progress_cb = |pr: media::JobProgress| {
                    if let Ok(t) = tx_mu.lock() {
                        let _ = t.send((
                            job_id,
                            MediaEvent::DiagnoseProgress(idx, pr.fraction, pr.speed, pr.status),
                        ));
                    }
                    repaint.request_repaint();
                };
                let res = backend.scan(&p, ScanMode::Quick, &cancel, &mut progress_cb);
                if let Ok(t) = tx_mu.lock() {
                    let _ = t.send((
                        job_id,
                        MediaEvent::DiagnoseScanned(idx, ScanMode::Quick, res),
                    ));
                }
                repaint.request_repaint();
            });
            if let Ok(t) = tx_mu.into_inner() {
                let _ = t.send((job_id, MediaEvent::DiagnoseBatchFinished));
            }
            repaint.request_repaint();
        });
    }

    fn finish_collect_tracks(
        &mut self,
        collected: Vec<PathBuf>,
        dir_subs: &HashMap<PathBuf, Vec<PathBuf>>,
        ctx: &Context,
    ) {
        if collected.is_empty() {
            return;
        }
        let mut added_indices = Vec::new();
        let mut existing: std::collections::HashSet<String> = self
            .media
            .tracks_items
            .iter()
            .map(|i| engine::key(&i.path))
            .collect();
        let mut new_paths = Vec::new();
        for p in collected {
            let k = engine::key(&p);
            if existing.insert(k) {
                let idx = self.media.tracks_items.len();
                let nearby_subs = p
                    .parent()
                    .and_then(|par| dir_subs.get(par))
                    .map(|list| media::tracks::find_matching_external_subs_in_list(&p, list))
                    .unwrap_or_default();
                self.media.tracks_items.push(TracksItem {
                    path: p.clone(),
                    probe: None,
                    probe_error: None,
                    audio: Vec::new(),
                    subtitles: Vec::new(),
                    external_subs: Vec::new(),
                    nearby_subs,
                    strip_subtitle_styling: self.media.tracks_batch.strip_subtitle_styling,
                    subtitle_shift_ms: self.media.tracks_batch.subtitle_shift_ms,
                    metadata_strip: self.media.tracks_batch.metadata_strip,
                    progress: None,
                    speed: None,
                    status: tr(ctx, "Queued").into(),
                    extract_status: None,
                    done: false,
                    failed: false,
                    output_path: None,
                    original_trashed: false,
                });
                added_indices.push(idx);
                new_paths.push(p);
            }
        }
        if added_indices.is_empty() {
            return;
        }
        if self.media.tracks_selected.is_none() {
            self.media.tracks_selected = added_indices.first().copied();
        }
        let Some(ff_paths) = self.media.ffmpeg_paths.clone() else {
            self.media.tracks_status =
                tr(ctx, "Download FFmpeg to manage audio and subtitles.").into();
            return;
        };
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.tracks_probing = true;
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let tx_mu = std::sync::Mutex::new(tx);
            let work: Vec<_> = added_indices.into_iter().zip(new_paths).collect();
            run_parallel_pool(work, &cancel, |(idx, p)| {
                let res = backend
                    .probe_with_cancel(&p, &cancel)
                    .map_err(|e| e.message().to_owned());
                if let Ok(t) = tx_mu.lock() {
                    let _ = t.send((job_id, MediaEvent::TracksProbed(idx, res)));
                }
                repaint.request_repaint();
            });
            if let Ok(t) = tx_mu.into_inner() {
                let _ = t.send((job_id, MediaEvent::TracksBatchFinished));
            }
            repaint.request_repaint();
        });
    }

    fn start_ffmpeg_download(&mut self, ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.ffmpeg_downloading = true;
        self.media.ffmpeg_error = None;
        self.media.ffmpeg_status = tr(ctx, "Starting download…").into();
        let data = self.data.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let mut status_cb = |msg: &str| {
                let _ = tx.send((job_id, MediaEvent::FfmpegDownloadStatus(msg.to_owned())));
                repaint.request_repaint();
            };
            let res = install::download_ffmpeg(&data, &cancel, &mut status_cb);
            let _ = tx.send((job_id, MediaEvent::FfmpegDownloaded(res)));
            repaint.request_repaint();
        });
    }

    fn start_remux_jobs(&mut self, only_idx: Option<usize>, ctx: &Context) {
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
                if only_idx.is_some_and(|target| target != idx) || item.done {
                    return None;
                }
                let plan = item.plan.clone()?;
                if plan.blocked {
                    return None;
                }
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
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.remux_running = true;
        self.media.remux_batch_total = jobs.len();
        self.media.remux_batch_done = 0;
        self.media.remux_active_idx = jobs.first().map(|(i, _)| *i);
        self.media.remux_status.clear();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, req) in jobs {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut cb = |pr: media::JobProgress| {
                    let _ = tx.send((
                        job_id,
                        MediaEvent::RemuxProgress(idx, pr.fraction, pr.speed, pr.status),
                    ));
                    repaint.request_repaint();
                };
                let res = backend.remux(&req, &cancel, &mut cb);
                let _ = tx.send((job_id, MediaEvent::RemuxDone(idx, res)));
                repaint.request_repaint();
            }
            let _ = tx.send((job_id, MediaEvent::RemuxBatchFinished));
            repaint.request_repaint();
        });
    }

    fn start_deep_scan(&mut self, idx: usize, ctx: &Context) {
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
        self.media.diagnose_items[idx].status = tr(ctx, "Deep scanning…").into();
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = Some(idx);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let mut cb = |pr: media::JobProgress| {
                let _ = tx.send((
                    job_id,
                    MediaEvent::DiagnoseProgress(idx, pr.fraction, pr.speed, pr.status),
                ));
                repaint.request_repaint();
            };
            let res = backend.scan(&path, ScanMode::Deep, &cancel, &mut cb);
            let _ = tx.send((
                job_id,
                MediaEvent::DiagnoseScanned(idx, ScanMode::Deep, res),
            ));
            let _ = tx.send((job_id, MediaEvent::DiagnoseBatchFinished));
            repaint.request_repaint();
        });
    }

    fn start_fix_items(&mut self, indices: Vec<usize>, ctx: &Context) {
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
            self.media.diagnose_items[*idx].fixing = true;
            self.media.diagnose_items[*idx].progress = Some(0.0);
            self.media.diagnose_items[*idx].status = tr(ctx, "Fixing…").into();
        }
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.diagnose_running = true;
        self.media.diagnose_active_idx = Some(jobs[0].0);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, req) in jobs {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut cb = |pr: media::JobProgress| {
                    let _ = tx.send((
                        job_id,
                        MediaEvent::DiagnoseProgress(idx, pr.fraction, pr.speed, pr.status),
                    ));
                    repaint.request_repaint();
                };
                let res = backend.fix(&req, &cancel, &mut cb);
                let _ = tx.send((job_id, MediaEvent::DiagnoseFixed(idx, res)));
                repaint.request_repaint();
            }
            let _ = tx.send((job_id, MediaEvent::DiagnoseBatchFinished));
            repaint.request_repaint();
        });
    }

    pub(crate) fn set_recover_broken(&mut self, path: PathBuf, ctx: &Context) {
        self.media.ensure_ffmpeg_checked(&self.data);
        if self.media.has_running_mutating_job()
            || self.media.remux_probing
            || self.media.tracks_probing
        {
            self.media.recover_status =
                tr(ctx, "Wait for the current task to finish first.").into();
            return;
        }
        self.home_tool = HomeTool::Recover;
        self.media.recover_assessment = None;
        self.media.recover_broken = Some(path.clone());
        self.media.recover_outcome = None;
        self.media.recover_error = None;
        self.media.recover_status = tr(ctx, "Checking file…").into();
        self.media.loading_paths = true;
        let (job_id, tx, _cancel) = self.media.spawn_job_channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let assessment = media::recover::inspect_broken(&path);
            let _ = tx.send((job_id, MediaEvent::RecoverInspected(path, assessment)));
            repaint.request_repaint();
        });
    }

    fn start_recover_video(&mut self, ctx: &Context) {
        if self.media.is_busy() {
            return;
        }
        let Some(broken) = self.media.recover_broken.clone() else {
            return;
        };
        let reference = self.media.recover_reference.clone();
        let ff_paths = self.media.ffmpeg_paths.clone();
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.recover_running = true;
        self.media.recover_progress = Some(0.0);
        self.media.recover_error = None;
        self.media.recover_outcome = None;
        self.media.recover_status = tr(ctx, "Recovering video…").into();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let mut progress_cb = |pr: media::recover::RecoverProgress| {
                let _ = tx.send((job_id, MediaEvent::RecoverProgress(pr.fraction, pr.status)));
                repaint.request_repaint();
            };
            let res = media::recover::recover_video(
                reference.as_deref(),
                &broken,
                ff_paths.as_ref(),
                &cancel,
                &mut progress_cb,
            );
            let _ = tx.send((job_id, MediaEvent::RecoverDone(res)));
            repaint.request_repaint();
        });
    }

    fn apply_tracks_batch_rules(&mut self) {
        let rules = self.media.tracks_batch.clone();
        for item in &mut self.media.tracks_items {
            if item.probe.is_none() {
                continue;
            }
            media::tracks::apply_batch_rules_with_nearby(
                &mut item.audio,
                &mut item.subtitles,
                &mut item.external_subs,
                &rules,
                &item.nearby_subs,
            );
            item.strip_subtitle_styling = rules.strip_subtitle_styling;
            item.subtitle_shift_ms = rules.subtitle_shift_ms;
            item.metadata_strip = rules.metadata_strip;
        }
    }

    fn start_tracks_jobs(&mut self, only_idx: Option<usize>, ctx: &Context) {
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
            .filter(|(idx, _)| only_idx.is_none_or(|target| *idx == target))
            .filter_map(|(idx, item)| {
                // A file already replaced in place no longer matches its old probe: its
                // stream numbers changed, so editing it again would map the wrong tracks.
                if item.done
                    && item
                        .output_path
                        .as_ref()
                        .is_some_and(|o| engine::key(o) == engine::key(&item.path))
                {
                    return None;
                }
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
                        metadata_strip: item.metadata_strip,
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
                it.speed = None;
                it.status = tr(ctx, "Queued").into();
            }
        }
        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.tracks_running = true;
        self.media.tracks_batch_total = jobs.len();
        self.media.tracks_batch_done = 0;
        self.media.tracks_active_idx = None;
        self.media.tracks_status.clear();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            for (idx, plan) in jobs {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = tx.send((
                        job_id,
                        MediaEvent::TracksDone(idx, Err(MediaError::Canceled)),
                    ));
                    repaint.request_repaint();
                    break;
                }
                let tx_p = tx.clone();
                let rp = repaint.clone();
                let mut cb = |pr: media::JobProgress| {
                    let _ = tx_p.send((
                        job_id,
                        MediaEvent::TracksProgress(idx, pr.fraction, pr.speed, pr.status),
                    ));
                    rp.request_repaint();
                };
                let res = media::tracks::apply_tracks(&backend, &plan, &cancel, &mut cb);
                let _ = tx.send((job_id, MediaEvent::TracksDone(idx, res)));
                repaint.request_repaint();
            }
            let _ = tx.send((job_id, MediaEvent::TracksBatchFinished));
            repaint.request_repaint();
        });
    }

    fn start_extract_subs(&mut self, idx: usize, ctx: &Context) {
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
        item.extract_status = Some(tr(ctx, "Extracting…").into());

        let (job_id, tx, cancel) = self.media.spawn_job_channel();
        self.media.tracks_running = true;
        self.media.tracks_active_idx = Some(idx);
        self.media.tracks_batch_total = 1;
        self.media.tracks_batch_done = 0;
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = FfmpegBackend::new(ff_paths);
            let tx_p = tx.clone();
            let rp = repaint.clone();
            let mut cb = |pr: media::JobProgress| {
                let _ = tx_p.send((
                    job_id,
                    MediaEvent::TracksProgress(idx, pr.fraction, pr.speed, pr.status),
                ));
                rp.request_repaint();
            };
            let res = media::tracks::extract_subtitles(
                &backend,
                &source,
                &subs,
                strip_styling,
                shift_ms,
                &cancel,
                &mut cb,
            );
            let _ = tx.send((job_id, MediaEvent::TracksExtracted(idx, res)));
            let _ = tx.send((job_id, MediaEvent::TracksBatchFinished));
            repaint.request_repaint();
        });
    }

    pub(crate) fn poll_media(&mut self, ctx: &Context) {
        self.media.ensure_ffmpeg_checked(&self.data);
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
                } => {
                    self.media.loading_paths = false;
                    self.media.rx = None;
                    self.media.dir_entries_cache.extend(dir_names);
                    match tool {
                        HomeTool::Remux => self.finish_collect_remux(paths, ctx),
                        HomeTool::Diagnose => self.finish_collect_diagnose(paths, ctx),
                        HomeTool::Tracks => self.finish_collect_tracks(paths, &dir_subs, ctx),
                        _ => {}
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
                            self.media.ffmpeg_status = tr(ctx, "FFmpeg ready.").into();
                            let remux_unprobed: Vec<PathBuf> = self
                                .media
                                .remux_items
                                .iter()
                                .filter(|i| i.probe.is_none())
                                .map(|i| i.path.clone())
                                .collect();
                            if !remux_unprobed.is_empty() && self.home_tool == HomeTool::Remux {
                                self.media.remux_items.retain(|i| i.probe.is_some());
                                self.load_files_for_remux(remux_unprobed, ctx);
                            }
                            let tracks_unprobed: Vec<PathBuf> = self
                                .media
                                .tracks_items
                                .iter()
                                .filter(|i| i.probe.is_none())
                                .map(|i| i.path.clone())
                                .collect();
                            if !tracks_unprobed.is_empty() && self.home_tool == HomeTool::Tracks {
                                self.media.tracks_items.retain(|i| i.probe.is_some());
                                self.load_files_for_tracks(tracks_unprobed, ctx);
                            }
                        }
                        Err(e) => {
                            self.media.ffmpeg_error = Some(e);
                            self.media.ffmpeg_status.clear();
                        }
                    }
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
                                let mut reserved = self
                                    .media
                                    .dir_entries_cache
                                    .get(&parent)
                                    .cloned()
                                    .unwrap_or_default();
                                item.plan = Some(compat::plan_remux_with_reserved(
                                    &probe,
                                    target,
                                    &item.path,
                                    replace,
                                    &mut reserved,
                                ));
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = tr(ctx, "Ready").into();
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = tr(ctx, "Error").into();
                                item.failed = true;
                            }
                        }
                    }
                }
                MediaEvent::RemuxProgress(idx, frac, speed, status) => {
                    self.media.remux_active_idx = Some(idx);
                    if let Some(item) = self.media.remux_items.get_mut(idx) {
                        item.progress = frac;
                        item.speed = speed;
                        item.status = status;
                    }
                }
                MediaEvent::RemuxDone(idx, res) => {
                    if self.media.remux_running {
                        self.media.remux_batch_done = self.media.remux_batch_done.saturating_add(1);
                    }
                    if let Some(item) = self.media.remux_items.get_mut(idx) {
                        item.progress = None;
                        item.speed = None;
                        match res {
                            Ok(outcome) => {
                                item.done = true;
                                item.failed = false;
                                item.output_path = Some(outcome.output_path);
                                item.original_trashed = outcome.original_trashed;
                                item.status = outcome
                                    .trash_warning
                                    .unwrap_or_else(|| tr(ctx, "Done").into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = tr(ctx, "Canceled").into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                }
                MediaEvent::RemuxBatchFinished => {
                    self.media.remux_running = false;
                    self.media.remux_probing = false;
                    self.media.remux_active_idx = None;
                    self.media.rx = None;
                    self.media.recompute_remux_plans();
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.remux_status = tr(ctx, "Canceled").into();
                    } else {
                        self.media.remux_status.clear();
                    }
                }
                MediaEvent::DiagnoseProgress(idx, frac, speed, status) => {
                    self.media.diagnose_active_idx = Some(idx);
                    if let Some(item) = self.media.diagnose_items.get_mut(idx) {
                        item.progress = frac;
                        item.speed = speed;
                        item.status = status;
                    }
                }
                MediaEvent::DiagnoseScanned(idx, mode, res) => {
                    if let Some(item) = self.media.diagnose_items.get_mut(idx) {
                        item.scanning = false;
                        item.deep_scanning = false;
                        item.progress = None;
                        item.speed = None;
                        match res {
                            Ok(report) => {
                                let label = if report.has_errors() {
                                    tr(ctx, "Damaged")
                                } else if report.has_fixable_issues() {
                                    tr(ctx, "Fixable")
                                } else if report.has_warnings() {
                                    tr(ctx, "Warning")
                                } else if mode == ScanMode::Deep {
                                    tr(ctx, "Healthy (deep)")
                                } else {
                                    tr(ctx, "Healthy")
                                };
                                item.status = label.into();
                                item.error = None;
                                item.report = Some(report);
                            }
                            Err(MediaError::Canceled) => {
                                item.status = tr(ctx, "Canceled").into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.error = Some(e);
                                item.status = tr(ctx, "Error").into();
                            }
                        }
                    }
                }
                MediaEvent::DiagnoseFixed(idx, res) => {
                    if let Some(item) = self.media.diagnose_items.get_mut(idx) {
                        item.fixing = false;
                        item.progress = None;
                        item.speed = None;
                        match res {
                            Ok(out) => {
                                item.fixed_output = Some(out.output_path);
                                item.original_trashed = out.original_trashed;
                                item.status =
                                    out.trash_warning.unwrap_or_else(|| tr(ctx, "Fixed").into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = tr(ctx, "Canceled").into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.error = Some(e);
                                item.status = tr(ctx, "Fix failed").into();
                            }
                        }
                    }
                }
                MediaEvent::DiagnoseBatchFinished => {
                    self.media.diagnose_running = false;
                    self.media.diagnose_active_idx = None;
                    self.media.rx = None;
                }
                MediaEvent::RecoverProgress(frac, s) => {
                    self.media.recover_progress = frac;
                    self.media.recover_status = s;
                }
                MediaEvent::RecoverInspected(path, assessment) => {
                    self.media.loading_paths = false;
                    self.media.rx = None;
                    if self.media.recover_broken.as_deref() == Some(path.as_path()) {
                        self.media.recover_assessment = Some(assessment);
                        self.media.recover_status.clear();
                    }
                }
                MediaEvent::RecoverDone(res) => {
                    self.media.recover_running = false;
                    self.media.recover_progress = None;
                    self.media.rx = None;
                    match res {
                        Ok(outcome) => {
                            self.media.recover_outcome = Some(outcome);
                            self.media.recover_error = None;
                            self.media.recover_status.clear();
                        }
                        Err(MediaError::Canceled) => {
                            self.media.recover_status = tr(ctx, "Canceled").into();
                        }
                        Err(MediaError::Failed(e)) => {
                            self.media.recover_error = Some(e);
                            self.media.recover_status.clear();
                        }
                    }
                }
                MediaEvent::TracksProbed(idx, res) => {
                    let rules = self.media.tracks_batch.clone();
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        match res {
                            Ok(probe) => {
                                let (mut audio, mut subs) =
                                    media::tracks::tracks_from_probe(&probe);
                                let mut ext = Vec::new();
                                if rules.auto_pair_subs
                                    || rules.preferred_audio_lang.is_some()
                                    || rules.preferred_sub_lang.is_some()
                                    || rules.audio_filter != media::tracks::TrackFilter::KeepAll
                                    || rules.sub_filter != media::tracks::TrackFilter::KeepAll
                                {
                                    media::tracks::apply_batch_rules_with_nearby(
                                        &mut audio,
                                        &mut subs,
                                        &mut ext,
                                        &rules,
                                        &item.nearby_subs,
                                    );
                                }
                                item.audio = audio;
                                item.subtitles = subs;
                                item.external_subs = ext;
                                item.probe = Some(probe);
                                item.probe_error = None;
                                item.status = tr(ctx, "Ready").into();
                            }
                            Err(e) => {
                                item.probe_error = Some(e);
                                item.status = tr(ctx, "Error").into();
                                item.failed = true;
                            }
                        }
                    }
                }
                MediaEvent::TracksProgress(idx, frac, speed, status) => {
                    self.media.tracks_active_idx = Some(idx);
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        item.progress = frac;
                        item.speed = speed;
                        item.status = status;
                    }
                }
                MediaEvent::TracksDone(idx, res) => {
                    if self.media.tracks_running {
                        self.media.tracks_batch_done =
                            self.media.tracks_batch_done.saturating_add(1);
                    }
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        item.progress = None;
                        item.speed = None;
                        match res {
                            Ok(outcome) => {
                                item.done = true;
                                item.failed = false;
                                item.output_path = Some(outcome.output_path);
                                item.original_trashed = outcome.original_trashed;
                                item.status = outcome
                                    .trash_warning
                                    .unwrap_or_else(|| tr(ctx, "Done").into());
                            }
                            Err(MediaError::Canceled) => {
                                item.status = tr(ctx, "Canceled").into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                }
                MediaEvent::TracksExtracted(idx, res) => {
                    if let Some(item) = self.media.tracks_items.get_mut(idx) {
                        item.progress = None;
                        item.speed = None;
                        match res {
                            Ok(paths) => {
                                item.extract_status = Some(format!(
                                    "{} {}",
                                    paths.len(),
                                    tr(ctx, "subtitle file(s) saved.")
                                ));
                                item.status = tr(ctx, "Ready").into();
                            }
                            Err(MediaError::Canceled) => {
                                item.extract_status = Some(tr(ctx, "Canceled").into());
                                item.status = tr(ctx, "Canceled").into();
                            }
                            Err(MediaError::Failed(e)) => {
                                item.extract_status = Some(e);
                                item.status = tr(ctx, "Error").into();
                            }
                        }
                    }
                }
                MediaEvent::TracksBatchFinished => {
                    self.media.tracks_running = false;
                    self.media.tracks_probing = false;
                    self.media.tracks_active_idx = None;
                    self.media.rx = None;
                    if self.media.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        self.media.tracks_status = tr(ctx, "Canceled").into();
                    } else {
                        self.media.tracks_status.clear();
                    }
                }
            }
        }
        if disconnected && self.media.active_job_id == active_id {
            self.media.loading_paths = false;
            self.media.ffmpeg_downloading = false;
            self.media.remux_running = false;
            self.media.remux_probing = false;
            self.media.remux_active_idx = None;
            self.media.diagnose_running = false;
            self.media.diagnose_active_idx = None;
            self.media.recover_running = false;
            self.media.tracks_running = false;
            self.media.tracks_probing = false;
            self.media.tracks_active_idx = None;
            self.media.rx = None;
        }
        if !self.media.is_busy()
            && let Some((tool, pending)) = self.media.pending_paths.take()
        {
            self.enqueue_path_load(tool, pending, ctx);
        }
    }

    fn ffmpeg_inline(&mut self, ui: &mut Ui, p: Palette) -> bool {
        if self.media.ffmpeg_paths.is_some() {
            return false;
        }
        let mut cancel = false;
        if self.media.ffmpeg_downloading {
            ui.label(
                RichText::new(&self.media.ffmpeg_status)
                    .size(12.0)
                    .color(p.text),
            );
            ui.add_space(6.);
            if danger_button(
                ui,
                tr(ui.ctx(), "Cancel"),
                Vec2::new(ui.available_width(), 30.),
                true,
            )
            .clicked()
            {
                cancel = true;
            }
        } else {
            ui.add(
                egui::Label::new(
                    RichText::new(tr(
                        ui.ctx(),
                        "FFmpeg is needed to change video formats and scan files. Download a verified copy once.",
                    ))
                    .size(12.0)
                    .color(p.muted),
                )
                .wrap(),
            );
            ui.add_space(8.);
            if primary_button(
                ui,
                tr(ui.ctx(), "Download FFmpeg"),
                Vec2::new(ui.available_width(), 32.),
                p,
                true,
            )
            .clicked()
            {
                self.start_ffmpeg_download(ui.ctx());
            }
        }
        if let Some(err) = &self.media.ffmpeg_error {
            ui.add_space(6.);
            ui.add(
                egui::Label::new(
                    RichText::new(err)
                        .size(11.5)
                        .color(Color32::from_rgb(242, 158, 152)),
                )
                .wrap(),
            );
        }
        ui.add_space(12.);
        panel_divider(ui, p);
        ui.add_space(12.);
        cancel
    }

    pub(super) fn remux_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let avail = ui.available_size();
        let origin = ui.cursor().min;
        let busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();

        let (queue_rect, insp_rect) = split_media_panes(
            ui,
            "remux_split",
            avail,
            origin,
            compact,
            &mut self.media.inspector_width,
            p,
        );

        // --- Left pane: Queue ---
        let allow_thumb = self.smoke.is_none();
        let mut thumb_reqs: Vec<(PathBuf, Option<f64>)> = Vec::new();
        let mut pick_files = false;
        let mut pick_folder = false;
        let mut clear_all = false;
        let mut remove_idx = None;
        let mut select_idx = None;

        ui.scope_builder(egui::UiBuilder::new().max_rect(queue_rect), |ui| {
            let hdr_h = if compact { 28. } else { 32. };
            let (hdr, _) =
                ui.allocate_exact_size(Vec2::new(queue_rect.width(), hdr_h), Sense::hover());
            let title_g = ui.painter().layout_no_wrap(
                tr(ui.ctx(), "Queue").into(),
                FontId::new(
                    if compact { 16. } else { 17. },
                    egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                ),
                p.text,
            );
            let title_w = title_g.size().x;
            ui.painter().galley(
                Pos2::new(hdr.left(), hdr.center().y - title_g.size().y * 0.5),
                title_g,
                p.text,
            );
            let n = self.media.remux_items.len();
            let count_txt = if n == 1 {
                format!("1 {}", tr(ui.ctx(), "file"))
            } else {
                format!("{n} {}", tr(ui.ctx(), "files"))
            };
            ui.painter().text(
                Pos2::new(hdr.left() + title_w + 10., hdr.center().y + 1.),
                Align2::LEFT_CENTER,
                count_txt,
                FontId::proportional(12.),
                p.muted,
            );
            let mut actions = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(hdr)
                    .layout(Layout::right_to_left(egui::Align::Center)),
            );
            actions.spacing_mut().item_spacing.x = 4.;
            if !self.media.remux_items.is_empty()
                && ghost_action(&mut actions, "remux_clear", tr(ui.ctx(), "Clear"), !busy, p)
                    .clicked()
            {
                clear_all = true;
            }
            if ghost_action(
                &mut actions,
                "remux_add_folder",
                tr(ui.ctx(), "+ Folder"),
                !busy,
                p,
            )
            .clicked()
            {
                pick_folder = true;
            }
            if ghost_action(
                &mut actions,
                "remux_add_files",
                tr(ui.ctx(), "+ Files"),
                !busy,
                p,
            )
            .clicked()
            {
                pick_files = true;
            }

            ui.add_space(if compact { 6. } else { 8. });
            panel_divider(ui, p);
            ui.add_space(4.);
            let list_rect = Rect::from_min_max(ui.cursor().min, queue_rect.max);

            if self.media.remux_items.is_empty() {
                squircle::paint_squircle(
                    ui.painter(),
                    list_rect,
                    12.0,
                    Color32::TRANSPARENT,
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
                );
                let resp = ui.interact(
                    list_rect,
                    Id::new("remux_empty_drop"),
                    if busy { Sense::hover() } else { Sense::click() },
                );
                let hov = !busy && resp.hovered();
                if hov {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    squircle::paint_squircle_filled(
                        ui.painter(),
                        list_rect.shrink(1.0),
                        11.0,
                        blend(p.text, p.bg, 0.03),
                    );
                }
                let c = list_rect.center();
                icons::remux_tool(
                    ui.painter(),
                    Pos2::new(c.x, c.y - 20.),
                    if hov { p.accent_ink } else { p.muted },
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 6.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "Drop video files here"),
                    FontId::new(
                        13.5,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ),
                    p.text,
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 24.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "or click to browse"),
                    FontId::proportional(12.),
                    p.muted,
                );
                if !busy && resp.clicked() {
                    pick_files = true;
                }
            } else {
                let selected = self.media.remux_selected;
                let inner = list_rect.shrink2(Vec2::new(4., 4.));
                let row_h = if compact { 48. } else { 54. };
                let thumb_w = if compact { 48. } else { 56. };
                let thumb_h = if compact { 27. } else { 32. };
                let row_count = self.media.remux_items.len();
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    egui::ScrollArea::vertical()
                        .id_salt("remux_queue_scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show_rows(ui, row_h, row_count, |ui, range| {
                            let rw = (ui.available_width() - 10.).max(120.);
                            for i in range {
                                let item = &self.media.remux_items[i];
                                let is_sel = selected == Some(i);
                                let (row_rect, resp) =
                                    ui.allocate_exact_size(Vec2::new(rw, row_h), Sense::click());
                                let hov = resp.hovered();
                                if hov {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if is_sel {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        p.button,
                                    );
                                    let pill = Rect::from_center_size(
                                        Pos2::new(row_rect.left() + 4.5, row_rect.center().y),
                                        Vec2::new(3.0, 20.0),
                                    );
                                    ui.painter().rect_filled(pill, 1.5, p.accent_control);
                                } else if hov {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        blend(p.text, p.input, 0.04),
                                    );
                                }
                                if resp.clicked() {
                                    select_idx = Some(i);
                                }
                                let thumb_rect = Rect::from_center_size(
                                    Pos2::new(
                                        row_rect.left() + 12. + thumb_w * 0.5,
                                        row_rect.center().y,
                                    ),
                                    Vec2::new(thumb_w, thumb_h),
                                );
                                let tex = match self.media.thumbs.get(&item.path) {
                                    Some(ThumbState::Ready(h)) => Some(h),
                                    _ => None,
                                };
                                paint_thumb(ui, thumb_rect, tex, p, 5.0, true);
                                if allow_thumb
                                    && ui.clip_rect().intersects(row_rect)
                                    && !self.media.thumbs.contains_key(&item.path)
                                {
                                    thumb_reqs.push((
                                        item.path.clone(),
                                        item.probe.as_ref().and_then(|pr| pr.duration_secs),
                                    ));
                                }
                                let text_x = thumb_rect.right() + 10.;
                                let show_rm = !busy && (hov || is_sel);
                                let status_right = row_rect.right() - 36.;
                                let st_color = if item.failed {
                                    Color32::from_rgb(242, 158, 152)
                                } else if item.done {
                                    p.accent_ink
                                } else {
                                    p.muted
                                };
                                let status_font = FontId::proportional(11.5);
                                let pct_txt = item.progress.map(|frac| {
                                    if frac >= 0.995
                                        || item.status.to_ascii_lowercase().contains("verify")
                                    {
                                        tr(ui.ctx(), "Verifying…").to_owned()
                                    } else {
                                        format!("{}%", (frac.clamp(0.0, 1.0) * 100.).round() as u32)
                                    }
                                });
                                let bw = 64.;
                                let st_w = if let Some(pt) = &pct_txt {
                                    let pw = ui
                                        .painter()
                                        .layout_no_wrap(
                                            pt.clone(),
                                            status_font.clone(),
                                            p.accent_ink,
                                        )
                                        .size()
                                        .x;
                                    bw + 8. + pw
                                } else {
                                    ui.painter()
                                        .layout_no_wrap(
                                            item.status.clone(),
                                            status_font.clone(),
                                            st_color,
                                        )
                                        .size()
                                        .x
                                        .min((row_rect.width() * 0.42).max(100.))
                                };
                                let right_reserve = st_w + 54.;
                                let max_text_w =
                                    (row_rect.right() - right_reserve - text_x).max(40.);
                                let name =
                                    item.path.file_name().unwrap_or_default().to_string_lossy();
                                paint_truncated_text(
                                    ui.painter(),
                                    Pos2::new(text_x, row_rect.center().y - 8.),
                                    max_text_w,
                                    &name,
                                    FontId::new(
                                        13.,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ),
                                    p.text,
                                );
                                let sub = item
                                    .probe
                                    .as_ref()
                                    .map_or_else(String::new, |probe| probe.row_meta());
                                if !sub.is_empty() {
                                    paint_truncated_text(
                                        ui.painter(),
                                        Pos2::new(text_x, row_rect.center().y + 9.),
                                        max_text_w,
                                        &sub,
                                        FontId::proportional(11.5),
                                        p.muted,
                                    );
                                }
                                if let (Some(frac), Some(pt)) = (item.progress, &pct_txt) {
                                    let bar_r = Rect::from_center_size(
                                        Pos2::new(status_right - bw * 0.5, row_rect.center().y),
                                        Vec2::new(bw, 5.),
                                    );
                                    ui.painter().rect_filled(bar_r, 2.5, p.button);
                                    let fw = bar_r.width() * frac.clamp(0.0, 1.0);
                                    if fw > 0.5 {
                                        ui.painter().rect_filled(
                                            Rect::from_min_size(
                                                bar_r.min,
                                                Vec2::new(fw, bar_r.height()),
                                            ),
                                            2.5,
                                            p.accent_control,
                                        );
                                    }
                                    ui.painter().text(
                                        Pos2::new(bar_r.left() - 8., row_rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        pt,
                                        FontId::new(
                                            11.5,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ),
                                        p.accent_ink,
                                    );
                                } else {
                                    let st_clip = Rect::from_min_max(
                                        Pos2::new(status_right - st_w - 2., row_rect.top()),
                                        Pos2::new(status_right + 1., row_rect.bottom()),
                                    );
                                    ui.painter().with_clip_rect(st_clip).text(
                                        Pos2::new(status_right, row_rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        &item.status,
                                        status_font,
                                        st_color,
                                    );
                                }
                                if show_rm {
                                    let rm_r = Rect::from_center_size(
                                        Pos2::new(row_rect.right() - 18., row_rect.center().y),
                                        Vec2::splat(22.),
                                    );
                                    let rm =
                                        ui.interact(rm_r, Id::new(("remux_rm", i)), Sense::click());
                                    if rm.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        squircle::paint_squircle_filled(
                                            ui.painter(),
                                            rm_r,
                                            6.0,
                                            blend(p.text, p.input, 0.08),
                                        );
                                    }
                                    icons::close(
                                        ui.painter(),
                                        rm_r.center(),
                                        4.0,
                                        1.4,
                                        if rm.hovered() { p.text } else { p.muted },
                                    );
                                    if rm.clicked() {
                                        remove_idx = Some(i);
                                    }
                                }
                            }
                        });
                });
            }
        });

        // --- Right pane: Output Inspector ---
        let mut cancel_clicked = false;
        let mut start_remux_idx: Option<usize> = None;
        let mut start_remux_all = false;
        let runnable_count = self
            .media
            .remux_items
            .iter()
            .filter(|i| !i.done && i.plan.as_ref().is_some_and(|pl| !pl.blocked))
            .count();
        let show_remux_tabs = self.media.remux_items.len() > 1;
        let mut remux_batch_tab = show_remux_tabs && self.media.remux_batch_tab;

        let show_idle_status = !self.media.remux_status.is_empty()
            && self.media.remux_status != "Ready"
            && self.media.remux_status != tr(ui.ctx(), "Ready")
            && !self.media.remux_running
            && !self.media.remux_probing;
        let sel = self
            .media
            .remux_selected
            .filter(|&i| i < self.media.remux_items.len());
        let bottom_h = if self.media.remux_running {
            if compact { 82. } else { 90. }
        } else {
            (if compact { 100. } else { 114. }) + if show_idle_status { 20. } else { 0. }
        };
        let insp_top = Rect::from_min_max(
            insp_rect.min,
            Pos2::new(
                insp_rect.right(),
                (insp_rect.bottom() - bottom_h - 4.).max(insp_rect.top()),
            ),
        );
        let insp_bot = Rect::from_min_max(
            Pos2::new(insp_rect.left(), insp_rect.bottom() - bottom_h),
            insp_rect.max,
        );

        let insp_bot_inner = Rect::from_min_max(
            insp_bot.min,
            Pos2::new(
                (insp_bot.right() - 10.).max(insp_bot.left() + 120.),
                insp_bot.bottom(),
            ),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_top), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(insp_top));
            egui::ScrollArea::vertical()
                .id_salt("remux_inspector_scroll")
                .auto_shrink([false, false])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    let content_w = (ui.available_width() - 10.).max(120.);
                    ui.allocate_ui_with_layout(
                        Vec2::new(content_w, 0.),
                        Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 0.;
                            if self.ffmpeg_inline(ui, p) {
                                cancel_clicked = true;
                            }
                            if show_remux_tabs {
                                paint_scope_tabs(
                                    ui,
                                    "remux_tab",
                                    &mut self.media.remux_batch_tab,
                                    compact,
                                    p,
                                );
                                remux_batch_tab = self.media.remux_batch_tab;
                            }
                            if !remux_batch_tab && let Some(idx) = sel {
                                let remux_path = self.media.remux_items[idx].path.clone();
                                let remux_dur = self.media.remux_items[idx]
                                    .probe
                                    .as_ref()
                                    .and_then(|pr| pr.duration_secs);
                                paint_preview_player(
                                    ui,
                                    "remux_prev",
                                    &remux_path,
                                    remux_dur,
                                    &mut self.media,
                                    allow_thumb,
                                    p,
                                );
                                ui.add_space(12.);
                            }
                            ui.label(
                                RichText::new(tr(ui.ctx(), "Output format"))
                                    .font(FontId::new(
                                        12.,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ))
                                    .color(p.muted),
                            );
                            ui.add_space(6.);
                            let current = self.media.target();
                            let ctrl_h = if compact { 28. } else { 34. };
                            let trigger_w = ui.available_width().max(120.);
                            let (trigger_rect, trigger) = ui.allocate_exact_size(
                                Vec2::new(trigger_w, ctrl_h),
                                if busy { Sense::hover() } else { Sense::click() },
                            );
                            let popup_id = egui::Popup::default_response_id(&trigger);
                            let popup_open = !busy && egui::Popup::is_id_open(ui.ctx(), popup_id);
                            let hov = !busy && trigger.hovered();
                            if hov {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let dd_fill = if popup_open {
                                blend(p.accent_fill, p.button, 0.55)
                            } else if hov {
                                blend(p.text, p.button, 0.08)
                            } else {
                                p.button
                            };
                            let dd_border = if popup_open {
                                p.accent_ink
                            } else if hov || (!busy && trigger.has_focus()) {
                                blend(p.accent_ink, p.line, 0.35)
                            } else {
                                p.line
                            };
                            squircle::paint_squircle(
                                ui.painter(),
                                trigger_rect,
                                10.0,
                                dd_fill,
                                Stroke::new(1.0_f32, dd_border),
                            );
                            ui.painter().text(
                                Pos2::new(trigger_rect.left() + 12., trigger_rect.center().y),
                                Align2::LEFT_CENTER,
                                current.label(),
                                FontId::proportional(13.),
                                if busy { p.muted } else { p.text },
                            );
                            icons::chevron_down(
                                ui.painter(),
                                Pos2::new(trigger_rect.right() - 14., trigger_rect.center().y),
                                if popup_open || hov {
                                    p.accent_ink
                                } else {
                                    p.muted
                                },
                            );
                            trigger.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::ComboBox,
                                    !busy,
                                    current.label(),
                                )
                            });
                            let mut target_changed = false;
                            if !busy {
                                egui::Popup::menu(&trigger)
                                    .id(popup_id)
                                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                    .frame(
                                        egui::Frame::new()
                                            .fill(p.surface)
                                            .stroke(Stroke::new(1.0_f32, p.line))
                                            .corner_radius(10)
                                            .inner_margin(6.),
                                    )
                                    .show(|ui| {
                                        const TOP_FORMATS: [TargetContainer; 5] = [
                                            TargetContainer::Mp4,
                                            TargetContainer::Mkv,
                                            TargetContainer::Mov,
                                            TargetContainer::WebM,
                                            TargetContainer::Avi,
                                        ];
                                        const MORE_FORMATS: [TargetContainer; 9] = [
                                            TargetContainer::M4v,
                                            TargetContainer::Flv,
                                            TargetContainer::Wmv,
                                            TargetContainer::Ts,
                                            TargetContainer::M2ts,
                                            TargetContainer::Mpg,
                                            TargetContainer::Ogv,
                                            TargetContainer::ThreeGp,
                                            TargetContainer::Mxf,
                                        ];
                                        let more_id = Id::new("remux_formats_show_more");
                                        let mut expanded = ui
                                            .ctx()
                                            .data(|d| d.get_temp::<bool>(more_id))
                                            .unwrap_or_else(|| MORE_FORMATS.contains(&current));
                                        let popup_w = (trigger_w - 12.).max(140.);
                                        ui.set_width(popup_w);
                                        ui.spacing_mut().item_spacing.y = 2.;
                                        let row_h = if compact { 26. } else { 30. };
                                        let mut picked = false;
                                        let draw_item =
                                            |ui: &mut Ui, tgt: TargetContainer| -> bool {
                                                let selected = tgt == current;
                                                let (row, resp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), row_h),
                                                    Sense::click(),
                                                );
                                                let row_hov = resp.hovered();
                                                if row_hov {
                                                    ui.ctx().set_cursor_icon(
                                                        egui::CursorIcon::PointingHand,
                                                    );
                                                }
                                                if selected || row_hov {
                                                    squircle::paint_squircle_filled(
                                                        ui.painter(),
                                                        row,
                                                        7.0,
                                                        if selected {
                                                            p.selected
                                                        } else {
                                                            blend(p.text, p.surface, 0.06)
                                                        },
                                                    );
                                                }
                                                ui.painter().text(
                                                    Pos2::new(row.left() + 10., row.center().y),
                                                    Align2::LEFT_CENTER,
                                                    tgt.label(),
                                                    FontId::proportional(13.),
                                                    if selected { p.accent_ink } else { p.text },
                                                );
                                                resp.clicked()
                                            };

                                        for tgt in TOP_FORMATS {
                                            if draw_item(ui, tgt) {
                                                if tgt != current {
                                                    self.media.remux_target = Some(tgt);
                                                    target_changed = true;
                                                }
                                                ui.ctx().data_mut(|d| {
                                                    d.insert_temp(
                                                        more_id,
                                                        MORE_FORMATS.contains(&tgt),
                                                    )
                                                });
                                                picked = true;
                                            }
                                        }

                                        let (div_r, _) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 7.),
                                            Sense::hover(),
                                        );
                                        let dy = div_r.center().y.round() + 0.5;
                                        ui.painter().line_segment(
                                            [
                                                Pos2::new(div_r.left() + 6., dy),
                                                Pos2::new(div_r.right() - 6., dy),
                                            ],
                                            Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
                                        );

                                        if !expanded {
                                            let (m_row, m_resp) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), row_h),
                                                Sense::click(),
                                            );
                                            let m_hov = m_resp.hovered();
                                            if m_hov {
                                                ui.ctx().set_cursor_icon(
                                                    egui::CursorIcon::PointingHand,
                                                );
                                                squircle::paint_squircle_filled(
                                                    ui.painter(),
                                                    m_row,
                                                    7.0,
                                                    blend(p.text, p.surface, 0.06),
                                                );
                                            }
                                            ui.painter().text(
                                                Pos2::new(m_row.left() + 10., m_row.center().y),
                                                Align2::LEFT_CENTER,
                                                tr(ui.ctx(), "Show more"),
                                                FontId::proportional(12.5),
                                                if m_hov { p.text } else { p.muted },
                                            );
                                            icons::chevron_down(
                                                ui.painter(),
                                                Pos2::new(m_row.right() - 12., m_row.center().y),
                                                if m_hov { p.text } else { p.muted },
                                            );
                                            if m_resp.clicked() {
                                                expanded = true;
                                                ui.ctx()
                                                    .data_mut(|d| d.insert_temp(more_id, expanded));
                                            }
                                        } else {
                                            egui::ScrollArea::vertical()
                                                .id_salt("remux_more_formats_scroll")
                                                .max_height(210.)
                                                .show(ui, |ui| {
                                                    ui.spacing_mut().item_spacing.y = 2.;
                                                    for tgt in MORE_FORMATS {
                                                        if draw_item(ui, tgt) {
                                                            if tgt != current {
                                                                self.media.remux_target = Some(tgt);
                                                                target_changed = true;
                                                            }
                                                            ui.ctx().data_mut(|d| {
                                                                d.insert_temp(
                                                                    more_id,
                                                                    MORE_FORMATS.contains(&tgt),
                                                                )
                                                            });
                                                            picked = true;
                                                        }
                                                    }
                                                });
                                            let (l_row, l_resp) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), row_h),
                                                Sense::click(),
                                            );
                                            let l_hov = l_resp.hovered();
                                            if l_hov {
                                                ui.ctx().set_cursor_icon(
                                                    egui::CursorIcon::PointingHand,
                                                );
                                                squircle::paint_squircle_filled(
                                                    ui.painter(),
                                                    l_row,
                                                    7.0,
                                                    blend(p.text, p.surface, 0.06),
                                                );
                                            }
                                            ui.painter().text(
                                                Pos2::new(l_row.left() + 10., l_row.center().y),
                                                Align2::LEFT_CENTER,
                                                tr(ui.ctx(), "Show less"),
                                                FontId::proportional(12.5),
                                                if l_hov { p.text } else { p.muted },
                                            );
                                            if l_resp.clicked() {
                                                expanded = false;
                                                ui.ctx()
                                                    .data_mut(|d| d.insert_temp(more_id, expanded));
                                            }
                                        }

                                        if picked {
                                            ui.close();
                                        }
                                    });
                            }
                            if target_changed {
                                self.media.recompute_remux_plans();
                            }

                            if remux_batch_tab {
                                let warnings_count = self
                                    .media
                                    .remux_items
                                    .iter()
                                    .filter(|i| {
                                        i.plan.as_ref().is_some_and(|pl| {
                                            !pl.blocked
                                                && pl.advisories.iter().any(|a| {
                                                    matches!(
                                                        a.severity,
                                                        AdvisorySeverity::Warning
                                                            | AdvisorySeverity::Loss
                                                    )
                                                })
                                        })
                                    })
                                    .count();
                                let blocked_count = self
                                    .media
                                    .remux_items
                                    .iter()
                                    .filter(|i| i.plan.as_ref().is_some_and(|pl| pl.blocked))
                                    .count();
                                let done_count =
                                    self.media.remux_items.iter().filter(|i| i.done).count();
                                ui.add_space(14.);
                                panel_divider(ui, p);
                                ui.add_space(12.);
                                ui.label(
                                    RichText::new(tr(ui.ctx(), "Summary"))
                                        .font(FontId::new(
                                            12.,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ))
                                        .color(p.muted),
                                );
                                ui.add_space(6.);
                                detail_row(
                                    ui,
                                    tr(ui.ctx(), "Total"),
                                    &self.media.remux_items.len().to_string(),
                                    p,
                                );
                                detail_row(
                                    ui,
                                    tr(ui.ctx(), "Ready"),
                                    &runnable_count.to_string(),
                                    p,
                                );
                                if warnings_count > 0 {
                                    detail_row(
                                        ui,
                                        tr(ui.ctx(), "Warnings"),
                                        &warnings_count.to_string(),
                                        p,
                                    );
                                }
                                if blocked_count > 0 {
                                    detail_row(
                                        ui,
                                        tr(ui.ctx(), "Blocked"),
                                        &blocked_count.to_string(),
                                        p,
                                    );
                                }
                                if done_count > 0 {
                                    detail_row(
                                        ui,
                                        tr(ui.ctx(), "Done"),
                                        &done_count.to_string(),
                                        p,
                                    );
                                }
                                ui.add_space(12.);
                                panel_divider(ui, p);
                                ui.add_space(12.);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(tr(
                                            ui.ctx(),
                                            "Converts all ready videos to the selected format.",
                                        ))
                                        .size(12.5)
                                        .color(p.muted),
                                    )
                                    .wrap(),
                                );
                            } else if let Some(idx) = sel {
                                ui.add_space(14.);
                                panel_divider(ui, p);
                                ui.add_space(12.);

                                ui.label(
                                    RichText::new(tr(ui.ctx(), "Details"))
                                        .font(FontId::new(
                                            12.,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ))
                                        .color(p.muted),
                                );
                                ui.add_space(6.);

                                let item = &self.media.remux_items[idx];
                                if let Some(plan) = &item.plan {
                                    let out_name = plan
                                        .output_path
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy();
                                    detail_row(ui, tr(ui.ctx(), "Output"), &out_name, p);
                                }
                                if let Some(probe) = &item.probe {
                                    if let Some(res) = probe.resolution_label() {
                                        detail_row(ui, tr(ui.ctx(), "Video"), &res, p);
                                    }
                                    detail_row(
                                        ui,
                                        tr(ui.ctx(), "Audio"),
                                        &probe.audio_summary(),
                                        p,
                                    );
                                    detail_row(
                                        ui,
                                        tr(ui.ctx(), "Subtitles"),
                                        &probe.subtitle_summary(),
                                        p,
                                    );
                                }
                                if let Some(err) = &item.probe_error {
                                    ui.add_space(10.);
                                    accent_note(ui, Color32::from_rgb(242, 158, 152), None, err, p);
                                }
                                if let Some(plan) = &item.plan
                                    && !plan.advisories.is_empty()
                                {
                                    ui.add_space(14.);
                                    for adv in &plan.advisories {
                                        let bar_color = match adv.severity {
                                            AdvisorySeverity::Loss => {
                                                Color32::from_rgb(242, 158, 152)
                                            }
                                            AdvisorySeverity::Warning => p.accent_ink,
                                            AdvisorySeverity::Info => p.muted,
                                        };
                                        accent_note(ui, bar_color, None, &adv.message, p);
                                        ui.add_space(10.);
                                    }
                                }
                            } else {
                                ui.add_space(12.);
                                panel_divider(ui, p);
                                let rem_h = (insp_top.bottom() - ui.cursor().top() - 12.).max(140.);
                                inspector_empty_state(
                                    ui,
                                    rem_h,
                                    icons::remux_tool,
                                    tr(ui.ctx(), "Select a video to preview its details."),
                                    p,
                                );
                            }
                            ui.add_space(12.);
                        },
                    );
                });
        });

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_bot_inner), |ui| {
            ui.painter().rect_filled(insp_bot, 0.0, p.bg);
            panel_divider(ui, p);
            if self.media.remux_running {
                ui.add_space(8.);
                let total = self.media.remux_batch_total.max(1);
                let cur = (self.media.remux_batch_done + 1).min(total);
                let active = self
                    .media
                    .remux_active_idx
                    .and_then(|i| self.media.remux_items.get(i));
                let frac = active.and_then(|i| i.progress).unwrap_or(0.0);
                let speed = active.and_then(|i| i.speed.as_deref());
                let label = if active.and_then(|i| i.progress).is_some() {
                    let pct = (frac.clamp(0.0, 1.0) * 100.).round() as u32;
                    tr(ui.ctx(), "Converting {current} of {total} · {pct}%")
                        .replace("{current}", &cur.to_string())
                        .replace("{total}", &total.to_string())
                        .replace("{pct}", &pct.to_string())
                } else {
                    tr(ui.ctx(), "Converting {current} of {total}…")
                        .replace("{current}", &cur.to_string())
                        .replace("{total}", &total.to_string())
                };
                media_progress_bar(ui, &label, frac, speed, p);
            } else {
                ui.add_space(10.);
                let prev_replace = self.media.remux_replace;
                ui.add_enabled_ui(!busy, |ui| {
                    toggle_with_caption(
                        ui,
                        "Replace original",
                        "Moves original to Recycle Bin after verifying.",
                        &mut self.media.remux_replace,
                        p,
                    );
                });
                if self.media.remux_replace != prev_replace {
                    self.media.recompute_remux_plans();
                }
                if show_idle_status {
                    ui.add_space(4.);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.media.remux_status)
                                .size(11.)
                                .color(p.muted),
                        )
                        .wrap(),
                    );
                }
            }
            let btn_h = if compact { 32. } else { 36. };
            let btn_y = insp_bot.bottom() - btn_h;
            let btn_rect = Rect::from_min_size(
                Pos2::new(insp_bot_inner.left(), btn_y),
                Vec2::new(insp_bot_inner.width(), btn_h),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect), |ui| {
                if self.media.remux_running || self.media.remux_probing {
                    if danger_button(
                        ui,
                        tr(ui.ctx(), "Cancel"),
                        Vec2::new(btn_rect.width(), btn_h),
                        true,
                    )
                    .clicked()
                    {
                        cancel_clicked = true;
                    }
                } else if remux_batch_tab {
                    let label = if runnable_count == 1 {
                        tr(ui.ctx(), "Convert 1 file").into()
                    } else {
                        tr(ui.ctx(), "Convert {count} files")
                            .replace("{count}", &runnable_count.to_string())
                    };
                    let enabled = has_ff && runnable_count > 0;
                    if primary_button(ui, &label, Vec2::new(btn_rect.width(), btn_h), p, enabled)
                        .clicked()
                        && enabled
                    {
                        start_remux_all = true;
                    }
                } else {
                    let sel_runnable = sel.is_some_and(|i| {
                        !self.media.remux_items[i].done
                            && self.media.remux_items[i]
                                .plan
                                .as_ref()
                                .is_some_and(|pl| !pl.blocked)
                    });
                    let enabled = has_ff && sel_runnable;
                    if primary_button(
                        ui,
                        tr(ui.ctx(), "Convert this file"),
                        Vec2::new(btn_rect.width(), btn_h),
                        p,
                        enabled,
                    )
                    .clicked()
                        && enabled
                    {
                        start_remux_idx = sel;
                    }
                }
            });
        });

        self.media
            .request_thumbs_batch(thumb_reqs, allow_thumb, ui.ctx());

        if cancel_clicked {
            self.cancel_media_job();
        }
        if let Some(i) = select_idx {
            self.media.remux_selected = Some(i);
            self.media.remux_batch_tab = false;
        }
        if let Some(idx) = remove_idx {
            self.media.remux_items.remove(idx);
            self.media.remux_selected = if self.media.remux_items.is_empty() {
                None
            } else {
                self.media
                    .remux_selected
                    .map(|s| s.min(self.media.remux_items.len() - 1))
            };
        }
        if clear_all {
            self.media.remux_items.clear();
            self.media.prune_dir_entries_cache();
            self.media.remux_selected = None;
            self.media.remux_batch_tab = false;
            self.media.clear_thumb_queue();
        }
        if pick_files && let Some(files) = rfd::FileDialog::new().pick_files() {
            self.load_files_for_remux(files, ui.ctx());
        }
        if pick_folder && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.load_files_for_remux(vec![dir], ui.ctx());
        }
        if let Some(idx) = start_remux_idx {
            self.start_remux_jobs(Some(idx), ui.ctx());
        } else if start_remux_all {
            self.start_remux_jobs(None, ui.ctx());
        }
    }

    pub(super) fn diagnose_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let avail = ui.available_size();
        let origin = ui.cursor().min;
        let global_busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();
        let allow_thumb = self.smoke.is_none();
        let mut thumb_reqs: Vec<(PathBuf, Option<f64>)> = Vec::new();
        let mut switch_to_recover: Option<PathBuf> = None;

        let (list_pane, insp_rect) = split_media_panes(
            ui,
            "diagnose_split",
            avail,
            origin,
            compact,
            &mut self.media.inspector_width,
            p,
        );

        let mut pick_files = false;
        let mut pick_folder = false;
        let mut clear_all = false;
        let mut remove_idx = None;
        let mut select_idx = None;
        let mut deep_scan_idx = None;
        let mut fix_idx = None;

        ui.scope_builder(egui::UiBuilder::new().max_rect(list_pane), |ui| {
            let hdr_h = if compact { 28. } else { 32. };
            let (hdr, _) =
                ui.allocate_exact_size(Vec2::new(list_pane.width(), hdr_h), Sense::hover());
            let title_g = ui.painter().layout_no_wrap(
                tr(ui.ctx(), "Videos").into(),
                FontId::new(
                    if compact { 16. } else { 17. },
                    egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                ),
                p.text,
            );
            let title_w = title_g.size().x;
            ui.painter().galley(
                Pos2::new(hdr.left(), hdr.center().y - title_g.size().y * 0.5),
                title_g,
                p.text,
            );
            let n = self.media.diagnose_items.len();
            let count_txt = if n == 1 {
                format!("1 {}", tr(ui.ctx(), "file"))
            } else {
                format!("{n} {}", tr(ui.ctx(), "files"))
            };
            ui.painter().text(
                Pos2::new(hdr.left() + title_w + 10., hdr.center().y + 1.),
                Align2::LEFT_CENTER,
                count_txt,
                FontId::proportional(12.),
                p.muted,
            );
            let mut actions = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(hdr)
                    .layout(Layout::right_to_left(egui::Align::Center)),
            );
            actions.spacing_mut().item_spacing.x = 4.;
            if !self.media.diagnose_items.is_empty()
                && ghost_action(
                    &mut actions,
                    "diag_clear",
                    tr(ui.ctx(), "Clear"),
                    !global_busy,
                    p,
                )
                .clicked()
            {
                clear_all = true;
            }
            if ghost_action(
                &mut actions,
                "diag_add_folder",
                tr(ui.ctx(), "+ Folder"),
                !global_busy,
                p,
            )
            .clicked()
            {
                pick_folder = true;
            }
            if ghost_action(
                &mut actions,
                "diag_add_files",
                tr(ui.ctx(), "+ Files"),
                !global_busy,
                p,
            )
            .clicked()
            {
                pick_files = true;
            }

            ui.add_space(if compact { 6. } else { 8. });
            panel_divider(ui, p);
            ui.add_space(4.);
            let list_rect = Rect::from_min_max(ui.cursor().min, list_pane.max);

            if self.media.diagnose_items.is_empty() {
                squircle::paint_squircle(
                    ui.painter(),
                    list_rect,
                    12.0,
                    Color32::TRANSPARENT,
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
                );
                let resp = ui.interact(
                    list_rect,
                    Id::new("diag_empty_drop"),
                    if global_busy {
                        Sense::hover()
                    } else {
                        Sense::click()
                    },
                );
                let hov = !global_busy && resp.hovered();
                if hov {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    squircle::paint_squircle_filled(
                        ui.painter(),
                        list_rect.shrink(1.0),
                        11.0,
                        blend(p.text, p.bg, 0.03),
                    );
                }
                let c = list_rect.center();
                icons::diagnose_tool(
                    ui.painter(),
                    Pos2::new(c.x, c.y - 20.),
                    if hov { p.accent_ink } else { p.muted },
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 6.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "Drop videos here to scan"),
                    FontId::new(
                        13.5,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ),
                    p.text,
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 24.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "or click to browse"),
                    FontId::proportional(12.),
                    p.muted,
                );
                if !global_busy && resp.clicked() {
                    pick_files = true;
                }
            } else {
                let selected = self.media.diagnose_selected;
                let inner = list_rect.shrink2(Vec2::new(4., 4.));
                let row_h = if compact { 48. } else { 54. };
                let thumb_w = if compact { 48. } else { 56. };
                let thumb_h = if compact { 27. } else { 32. };
                let row_count = self.media.diagnose_items.len();
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    egui::ScrollArea::vertical()
                        .id_salt("diagnose_list_scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show_rows(ui, row_h, row_count, |ui, range| {
                            let rw = (ui.available_width() - 10.).max(120.);
                            for i in range {
                                let item = &self.media.diagnose_items[i];
                                let is_sel = selected == Some(i);
                                let (row_rect, resp) =
                                    ui.allocate_exact_size(Vec2::new(rw, row_h), Sense::click());
                                let hov = resp.hovered();
                                if hov {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if is_sel {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        p.button,
                                    );
                                    let pill = Rect::from_center_size(
                                        Pos2::new(row_rect.left() + 4.5, row_rect.center().y),
                                        Vec2::new(3.0, 20.0),
                                    );
                                    ui.painter().rect_filled(pill, 1.5, p.accent_control);
                                } else if hov {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        blend(p.text, p.input, 0.04),
                                    );
                                }
                                if resp.clicked() || resp.secondary_clicked() {
                                    select_idx = Some(i);
                                }
                                let can_row_deep = !global_busy && has_ff;
                                let can_row_fix = !global_busy && has_ff && item.report.is_some();
                                resp.context_menu(|ui| {
                                    if ui
                                        .add_enabled(
                                            can_row_deep,
                                            egui::Button::new(tr(ui.ctx(), "Deep Scan")),
                                        )
                                        .clicked()
                                    {
                                        deep_scan_idx = Some(i);
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(
                                            can_row_fix,
                                            egui::Button::new(tr(ui.ctx(), "Fix file")),
                                        )
                                        .clicked()
                                    {
                                        fix_idx = Some(i);
                                        ui.close();
                                    }
                                });
                                let thumb_rect = Rect::from_center_size(
                                    Pos2::new(
                                        row_rect.left() + 12. + thumb_w * 0.5,
                                        row_rect.center().y,
                                    ),
                                    Vec2::new(thumb_w, thumb_h),
                                );
                                let tex = match self.media.thumbs.get(&item.path) {
                                    Some(ThumbState::Ready(h)) => Some(h),
                                    _ => None,
                                };
                                paint_thumb(ui, thumb_rect, tex, p, 5.0, true);
                                if allow_thumb
                                    && ui.clip_rect().intersects(row_rect)
                                    && !self.media.thumbs.contains_key(&item.path)
                                {
                                    thumb_reqs.push((
                                        item.path.clone(),
                                        item.report.as_ref().and_then(|r| r.probe.duration_secs),
                                    ));
                                }
                                let text_x = thumb_rect.right() + 10.;
                                let show_rm = !global_busy && (hov || is_sel);
                                let status_right = row_rect.right() - 36.;
                                let st_color = if item.error.is_some()
                                    || item.report.as_ref().is_some_and(|r| r.has_errors())
                                {
                                    Color32::from_rgb(242, 158, 152)
                                } else if item
                                    .report
                                    .as_ref()
                                    .is_some_and(|r| r.has_fixable_issues() || r.has_warnings())
                                {
                                    p.accent_ink
                                } else {
                                    p.muted
                                };
                                let status_font = FontId::proportional(11.5);
                                let st_w = ui
                                    .painter()
                                    .layout_no_wrap(
                                        item.status.clone(),
                                        status_font.clone(),
                                        st_color,
                                    )
                                    .size()
                                    .x
                                    .min((row_rect.width() * 0.42).max(100.));
                                let right_reserve = st_w + 54.;
                                let max_text_w =
                                    (row_rect.right() - right_reserve - text_x).max(40.);
                                let name =
                                    item.path.file_name().unwrap_or_default().to_string_lossy();
                                paint_truncated_text(
                                    ui.painter(),
                                    Pos2::new(text_x, row_rect.center().y - 8.),
                                    max_text_w,
                                    &name,
                                    FontId::new(
                                        13.,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ),
                                    p.text,
                                );
                                let sub = item
                                    .report
                                    .as_ref()
                                    .map_or_else(String::new, |r| r.probe.row_meta());
                                if !sub.is_empty() {
                                    paint_truncated_text(
                                        ui.painter(),
                                        Pos2::new(text_x, row_rect.center().y + 9.),
                                        max_text_w,
                                        &sub,
                                        FontId::proportional(11.5),
                                        p.muted,
                                    );
                                }
                                let st_clip = Rect::from_min_max(
                                    Pos2::new(status_right - st_w - 2., row_rect.top()),
                                    Pos2::new(status_right + 1., row_rect.bottom()),
                                );
                                ui.painter().with_clip_rect(st_clip).text(
                                    Pos2::new(status_right, row_rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    &item.status,
                                    status_font,
                                    st_color,
                                );
                                if show_rm {
                                    let rm_r = Rect::from_center_size(
                                        Pos2::new(row_rect.right() - 18., row_rect.center().y),
                                        Vec2::splat(22.),
                                    );
                                    let rm =
                                        ui.interact(rm_r, Id::new(("diag_rm", i)), Sense::click());
                                    if rm.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        squircle::paint_squircle_filled(
                                            ui.painter(),
                                            rm_r,
                                            6.0,
                                            blend(p.text, p.input, 0.08),
                                        );
                                    }
                                    icons::close(
                                        ui.painter(),
                                        rm_r.center(),
                                        4.0,
                                        1.4,
                                        if rm.hovered() { p.text } else { p.muted },
                                    );
                                    if rm.clicked() {
                                        remove_idx = Some(i);
                                    }
                                }
                            }
                        });
                });
            }
        });

        let fixable: Vec<usize> = self
            .media
            .diagnose_items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.report.as_ref().is_some_and(|r| r.has_fixable_issues()))
            .map(|(idx, _)| idx)
            .collect();

        let mut cancel_clicked = false;
        let mut start_fix_all = false;
        let show_diag_tabs = self.media.diagnose_items.len() > 1;
        let mut diag_batch_tab = show_diag_tabs && self.media.diagnose_batch_tab;
        let sel = self
            .media
            .diagnose_selected
            .filter(|&i| i < self.media.diagnose_items.len());

        let bottom_h = if self.media.diagnose_running {
            if compact { 82. } else { 90. }
        } else if compact {
            100.
        } else {
            114.
        };
        let insp_top = Rect::from_min_max(
            insp_rect.min,
            Pos2::new(
                insp_rect.right(),
                (insp_rect.bottom() - bottom_h - 4.).max(insp_rect.top()),
            ),
        );
        let insp_bot = Rect::from_min_max(
            Pos2::new(insp_rect.left(), insp_rect.bottom() - bottom_h),
            insp_rect.max,
        );
        let insp_bot_inner = Rect::from_min_max(
            insp_bot.min,
            Pos2::new(
                (insp_bot.right() - 10.).max(insp_bot.left() + 120.),
                insp_bot.bottom(),
            ),
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_top), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(insp_top));
            egui::ScrollArea::vertical()
                .id_salt("diagnose_inspector_scroll")
                .auto_shrink([false, false])
                .scroll_bar_visibility(
                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                )
                .show(ui, |ui| {
                    let content_w = (ui.available_width() - 10.).max(120.);
                    ui.allocate_ui_with_layout(
                        Vec2::new(content_w, 0.),
                        Layout::top_down(egui::Align::Min),
                        |ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    if self.ffmpeg_inline(ui, p) {
                        cancel_clicked = true;
                    }
                    if show_diag_tabs {
                        paint_scope_tabs(
                            ui,
                            "diag_tab",
                            &mut self.media.diagnose_batch_tab,
                            compact,
                            p,
                        );
                        diag_batch_tab = self.media.diagnose_batch_tab;
                    }
                    if diag_batch_tab {
                        let healthy_count = self
                            .media
                            .diagnose_items
                            .iter()
                            .filter(|i| {
                                i.error.is_none()
                                    && i.report.as_ref().is_some_and(|r| {
                                        !r.has_fixable_issues()
                                            && !r.has_errors()
                                            && !r.has_warnings()
                                    })
                            })
                            .count();
                        let unfixable_count = self
                            .media
                            .diagnose_items
                            .iter()
                            .filter(|i| {
                                i.error.is_some()
                                    || i.report
                                        .as_ref()
                                        .is_some_and(|r| r.has_errors() && !r.has_fixable_issues())
                            })
                            .count();
                        let fixed_count = self
                            .media
                            .diagnose_items
                            .iter()
                            .filter(|i| i.fixed_output.is_some())
                            .count();
                        ui.label(
                            RichText::new(tr(ui.ctx(), "Summary"))
                                .font(FontId::new(
                                    12.,
                                    egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                ))
                                .color(p.muted),
                        );
                        ui.add_space(6.);
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Total"),
                            &self.media.diagnose_items.len().to_string(),
                            p,
                        );
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Fixable"),
                            &fixable.len().to_string(),
                            p,
                        );
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Healthy"),
                            &healthy_count.to_string(),
                            p,
                        );
                        if unfixable_count > 0 {
                            detail_row(
                                ui,
                                tr(ui.ctx(), "Damaged"),
                                &unfixable_count.to_string(),
                                p,
                            );
                        }
                        if fixed_count > 0 {
                            detail_row(
                                ui,
                                tr(ui.ctx(), "Fixed"),
                                &fixed_count.to_string(),
                                p,
                            );
                        }
                        ui.add_space(12.);
                        panel_divider(ui, p);
                        ui.add_space(12.);
                        ui.add(
                            egui::Label::new(
                                RichText::new(tr(
                                    ui.ctx(),
                                    "Fixes all fixable videos in the list. Healthy files are skipped.",
                                ))
                                .size(12.5)
                                .color(p.muted),
                            )
                            .wrap(),
                        );
                    } else if let Some(idx) = sel {
                        let diag_path = self.media.diagnose_items[idx].path.clone();
                        let diag_dur = self.media.diagnose_items[idx]
                            .report
                            .as_ref()
                            .and_then(|r| r.probe.duration_secs);
                        paint_preview_player(
                            ui,
                            "diag_prev",
                            &diag_path,
                            diag_dur,
                            &mut self.media,
                            allow_thumb,
                            p,
                        );
                        let item = &self.media.diagnose_items[idx];
                        ui.add_space(10.);
                        let name = item.path.file_name().unwrap_or_default().to_string_lossy();
                        ui.add(
                            egui::Label::new(
                                RichText::new(name)
                                    .font(FontId::new(
                                        13.5,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ))
                                    .color(p.text),
                            )
                            .wrap(),
                        );
                        if let Some(report) = &item.report {
                            ui.add_space(8.);
                            detail_row(
                                ui,
                                tr(ui.ctx(), "Format"),
                                &report.probe.container_label(),
                                p,
                            );
                            detail_row(
                                ui,
                                tr(ui.ctx(), "Size"),
                                &format_bytes(report.probe.size_bytes),
                                p,
                            );
                            if let Some(d) = report.probe.duration_secs {
                                detail_row(ui, tr(ui.ctx(), "Length"), &format_duration(d), p);
                            }
                        }

                        ui.add_space(12.);
                        panel_divider(ui, p);
                        ui.add_space(12.);

                        let (hr_row, _) =
                            ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.), Sense::hover());
                        ui.painter().text(
                            Pos2::new(hr_row.left(), hr_row.center().y),
                            Align2::LEFT_CENTER,
                            tr(ui.ctx(), "Health report"),
                            FontId::new(
                                12.,
                                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                            ),
                            p.muted,
                        );
                        if let Some(report) = &item.report {
                            let badge = if report.mode == ScanMode::Deep {
                                tr(ui.ctx(), "Deep Scan")
                            } else {
                                tr(ui.ctx(), "Quick check")
                            };
                            ui.painter().text(
                                Pos2::new(hr_row.right(), hr_row.center().y),
                                Align2::RIGHT_CENTER,
                                badge,
                                FontId::proportional(11.5),
                                p.muted,
                            );
                        }
                        ui.add_space(10.);

                        if let Some(report) = &item.report {
                            if report.issues.is_empty() {
                                let ok_msg = if report.mode == ScanMode::Deep {
                                    tr(
                                        ui.ctx(),
                                        "No problems found. The whole video played cleanly.",
                                    )
                                } else {
                                    tr(
                                        ui.ctx(),
                                        "Looks good so far. Run Deep Scan to check the whole video for hidden freezes.",
                                    )
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(ok_msg)
                                            .size(12.5)
                                            .color(p.text),
                                    )
                                    .wrap(),
                                );
                            } else {
                                for issue in &report.issues {
                                    let bar_color = match issue.severity {
                                        IssueSeverity::Error => Color32::from_rgb(242, 158, 152),
                                        IssueSeverity::Warning => p.accent_ink,
                                        IssueSeverity::Info => p.muted,
                                    };
                                    let caption = if issue.fixable {
                                        tr(ui.ctx(), "Can be fixed")
                                    } else if issue.severity == IssueSeverity::Error {
                                        tr(ui.ctx(), "Cannot be repaired")
                                    } else {
                                        tr(ui.ctx(), "Note")
                                    };
                                    accent_note(ui, bar_color, Some(caption), &issue.message, p);
                                    ui.add_space(10.);
                                }
                                for line in &report.sample_errors {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(line)
                                                .monospace()
                                                .size(10.5)
                                                .color(p.muted),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(3.);
                                }
                            }
                        }
                        if let Some(err) = &item.error {
                            ui.add_space(6.);
                            accent_note(ui, Color32::from_rgb(242, 158, 152), None, err, p);
                            ui.add_space(8.);
                            let rec_btn_h = if compact { 26. } else { 30. };
                            if secondary_button(
                                ui,
                                tr(ui.ctx(), "Try Corrupted Recovery"),
                                Vec2::new(ui.available_width(), rec_btn_h),
                                p,
                                !global_busy,
                            )
                            .clicked()
                            {
                                switch_to_recover = Some(item.path.clone());
                            }
                        }
                        if let Some(out) = &item.fixed_output {
                            let out_name = out.file_name().unwrap_or_default().to_string_lossy();
                            ui.add_space(6.);
                            detail_row(ui, tr(ui.ctx(), "Output"), &out_name, p);
                        }
                        if !item.deep_scanning && !item.fixing {
                            ui.add_space(12.);
                            let action_h = if compact { 26. } else { 30. };
                            let can_deep = !global_busy && has_ff;
                            if secondary_button(
                                ui,
                                tr(ui.ctx(), "Deep Scan"),
                                Vec2::new(ui.available_width(), action_h),
                                p,
                                can_deep,
                            )
                            .clicked()
                            {
                                deep_scan_idx = Some(idx);
                            }
                        }
                    } else {
                        let rem_h = (insp_top.bottom() - ui.cursor().top() - 12.).max(140.);
                        inspector_empty_state(
                            ui,
                            rem_h,
                            icons::diagnose_tool,
                            tr(ui.ctx(), "Pick a video to view its scan report."),
                            p,
                        );
                    }
                    ui.add_space(12.);
                        },
                    );
                });
        });

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_bot_inner), |ui| {
            ui.painter().rect_filled(insp_bot, 0.0, p.bg);
            panel_divider(ui, p);
            if self.media.diagnose_running {
                ui.add_space(8.);
                let active = self
                    .media
                    .diagnose_active_idx
                    .and_then(|i| self.media.diagnose_items.get(i))
                    .or_else(|| {
                        self.media
                            .diagnose_items
                            .iter()
                            .find(|i| i.deep_scanning || i.fixing || i.scanning)
                    });
                let frac = active.and_then(|i| i.progress).unwrap_or(0.0);
                let speed = active.and_then(|i| i.speed.as_deref());
                let label = if let Some(it) = active {
                    if it.fixing {
                        let pct = (frac.clamp(0.0, 1.0) * 100.).round() as u32;
                        format!("{} {pct}%", tr(ui.ctx(), "Fixing…").trim_end_matches('…'))
                    } else if it.deep_scanning {
                        let pct = (frac.clamp(0.0, 1.0) * 100.).round() as u32;
                        format!(
                            "{} {pct}%",
                            tr(ui.ctx(), "Deep scanning…").trim_end_matches('…')
                        )
                    } else {
                        tr(ui.ctx(), "Quick checking…").into()
                    }
                } else {
                    tr(ui.ctx(), "Working…").into()
                };
                media_progress_bar(ui, &label, frac, speed, p);
            } else {
                ui.add_space(10.);
                ui.add_enabled_ui(!global_busy, |ui| {
                    toggle_with_caption(
                        ui,
                        "Replace original",
                        "Moves original to Recycle Bin after verifying.",
                        &mut self.media.diagnose_replace,
                        p,
                    );
                });
            }
            let btn_h = if compact { 32. } else { 36. };
            let btn_y = insp_bot_inner.bottom() - btn_h;
            let btn_rect = Rect::from_min_size(
                Pos2::new(insp_bot_inner.left(), btn_y),
                Vec2::new(insp_bot_inner.width(), btn_h),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect), |ui| {
                if self.media.diagnose_running {
                    if danger_button(
                        ui,
                        tr(ui.ctx(), "Cancel"),
                        Vec2::new(btn_rect.width(), btn_h),
                        true,
                    )
                    .clicked()
                    {
                        cancel_clicked = true;
                    }
                } else if diag_batch_tab {
                    let label = if fixable.len() == 1 {
                        tr(ui.ctx(), "Fix 1 file").into()
                    } else {
                        tr(ui.ctx(), "Fix {count} files")
                            .replace("{count}", &fixable.len().to_string())
                    };
                    let enabled = has_ff && !fixable.is_empty();
                    if primary_button(ui, &label, Vec2::new(btn_rect.width(), btn_h), p, enabled)
                        .clicked()
                        && enabled
                    {
                        start_fix_all = true;
                    }
                } else {
                    let sel_fixable = sel.is_some_and(|i| fixable.contains(&i));
                    let enabled = has_ff && sel_fixable;
                    if primary_button(
                        ui,
                        tr(ui.ctx(), "Fix this file"),
                        Vec2::new(btn_rect.width(), btn_h),
                        p,
                        enabled,
                    )
                    .clicked()
                        && enabled
                    {
                        fix_idx = sel;
                    }
                }
            });
        });

        self.media
            .request_thumbs_batch(thumb_reqs, allow_thumb, ui.ctx());
        if let Some(broken_path) = switch_to_recover {
            self.set_recover_broken(broken_path, ui.ctx());
        }

        if cancel_clicked {
            self.cancel_media_job();
        }
        if let Some(i) = select_idx {
            self.media.diagnose_selected = Some(i);
            self.media.diagnose_batch_tab = false;
        }
        if let Some(idx) = remove_idx {
            self.media.diagnose_items.remove(idx);
            self.media.diagnose_selected = if self.media.diagnose_items.is_empty() {
                None
            } else {
                self.media
                    .diagnose_selected
                    .map(|s| s.min(self.media.diagnose_items.len() - 1))
            };
        }
        if clear_all {
            self.media.diagnose_items.clear();
            self.media.prune_dir_entries_cache();
            self.media.diagnose_selected = None;
            self.media.diagnose_batch_tab = false;
            self.media.clear_thumb_queue();
        }
        if pick_files && let Some(files) = rfd::FileDialog::new().pick_files() {
            self.load_files_for_diagnose(files, ui.ctx());
        }
        if pick_folder && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.load_files_for_diagnose(vec![dir], ui.ctx());
        }
        if let Some(idx) = deep_scan_idx {
            self.start_deep_scan(idx, ui.ctx());
        }
        if let Some(idx) = fix_idx {
            self.start_fix_items(vec![idx], ui.ctx());
        }
        if start_fix_all {
            self.start_fix_items(fixable, ui.ctx());
        }
    }

    pub(super) fn recover_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let avail = ui.available_size();
        let origin = ui.cursor().min;
        let busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();
        let allow_thumb = self.smoke.is_none();

        let (left_pane, insp_rect) = split_media_panes(
            ui,
            "recover_split",
            avail,
            origin,
            compact,
            &mut self.media.inspector_width,
            p,
        );

        let mut thumb_reqs: Vec<(PathBuf, Option<f64>)> = Vec::new();
        let mut pick_broken = false;
        let mut clear_broken = false;
        let mut pick_ref = false;
        let mut clear_ref = false;
        let mut start_recover = false;
        let mut cancel_clicked = false;
        let mut open_out: Option<PathBuf> = None;

        // --- Left pane: Broken video ---
        ui.scope_builder(egui::UiBuilder::new().max_rect(left_pane), |ui| {
            let hdr_h = if compact { 28. } else { 32. };
            let (hdr, _) =
                ui.allocate_exact_size(Vec2::new(left_pane.width(), hdr_h), Sense::hover());
            let title_g = ui.painter().layout_no_wrap(
                tr(ui.ctx(), "Broken video").into(),
                FontId::new(
                    if compact { 16. } else { 17. },
                    egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                ),
                p.text,
            );
            ui.painter().galley(
                Pos2::new(hdr.left(), hdr.center().y - title_g.size().y * 0.5),
                title_g,
                p.text,
            );
            let mut actions = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(hdr)
                    .layout(Layout::right_to_left(egui::Align::Center)),
            );
            actions.spacing_mut().item_spacing.x = 4.;
            if self.media.recover_broken.is_some() {
                if ghost_action(
                    &mut actions,
                    "recover_clear",
                    tr(ui.ctx(), "Clear"),
                    !busy,
                    p,
                )
                .clicked()
                {
                    clear_broken = true;
                }
                if ghost_action(
                    &mut actions,
                    "recover_change",
                    tr(ui.ctx(), "Change"),
                    !busy,
                    p,
                )
                .clicked()
                {
                    pick_broken = true;
                }
            } else if ghost_action(
                &mut actions,
                "recover_choose",
                tr(ui.ctx(), "Choose file"),
                !busy,
                p,
            )
            .clicked()
            {
                pick_broken = true;
            }

            ui.add_space(if compact { 6. } else { 8. });
            panel_divider(ui, p);
            ui.add_space(4.);
            let box_rect = Rect::from_min_max(ui.cursor().min, left_pane.max);

            if let Some(broken) = &self.media.recover_broken.clone() {
                let inner = box_rect.shrink(if compact { 20. } else { 28. });
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        let pw = (inner.width() * 0.78).clamp(180., 380.);
                        let ph = (pw * 9.0 / 16.0).min((inner.height() - 120.).max(100.));
                        let pw = ph * 16.0 / 9.0;
                        let used_h = ph
                            + if self.media.recover_outcome.is_some() {
                                116.
                            } else {
                                76.
                            };
                        let top_sp = ((inner.height() - used_h) * 0.45).max(0.);
                        ui.add_space(top_sp);

                        if let Some(outcome) = &self.media.recover_outcome.clone() {
                            ui.allocate_ui_with_layout(
                                Vec2::new(pw, ph),
                                Layout::top_down(egui::Align::Min),
                                |ui| {
                                    paint_preview_player(
                                        ui,
                                        "recover_out_prev",
                                        &outcome.output_path,
                                        outcome.duration_secs,
                                        &mut self.media,
                                        allow_thumb,
                                        p,
                                    );
                                },
                            );
                            ui.add_space(14.);
                            ui.label(
                                RichText::new(tr(ui.ctx(), "Recovered file saved"))
                                    .font(FontId::new(
                                        13.5,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ))
                                    .color(p.accent_ink),
                            );
                            ui.add_space(4.);
                            let out_name = outcome
                                .output_path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy();
                            ui.add(
                                egui::Label::new(
                                    RichText::new(out_name)
                                        .font(FontId::new(
                                            13.5,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ))
                                        .color(p.text),
                                )
                                .wrap(),
                            );
                            let mut parts = Vec::new();
                            if let Some(d) = outcome.duration_secs {
                                parts.push(format_duration(d));
                            }
                            if outcome.video_frames > 0 {
                                parts.push(format!("{} frames", outcome.video_frames));
                            }
                            if !parts.is_empty() {
                                ui.add_space(3.);
                                ui.label(RichText::new(parts.join(" · ")).size(12.).color(p.muted));
                            }
                            ui.add_space(12.);
                            if secondary_button(
                                ui,
                                tr(ui.ctx(), "Open folder"),
                                Vec2::new(140., if compact { 28. } else { 32. }),
                                p,
                                true,
                            )
                            .clicked()
                            {
                                open_out = Some(outcome.output_path.clone());
                            }
                        } else {
                            ui.allocate_ui_with_layout(
                                Vec2::new(pw, ph),
                                Layout::top_down(egui::Align::Min),
                                |ui| {
                                    paint_preview_player(
                                        ui,
                                        "recover_broken_prev",
                                        broken,
                                        None,
                                        &mut self.media,
                                        allow_thumb,
                                        p,
                                    );
                                },
                            );
                            ui.add_space(14.);
                            let name = broken.file_name().unwrap_or_default().to_string_lossy();
                            ui.add(
                                egui::Label::new(
                                    RichText::new(name)
                                        .font(FontId::new(
                                            14.,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ))
                                        .color(p.text),
                                )
                                .wrap(),
                            );
                            if let Some(dir) = broken.parent() {
                                ui.add_space(4.);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(dir.to_string_lossy())
                                            .size(11.5)
                                            .color(p.muted),
                                    )
                                    .truncate(),
                                );
                            }
                            if let Some(a) = &self.media.recover_assessment {
                                ui.add_space(4.);
                                ui.label(
                                    RichText::new(format!(
                                        "{}, {}",
                                        a.format_label,
                                        format_bytes(a.size_bytes)
                                    ))
                                    .size(12.)
                                    .color(p.muted),
                                );
                            }
                        }
                    });
                });
            } else {
                squircle::paint_squircle(
                    ui.painter(),
                    box_rect,
                    12.0,
                    Color32::TRANSPARENT,
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
                );
                let resp = ui.interact(
                    box_rect,
                    Id::new("recover_empty_drop"),
                    if busy { Sense::hover() } else { Sense::click() },
                );
                let hov = !busy && resp.hovered();
                if hov {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    squircle::paint_squircle_filled(
                        ui.painter(),
                        box_rect.shrink(1.0),
                        11.0,
                        blend(p.text, p.bg, 0.03),
                    );
                }
                let c = box_rect.center();
                icons::recover_tool(
                    ui.painter(),
                    Pos2::new(c.x, c.y - 20.),
                    if hov { p.accent_ink } else { p.muted },
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 6.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "Drop a broken video here"),
                    FontId::new(
                        13.5,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ),
                    p.text,
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 24.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "or click to browse"),
                    FontId::proportional(12.),
                    p.muted,
                );
                if !busy && resp.clicked() {
                    pick_broken = true;
                }
            }
        });

        // --- Right inspector: Recovery ---
        let assessment_mode = self.media.recover_assessment.as_ref().map(|a| a.mode);
        let needs_ref = matches!(
            assessment_mode,
            Some(
                media::recover::RecoveryMode::NeedsReferenceMp4
                    | media::recover::RecoveryMode::NeedsReferenceMkv
            )
        );
        let needs_ff = matches!(
            assessment_mode,
            Some(media::recover::RecoveryMode::DirectSalvage)
        );

        let bottom_h = if self.media.recover_running {
            if compact { 82. } else { 90. }
        } else if compact {
            44.
        } else {
            52.
        };
        let insp_top = Rect::from_min_max(
            insp_rect.min,
            Pos2::new(
                insp_rect.right(),
                (insp_rect.bottom() - bottom_h - 4.).max(insp_rect.top()),
            ),
        );
        let insp_bot = Rect::from_min_max(
            Pos2::new(insp_rect.left(), insp_rect.bottom() - bottom_h),
            insp_rect.max,
        );
        let insp_bot_inner = Rect::from_min_max(
            insp_bot.min,
            Pos2::new(
                (insp_bot.right() - 10.).max(insp_bot.left() + 120.),
                insp_bot.bottom(),
            ),
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_top), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(insp_top));
            egui::ScrollArea::vertical()
                .id_salt("recover_inspector_scroll")
                .auto_shrink([false, false])
                .scroll_bar_visibility(
                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                )
                .show(ui, |ui| {
                    let content_w = (ui.available_width() - 10.).max(120.);
                    ui.allocate_ui_with_layout(
                        Vec2::new(content_w, 0.),
                        Layout::top_down(egui::Align::Min),
                        |ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    if needs_ff && self.ffmpeg_inline(ui, p) {
                        cancel_clicked = true;
                    }

                    if let (Some(broken), Some(a)) =
                        (&self.media.recover_broken, &self.media.recover_assessment)
                    {
                        ui.label(
                            RichText::new(tr(ui.ctx(), "Recovery"))
                                .font(FontId::new(
                                    14.,
                                    egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                                ))
                                .color(p.text),
                        );
                        ui.add_space(10.);
                        match a.mode {
                            media::recover::RecoveryMode::DirectSalvage => {
                                accent_note(
                                    ui,
                                    p.accent_ink,
                                    Some(tr(ui.ctx(), "Ready to recover")),
                                    tr(
                                        ui.ctx(),
                                        "No extra clip needed. Ars will rebuild this file into a playable copy.",
                                    ),
                                    p,
                                );
                            }
                            media::recover::RecoveryMode::NeedsReferenceMp4
                            | media::recover::RecoveryMode::NeedsReferenceMkv => {
                                accent_note(
                                    ui,
                                    Color32::from_rgb(242, 158, 152),
                                    Some(tr(ui.ctx(), "Working clip needed")),
                                    tr(
                                        ui.ctx(),
                                        "Missing file info. Add a working clip from the same camera, phone, or recorder.",
                                    ),
                                    p,
                                );
                            }
                        }
                        ui.add_space(12.);
                        let out_ext = broken
                            .extension()
                            .and_then(|e| e.to_str())
                            .filter(|e| !e.is_empty())
                            .unwrap_or("mp4");
                        let stem = broken.file_stem().unwrap_or_default().to_string_lossy();
                        let predicted_out = format!("{stem} (recovered).{out_ext}");
                        detail_row(ui, tr(ui.ctx(), "Output"), &predicted_out, p);
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Original"),
                            tr(ui.ctx(), "Kept untouched"),
                            p,
                        );
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Method"),
                            if needs_ref {
                                tr(ui.ctx(), "Rebuild using working clip")
                            } else {
                                tr(ui.ctx(), "Direct rebuild")
                            },
                            p,
                        );

                        ui.add_space(14.);
                        panel_divider(ui, p);
                        ui.add_space(14.);

                        let (hdr_r, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 20.),
                            Sense::hover(),
                        );
                        ui.painter().text(
                            Pos2::new(hdr_r.left(), hdr_r.center().y),
                            Align2::LEFT_CENTER,
                            tr(ui.ctx(), "Working clip"),
                            FontId::new(
                                14.,
                                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                            ),
                            p.text,
                        );
                        ui.painter().text(
                            Pos2::new(hdr_r.right(), hdr_r.center().y),
                            Align2::RIGHT_CENTER,
                            if needs_ref {
                                tr(ui.ctx(), "Required")
                            } else {
                                tr(ui.ctx(), "Optional")
                            },
                            FontId::new(
                                11.5,
                                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                            ),
                            if needs_ref { p.accent_ink } else { p.muted },
                        );
                        ui.add_space(4.);
                        ui.add(
                            egui::Label::new(
                                RichText::new(if needs_ref {
                                    tr(
                                        ui.ctx(),
                                        "Pick a playable clip recorded on the same device.",
                                    )
                                } else {
                                    tr(
                                        ui.ctx(),
                                        "Only needed if direct recovery misses video info.",
                                    )
                                })
                                .size(11.5)
                                .color(p.muted),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.);
                        let row_h = if compact { 34. } else { 38. };
                        let w = ui.available_width();
                        let (rr, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
                        squircle::paint_squircle(
                            ui.painter(),
                            rr,
                            9.0,
                            p.input,
                            Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
                        );
                        if let Some(rp) = &self.media.recover_reference {
                            let rm_r = Rect::from_center_size(
                                Pos2::new(rr.right() - 18., rr.center().y),
                                Vec2::splat(22.),
                            );
                            let rm = ui.interact(
                                rm_r,
                                Id::new("recover_ref_clear"),
                                if busy { Sense::hover() } else { Sense::click() },
                            );
                            if !busy && rm.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                squircle::paint_squircle_filled(
                                    ui.painter(),
                                    rm_r,
                                    6.0,
                                    blend(p.text, p.input, 0.08),
                                );
                            }
                            icons::close(
                                ui.painter(),
                                rm_r.center(),
                                4.0,
                                1.4,
                                if !busy && rm.hovered() {
                                    p.text
                                } else {
                                    p.muted
                                },
                            );
                            if !busy && rm.clicked() {
                                clear_ref = true;
                            }
                            let clip = Rect::from_min_max(
                                Pos2::new(rr.left() + 10., rr.top()),
                                Pos2::new((rm_r.left() - 6.).max(rr.left() + 40.), rr.bottom()),
                            );
                            let rname = rp.file_name().unwrap_or_default().to_string_lossy();
                            ui.painter().with_clip_rect(clip).text(
                                Pos2::new(rr.left() + 10., rr.center().y),
                                Align2::LEFT_CENTER,
                                rname,
                                FontId::proportional(12.5),
                                p.text,
                            );
                            ui.add_space(8.);
                            let tw = ui.available_width().max(120.);
                            let th = (tw * 9.0 / 16.0).min(140.);
                            let (tr_r, _) =
                                ui.allocate_exact_size(Vec2::new(tw, th), Sense::hover());
                            let tex = match self.media.thumbs.get(rp) {
                                Some(ThumbState::Ready(h)) => Some(h),
                                _ => None,
                            };
                            paint_thumb(ui, tr_r, tex, p, 8.0, false);
                            if allow_thumb && !self.media.thumbs.contains_key(rp) {
                                thumb_reqs.push((rp.clone(), None));
                            }
                        } else {
                            let btn_w = 78.;
                            let btn_h = if compact { 24. } else { 26. };
                            let btn_r = Rect::from_min_size(
                                Pos2::new(rr.right() - 6. - btn_w, rr.center().y - btn_h * 0.5),
                                Vec2::new(btn_w, btn_h),
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + 10., rr.center().y),
                                Align2::LEFT_CENTER,
                                tr(ui.ctx(), "Choose a clip…"),
                                FontId::proportional(12.),
                                p.muted,
                            );
                            let br = ui.scope_builder(
                                egui::UiBuilder::new().max_rect(btn_r),
                                |ui| {
                                    secondary_button(
                                        ui,
                                        tr(ui.ctx(), "Browse"),
                                        Vec2::new(btn_w, btn_h),
                                        p,
                                        !busy,
                                    )
                                },
                            );
                            if !busy && br.inner.clicked() {
                                pick_ref = true;
                            }
                        }
                    } else {
                        let has_footer_note = self.media.recover_error.is_some()
                            || (!self.media.recover_running && !self.media.recover_status.is_empty());
                        let rem_h = if has_footer_note {
                            140.
                        } else {
                            (insp_top.bottom() - ui.cursor().top() - 12.).max(140.)
                        };
                        inspector_empty_state(
                            ui,
                            rem_h,
                            icons::recover_tool,
                            tr(ui.ctx(), "Drop a broken video to check what it needs."),
                            p,
                        );
                    }

                    if let Some(err) = &self.media.recover_error {
                        ui.add_space(12.);
                        accent_note(ui, Color32::from_rgb(242, 158, 152), None, err, p);
                    } else if !self.media.recover_running && !self.media.recover_status.is_empty()
                    {
                        ui.add_space(10.);
                        ui.label(
                            RichText::new(&self.media.recover_status)
                                .size(12.)
                                .color(p.muted),
                        );
                    }
                    ui.add_space(12.);
                        },
                    );
                });
        });

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_bot_inner), |ui| {
            ui.painter().rect_filled(insp_bot, 0.0, p.bg);
            panel_divider(ui, p);
            if self.media.recover_running {
                ui.add_space(8.);
                let frac = self.media.recover_progress.unwrap_or(0.0);
                let label = if self.media.recover_status.is_empty() {
                    tr(ui.ctx(), "Working…").to_owned()
                } else {
                    self.media.recover_status.clone()
                };
                media_progress_bar(ui, &label, frac, None, p);
            }
            let btn_h = if compact { 32. } else { 36. };
            let btn_y = insp_bot.bottom() - btn_h;
            let btn_rect = Rect::from_min_size(
                Pos2::new(insp_bot_inner.left(), btn_y),
                Vec2::new(insp_bot_inner.width(), btn_h),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect), |ui| {
                if self.media.recover_running {
                    if danger_button(
                        ui,
                        tr(ui.ctx(), "Cancel"),
                        Vec2::new(btn_rect.width(), btn_h),
                        true,
                    )
                    .clicked()
                    {
                        cancel_clicked = true;
                    }
                } else {
                    let enabled = !busy
                        && self.media.recover_broken.is_some()
                        && (!needs_ref || self.media.recover_reference.is_some())
                        && (!needs_ff || has_ff);
                    if primary_button(
                        ui,
                        tr(ui.ctx(), "Recover video"),
                        Vec2::new(btn_rect.width(), btn_h),
                        p,
                        enabled,
                    )
                    .clicked()
                        && enabled
                    {
                        start_recover = true;
                    }
                }
            });
        });

        self.media
            .request_thumbs_batch(thumb_reqs, allow_thumb, ui.ctx());
        if cancel_clicked {
            self.cancel_media_job();
        }
        if clear_broken {
            self.media.recover_broken = None;
            self.media.recover_assessment = None;
            self.media.recover_outcome = None;
            self.media.recover_error = None;
            self.media.recover_status.clear();
        }
        if clear_ref {
            self.media.recover_reference = None;
        }
        if pick_broken && let Some(file) = rfd::FileDialog::new().pick_file() {
            self.set_recover_broken(file, ui.ctx());
        }
        if pick_ref && let Some(file) = rfd::FileDialog::new().pick_file() {
            self.media.recover_reference = Some(file);
            self.media.recover_error = None;
        }
        if start_recover {
            self.start_recover_video(ui.ctx());
        }
        if let Some(out) = open_out {
            open_containing_folder(&out);
        }
    }

    pub(super) fn tracks_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let avail = ui.available_size();
        let origin = ui.cursor().min;
        let busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();

        let (list_pane, insp_rect) = split_media_panes(
            ui,
            "tracks_split",
            avail,
            origin,
            compact,
            &mut self.media.inspector_width,
            p,
        );

        let allow_thumb = self.smoke.is_none();
        let mut thumb_reqs: Vec<(PathBuf, Option<f64>)> = Vec::new();
        let mut pick_files = false;
        let mut pick_folder = false;
        let mut clear_all = false;
        let mut remove_idx = None;
        let mut select_idx = None;
        let mut add_ext_sub_for = None;
        let mut extract_for = None;
        let mut start_apply = false;
        let mut cancel_clicked = false;
        let mut batch_changed = false;

        // --- Left pane: Videos ---
        ui.scope_builder(egui::UiBuilder::new().max_rect(list_pane), |ui| {
            let hdr_h = if compact { 28. } else { 32. };
            let (hdr, _) =
                ui.allocate_exact_size(Vec2::new(list_pane.width(), hdr_h), Sense::hover());
            let title_g = ui.painter().layout_no_wrap(
                tr(ui.ctx(), "Videos").into(),
                FontId::new(
                    if compact { 16. } else { 17. },
                    egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                ),
                p.text,
            );
            let title_w = title_g.size().x;
            ui.painter().galley(
                Pos2::new(hdr.left(), hdr.center().y - title_g.size().y * 0.5),
                title_g,
                p.text,
            );
            let n = self.media.tracks_items.len();
            let count_txt = if n == 1 {
                format!("1 {}", tr(ui.ctx(), "file"))
            } else {
                format!("{n} {}", tr(ui.ctx(), "files"))
            };
            ui.painter().text(
                Pos2::new(hdr.left() + title_w + 10., hdr.center().y + 1.),
                Align2::LEFT_CENTER,
                count_txt,
                FontId::proportional(12.),
                p.muted,
            );
            let mut actions = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(hdr)
                    .layout(Layout::right_to_left(egui::Align::Center)),
            );
            actions.spacing_mut().item_spacing.x = 4.;
            if !self.media.tracks_items.is_empty()
                && ghost_action(
                    &mut actions,
                    "tracks_clear",
                    tr(ui.ctx(), "Clear"),
                    !busy,
                    p,
                )
                .clicked()
            {
                clear_all = true;
            }
            if ghost_action(
                &mut actions,
                "tracks_add_folder",
                tr(ui.ctx(), "+ Folder"),
                !busy,
                p,
            )
            .clicked()
            {
                pick_folder = true;
            }
            if ghost_action(
                &mut actions,
                "tracks_add_files",
                tr(ui.ctx(), "+ Files"),
                !busy,
                p,
            )
            .clicked()
            {
                pick_files = true;
            }

            ui.add_space(if compact { 6. } else { 8. });
            panel_divider(ui, p);
            ui.add_space(4.);
            let list_rect = Rect::from_min_max(ui.cursor().min, list_pane.max);

            if self.media.tracks_items.is_empty() {
                squircle::paint_squircle(
                    ui.painter(),
                    list_rect,
                    12.0,
                    Color32::TRANSPARENT,
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
                );
                let resp = ui.interact(
                    list_rect,
                    Id::new("tracks_empty_drop"),
                    if busy { Sense::hover() } else { Sense::click() },
                );
                let hov = !busy && resp.hovered();
                if hov {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    squircle::paint_squircle_filled(
                        ui.painter(),
                        list_rect.shrink(1.0),
                        11.0,
                        blend(p.text, p.bg, 0.03),
                    );
                }
                let c = list_rect.center();
                icons::tracks_tool(
                    ui.painter(),
                    Pos2::new(c.x, c.y - 20.),
                    if hov { p.accent_ink } else { p.muted },
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 6.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "Drop video files here"),
                    FontId::new(
                        13.5,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ),
                    p.text,
                );
                ui.painter().text(
                    Pos2::new(c.x, c.y + 24.),
                    Align2::CENTER_CENTER,
                    tr(ui.ctx(), "or click to browse"),
                    FontId::proportional(12.),
                    p.muted,
                );
                if !busy && resp.clicked() {
                    pick_files = true;
                }
            } else {
                let selected = self.media.tracks_selected;
                let inner = list_rect.shrink2(Vec2::new(4., 4.));
                let row_h = if compact { 48. } else { 54. };
                let thumb_w = if compact { 48. } else { 56. };
                let thumb_h = if compact { 27. } else { 32. };
                let row_count = self.media.tracks_items.len();
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    egui::ScrollArea::vertical()
                        .id_salt("tracks_queue_scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show_rows(ui, row_h, row_count, |ui, range| {
                            let rw = (ui.available_width() - 10.).max(120.);
                            for i in range {
                                let item = &self.media.tracks_items[i];
                                let is_sel = selected == Some(i);
                                let (row_rect, resp) =
                                    ui.allocate_exact_size(Vec2::new(rw, row_h), Sense::click());
                                let hov = resp.hovered();
                                if hov {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if is_sel {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        p.button,
                                    );
                                    let pill = Rect::from_center_size(
                                        Pos2::new(row_rect.left() + 4.5, row_rect.center().y),
                                        Vec2::new(3.0, 20.0),
                                    );
                                    ui.painter().rect_filled(pill, 1.5, p.accent_control);
                                } else if hov {
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        row_rect,
                                        8.0,
                                        blend(p.text, p.input, 0.04),
                                    );
                                }
                                if resp.clicked() {
                                    select_idx = Some(i);
                                }
                                let thumb_rect = Rect::from_center_size(
                                    Pos2::new(
                                        row_rect.left() + 12. + thumb_w * 0.5,
                                        row_rect.center().y,
                                    ),
                                    Vec2::new(thumb_w, thumb_h),
                                );
                                let tex = match self.media.thumbs.get(&item.path) {
                                    Some(ThumbState::Ready(h)) => Some(h),
                                    _ => None,
                                };
                                paint_thumb(ui, thumb_rect, tex, p, 5.0, true);
                                if allow_thumb
                                    && ui.clip_rect().intersects(row_rect)
                                    && !self.media.thumbs.contains_key(&item.path)
                                {
                                    thumb_reqs.push((
                                        item.path.clone(),
                                        item.probe.as_ref().and_then(|pr| pr.duration_secs),
                                    ));
                                }

                                let rm_r = Rect::from_center_size(
                                    Pos2::new(row_rect.right() - 18., row_rect.center().y),
                                    Vec2::splat(22.),
                                );
                                let rm = ui.interact(
                                    rm_r,
                                    Id::new(("tracks_rm", i)),
                                    if busy { Sense::hover() } else { Sense::click() },
                                );
                                if !busy && rm.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    squircle::paint_squircle_filled(
                                        ui.painter(),
                                        rm_r,
                                        6.0,
                                        blend(p.text, p.input, 0.08),
                                    );
                                }
                                icons::close(
                                    ui.painter(),
                                    rm_r.center(),
                                    4.0,
                                    1.4,
                                    if !busy && rm.hovered() {
                                        p.text
                                    } else {
                                        p.muted.gamma_multiply(0.75)
                                    },
                                );
                                if !busy && rm.clicked() {
                                    remove_idx = Some(i);
                                }

                                let (badge_text, badge_color) = if let Some(frac) = item.progress {
                                    (format!("{}%", (frac * 100.0).round() as u32), p.accent_ink)
                                } else if item.done {
                                    (tr(ui.ctx(), "Done").to_owned(), p.accent_ink)
                                } else if item.failed {
                                    (
                                        tr(ui.ctx(), "Error").to_owned(),
                                        Color32::from_rgb(242, 158, 152),
                                    )
                                } else if item.probe.is_none() && self.media.tracks_probing {
                                    (tr(ui.ctx(), "Checking…").to_owned(), p.muted)
                                } else {
                                    (String::new(), p.muted)
                                };
                                let badge_w = if badge_text.is_empty() {
                                    0.
                                } else {
                                    let bg = ui.painter().layout_no_wrap(
                                        badge_text.clone(),
                                        FontId::new(
                                            11.5,
                                            egui::FontFamily::Name(
                                                crate::i18n::FAMILY_SEMIBOLD.into(),
                                            ),
                                        ),
                                        badge_color,
                                    );
                                    let w = bg.size().x + 8.;
                                    ui.painter().galley(
                                        Pos2::new(
                                            rm_r.left() - 8. - bg.size().x,
                                            row_rect.center().y - bg.size().y * 0.5,
                                        ),
                                        bg,
                                        badge_color,
                                    );
                                    w
                                };

                                let text_left = thumb_rect.right() + 10.;
                                let max_text_w = (rm_r.left() - 12. - badge_w - text_left).max(40.);
                                let name =
                                    item.path.file_name().unwrap_or_default().to_string_lossy();
                                paint_truncated_text(
                                    ui.painter(),
                                    Pos2::new(text_left, row_rect.center().y - 8.),
                                    max_text_w,
                                    &name,
                                    FontId::new(
                                        12.5,
                                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                                    ),
                                    p.text,
                                );
                                let sub_line = if item.probe.is_some() {
                                    let a_n = item.audio.iter().filter(|t| t.keep).count();
                                    let s_n = item.subtitles.iter().filter(|t| t.keep).count()
                                        + item.external_subs.len();
                                    format!(
                                        "{a_n} {} · {s_n} {}",
                                        tr(ui.ctx(), "audio"),
                                        if s_n == 1 {
                                            tr(ui.ctx(), "sub")
                                        } else {
                                            tr(ui.ctx(), "subs")
                                        }
                                    )
                                } else if item.probe_error.is_some() {
                                    tr(ui.ctx(), "Could not read video").to_owned()
                                } else {
                                    tr(ui.ctx(), "Waiting…").to_owned()
                                };
                                paint_truncated_text(
                                    ui.painter(),
                                    Pos2::new(text_left, row_rect.center().y + 9.),
                                    max_text_w,
                                    &sub_line,
                                    FontId::proportional(11.5),
                                    p.muted,
                                );
                            }
                        });
                });
            }
        });

        // --- Right inspector ---
        let show_tabs = self.media.tracks_items.len() > 1;
        if !show_tabs {
            self.media.tracks_batch_tab = false;
        }
        let bottom_h = if self.media.tracks_running {
            if compact { 82. } else { 90. }
        } else if compact {
            100.
        } else {
            114.
        };
        let insp_top = Rect::from_min_max(
            insp_rect.min,
            Pos2::new(
                insp_rect.right(),
                (insp_rect.bottom() - bottom_h - 4.).max(insp_rect.top()),
            ),
        );
        let insp_bot = Rect::from_min_max(
            Pos2::new(insp_rect.left(), insp_rect.bottom() - bottom_h),
            insp_rect.max,
        );
        let insp_bot_inner = Rect::from_min_max(
            insp_bot.min,
            Pos2::new(
                (insp_bot.right() - 10.).max(insp_bot.left() + 120.),
                insp_bot.bottom(),
            ),
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_top), |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(insp_top));
            egui::ScrollArea::vertical()
                .id_salt("tracks_inspector_scroll")
                .auto_shrink([false, false])
                .scroll_bar_visibility(
                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                )
                .show(ui, |ui| {
                    let content_w = (ui.available_width() - 10.).max(120.);
                    ui.allocate_ui_with_layout(
                        Vec2::new(content_w, 0.),
                        Layout::top_down(egui::Align::Min),
                        |ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    if self.ffmpeg_inline(ui, p) {
                        cancel_clicked = true;
                    }

                    if show_tabs {
                        paint_scope_tabs(
                            ui,
                            "tracks_tab",
                            &mut self.media.tracks_batch_tab,
                            compact,
                            p,
                        );
                    }

                    if self.media.tracks_batch_tab {
                        // --- All files rules ---
                        let ctx_copy = ui.ctx().clone();
                        let lang_options = |include_none: bool| -> Vec<(Option<String>, String)> {
                            let mut opts = vec![(None, tr(&ctx_copy, "Leave as is").to_owned())];
                            if include_none {
                                opts.push((
                                    Some("none".into()),
                                    tr(&ctx_copy, "No default").to_owned(),
                                ));
                            }
                            for (code, name) in media::tracks::COMMON_LANGUAGES {
                                opts.push((Some(code.into()), tr(&ctx_copy, name).to_owned()));
                            }
                            opts
                        };
                        let filter_opts = [
                            (media::tracks::TrackFilter::KeepAll, tr(ui.ctx(), "Keep all")),
                            (
                                media::tracks::TrackFilter::KeepPreferredOnly,
                                tr(ui.ctx(), "Preferred only"),
                            ),
                            (
                                media::tracks::TrackFilter::RemoveAll,
                                tr(ui.ctx(), "Remove all"),
                            ),
                        ];
                        let meta_opts = [
                            (media::tracks::MetadataStrip::Keep, tr(ui.ctx(), "Keep as is")),
                            (
                                media::tracks::MetadataStrip::CleanTags,
                                tr(ui.ctx(), "Clear track titles"),
                            ),
                            (
                                media::tracks::MetadataStrip::StripAll,
                                tr(ui.ctx(), "Remove all tags & chapters"),
                            ),
                        ];
                        let heading_font = FontId::new(
                            14.,
                            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                        );

                        // Audio section
                        ui.label(
                            RichText::new(tr(ui.ctx(), "Audio"))
                                .font(heading_font.clone())
                                .color(p.text),
                        );
                        ui.add_space(6.);
                        let cur_af = filter_opts
                            .iter()
                            .find(|(k, _)| *k == self.media.tracks_batch.audio_filter)
                            .map(|(_, l)| *l)
                            .unwrap_or("Keep all");
                        if let Some(val) = inline_dropdown_row(
                            ui,
                            "tracks_batch_audio_filter",
                            tr(ui.ctx(), "Tracks"),
                            None,
                            cur_af,
                            &filter_opts,
                            &self.media.tracks_batch.audio_filter,
                            !busy,
                            p,
                        ) {
                            self.media.tracks_batch.audio_filter = val;
                            batch_changed = true;
                        }
                        ui.add_space(4.);
                        let audio_langs = lang_options(false);
                        let audio_lang_pairs: Vec<(Option<String>, &str)> = audio_langs
                            .iter()
                            .map(|(k, l)| (k.clone(), l.as_str()))
                            .collect();
                        let cur_a_label = audio_langs
                            .iter()
                            .find(|(k, _)| k == &self.media.tracks_batch.preferred_audio_lang)
                            .map(|(_, l)| l.as_str())
                            .unwrap_or("Leave as is");
                        let audio_active =
                            self.media.tracks_batch.audio_filter != media::tracks::TrackFilter::RemoveAll;
                        if let Some(val) = inline_dropdown_row(
                            ui,
                            "tracks_batch_audio_lang",
                            tr(ui.ctx(), "Default language"),
                            None,
                            cur_a_label,
                            &audio_lang_pairs,
                            &self.media.tracks_batch.preferred_audio_lang,
                            !busy && audio_active,
                            p,
                        ) {
                            self.media.tracks_batch.preferred_audio_lang = val;
                            batch_changed = true;
                        }

                        ui.add_space(12.);
                        panel_divider(ui, p);
                        ui.add_space(12.);

                        // Subtitles section
                        ui.label(
                            RichText::new(tr(ui.ctx(), "Subtitles"))
                                .font(heading_font)
                                .color(p.text),
                        );
                        ui.add_space(6.);
                        let subs_active = self.media.tracks_batch.sub_filter
                            != media::tracks::TrackFilter::RemoveAll
                            || self.media.tracks_batch.auto_pair_subs;
                        let cur_sf = filter_opts
                            .iter()
                            .find(|(k, _)| *k == self.media.tracks_batch.sub_filter)
                            .map(|(_, l)| *l)
                            .unwrap_or("Keep all");
                        if let Some(val) = inline_dropdown_row(
                            ui,
                            "tracks_batch_sub_filter",
                            tr(ui.ctx(), "Tracks"),
                            None,
                            cur_sf,
                            &filter_opts,
                            &self.media.tracks_batch.sub_filter,
                            !busy,
                            p,
                        ) {
                            self.media.tracks_batch.sub_filter = val;
                            batch_changed = true;
                        }
                        ui.add_space(4.);
                        let sub_langs = lang_options(true);
                        let sub_lang_pairs: Vec<(Option<String>, &str)> = sub_langs
                            .iter()
                            .map(|(k, l)| (k.clone(), l.as_str()))
                            .collect();
                        let cur_s_label = sub_langs
                            .iter()
                            .find(|(k, _)| k == &self.media.tracks_batch.preferred_sub_lang)
                            .map(|(_, l)| l.as_str())
                            .unwrap_or("Leave as is");
                        if let Some(val) = inline_dropdown_row(
                            ui,
                            "tracks_batch_sub_lang",
                            tr(ui.ctx(), "Default language"),
                            None,
                            cur_s_label,
                            &sub_lang_pairs,
                            &self.media.tracks_batch.preferred_sub_lang,
                            !busy && subs_active,
                            p,
                        ) {
                            self.media.tracks_batch.preferred_sub_lang = val;
                            batch_changed = true;
                        }
                        ui.add_space(8.);
                        let prev_pair = self.media.tracks_batch.auto_pair_subs;
                        ui.add_enabled_ui(!busy, |ui| {
                            toggle_with_caption(
                                ui,
                                "Match folder subtitles",
                                "Adds matching subtitle files next to each video.",
                                &mut self.media.tracks_batch.auto_pair_subs,
                                p,
                            );
                        });
                        if self.media.tracks_batch.auto_pair_subs != prev_pair {
                            batch_changed = true;
                        }
                        ui.add_space(6.);
                        if subtitle_timing_row(
                            ui,
                            "tracks_batch_shift",
                            &mut self.media.tracks_batch.subtitle_shift_ms,
                            !busy && subs_active,
                            p,
                        ) {
                            batch_changed = true;
                        }
                        ui.add_space(6.);
                        let prev_strip = self.media.tracks_batch.strip_subtitle_styling;
                        ui.add_enabled_ui(!busy && subs_active, |ui| {
                            toggle_with_caption(
                                ui,
                                "Plain text subtitles",
                                "Strip custom subtitle fonts and styling.",
                                &mut self.media.tracks_batch.strip_subtitle_styling,
                                p,
                            );
                        });
                        if self.media.tracks_batch.strip_subtitle_styling != prev_strip {
                            batch_changed = true;
                        }

                        ui.add_space(12.);
                        panel_divider(ui, p);
                        ui.add_space(12.);

                        let cur_m = meta_opts
                            .iter()
                            .find(|(k, _)| *k == self.media.tracks_batch.metadata_strip)
                            .map(|(_, l)| *l)
                            .unwrap_or("Keep as is");
                        if let Some(val) = inline_dropdown_row(
                            ui,
                            "tracks_batch_meta",
                            tr(ui.ctx(), "Extra file info"),
                            Some(tr(
                                ui.ctx(),
                                metadata_strip_hint(self.media.tracks_batch.metadata_strip),
                            )),
                            cur_m,
                            &meta_opts,
                            &self.media.tracks_batch.metadata_strip,
                            !busy,
                            p,
                        ) {
                            self.media.tracks_batch.metadata_strip = val;
                            batch_changed = true;
                        }
                    } else if let Some(idx) = self
                        .media
                        .tracks_selected
                        .filter(|&i| i < self.media.tracks_items.len())
                    {
                        // --- This file view ---
                        let path_clone = self.media.tracks_items[idx].path.clone();
                        let dur_opt = self.media.tracks_items[idx]
                            .probe
                            .as_ref()
                            .and_then(|pr| pr.duration_secs);
                        paint_preview_player(
                            ui,
                            "tracks_prev",
                            &path_clone,
                            dur_opt,
                            &mut self.media,
                            allow_thumb,
                            p,
                        );
                        ui.add_space(12.);

                        let item = &mut self.media.tracks_items[idx];
                        if let Some(err) = &item.probe_error {
                            accent_note(ui, Color32::from_rgb(242, 158, 152), None, err, p);
                        } else if item.probe.is_none() {
                            ui.label(
                                RichText::new(tr(ui.ctx(), "Reading tracks…"))
                                    .size(12.5)
                                    .color(p.muted),
                            );
                        } else {
                            // Audio tracks
                            let kept_audio = item.audio.iter().filter(|t| t.keep).count();
                            let (_, toggle_all_audio) = draw_track_section_header(
                                ui,
                                ("tracks_audio_hdr", idx),
                                tr(ui.ctx(), "Audio"),
                                kept_audio,
                                item.audio.len(),
                                !busy,
                                p,
                            );
                            if toggle_all_audio {
                                let next = kept_audio < item.audio.len();
                                for t in &mut item.audio {
                                    t.keep = next;
                                    if !next {
                                        t.is_default = false;
                                    }
                                }
                            }
                            if item.audio.is_empty() {
                                ui.label(
                                    RichText::new(tr(ui.ctx(), "No audio in this file."))
                                        .size(12.)
                                        .color(p.muted),
                                );
                                ui.add_space(2.);
                            } else {
                                ui.add_space(5.);
                                let len = item.audio.len();
                                let mut swap: Option<(usize, usize)> = None;
                                let mut make_default: Option<usize> = None;
                                for (ti, track) in item.audio.iter_mut().enumerate() {
                                    let lbl = media::tracks::track_label(track, ti);
                                    let ev = draw_track_row(
                                        ui,
                                        ("ta", idx, ti),
                                        &lbl,
                                        &mut track.keep,
                                        track.is_default,
                                        ti > 0 && len > 1,
                                        ti + 1 < len && len > 1,
                                        !busy,
                                        18.,
                                        p,
                                    );
                                    if !track.keep {
                                        track.is_default = false;
                                    }
                                    if ev.default_clicked {
                                        make_default = Some(ti);
                                    }
                                    if ev.move_up && ti > 0 {
                                        swap = Some((ti, ti - 1));
                                    }
                                    if ev.move_down && ti + 1 < len {
                                        swap = Some((ti, ti + 1));
                                    }
                                    ui.add_space(3.);
                                }
                                if let Some(d_idx) = make_default {
                                    let was_def = item.audio[d_idx].is_default;
                                    for (ti, t) in item.audio.iter_mut().enumerate() {
                                        t.is_default = ti == d_idx && !was_def;
                                    }
                                    if !was_def {
                                        item.audio[d_idx].keep = true;
                                    }
                                }
                                if let Some((a, b)) = swap {
                                    item.audio.swap(a, b);
                                }
                            }

                            ui.add_space(12.);
                            panel_divider(ui, p);
                            ui.add_space(12.);

                            // Subtitle tracks
                            let hdr_h = if compact { 24. } else { 26. };
                            let (sh, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), hdr_h),
                                Sense::hover(),
                            );
                            let sub_font = FontId::new(
                                14.,
                                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                            );
                            let sub_title = tr(ui.ctx(), "Subtitles");
                            let sub_galley =
                                ui.painter()
                                    .layout_no_wrap(sub_title.to_owned(), sub_font, p.text);
                            ui.painter().galley(
                                Pos2::new(sh.left(), sh.center().y - sub_galley.size().y * 0.5),
                                sub_galley,
                                p.text,
                            );
                            let any_sub_kept = item.subtitles.iter().any(|t| t.keep);
                            let mut s_acts = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(sh)
                                    .layout(Layout::right_to_left(egui::Align::Center)),
                            );
                            s_acts.spacing_mut().item_spacing.x = 4.;
                            if !item.subtitles.is_empty() {
                                let more_popup_id = Id::new(("tracks_sub_more_popup", idx));
                                let more_open = egui::Popup::is_id_open(s_acts.ctx(), more_popup_id);
                                let (more_r, more_resp) = s_acts.allocate_exact_size(
                                    Vec2::splat(22.),
                                    if busy { Sense::hover() } else { Sense::click() },
                                );
                                let more_resp =
                                    more_resp.on_hover_text(tr(s_acts.ctx(), "More options"));
                                let more_hov = !busy && (more_resp.hovered() || more_open);
                                if more_hov {
                                    s_acts.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    squircle::paint_squircle_filled(
                                        s_acts.painter(),
                                        more_r,
                                        6.0,
                                        blend(p.text, p.bg, 0.08),
                                    );
                                }
                                let dot_col = if busy {
                                    p.muted.gamma_multiply(0.5)
                                } else if more_hov {
                                    p.text
                                } else {
                                    p.muted
                                };
                                let mc = more_r.center();
                                for dx in [-4.5_f32, 0.0, 4.5] {
                                    s_acts.painter().circle_filled(
                                        Pos2::new(mc.x + dx, mc.y),
                                        1.4,
                                        dot_col,
                                    );
                                }
                                if !busy {
                                    let menu_row = |ui: &mut Ui,
                                                    id_s: &str,
                                                    label: &str,
                                                    enabled: bool|
                                     -> bool {
                                        let h = if compact { 26. } else { 28. };
                                        let (rr, resp) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), h),
                                            if enabled {
                                                Sense::click()
                                            } else {
                                                Sense::hover()
                                            },
                                        );
                                        let hov = enabled && resp.hovered();
                                        if hov {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                            squircle::paint_squircle_filled(
                                                ui.painter(),
                                                rr,
                                                7.0,
                                                blend(p.text, p.surface, 0.06),
                                            );
                                        }
                                        ui.painter().text(
                                            Pos2::new(rr.left() + 10., rr.center().y),
                                            Align2::LEFT_CENTER,
                                            label,
                                            FontId::proportional(12.5),
                                            if enabled {
                                                p.text
                                            } else {
                                                p.muted.gamma_multiply(0.5)
                                            },
                                        );
                                        let _ = id_s;
                                        enabled && resp.clicked()
                                    };
                                    egui::Popup::menu(&more_resp)
                                        .id(more_popup_id)
                                        .close_behavior(
                                            egui::PopupCloseBehavior::CloseOnClickOutside,
                                        )
                                        .frame(
                                            egui::Frame::new()
                                                .fill(p.surface)
                                                .stroke(Stroke::new(1.0_f32, p.line))
                                                .corner_radius(10)
                                                .inner_margin(6.),
                                        )
                                        .show(|ui| {
                                            ui.set_width(156.);
                                            ui.spacing_mut().item_spacing.y = 2.;
                                            if any_sub_kept
                                                && menu_row(
                                                    ui,
                                                    "sub_extract",
                                                    tr(ui.ctx(), "Extract subtitles"),
                                                    !busy && has_ff,
                                                )
                                            {
                                                extract_for = Some(idx);
                                                ui.close();
                                            }
                                            let toggle_lbl = if any_sub_kept {
                                                tr(ui.ctx(), "Remove all")
                                            } else {
                                                tr(ui.ctx(), "Keep all")
                                            };
                                            if menu_row(ui, "sub_toggle", toggle_lbl, !busy) {
                                                let next = !any_sub_kept;
                                                for t in &mut item.subtitles {
                                                    t.keep = next;
                                                    if !next {
                                                        t.is_default = false;
                                                    }
                                                }
                                                ui.close();
                                            }
                                        });
                                }
                            }
                            let (add_r, add_resp) = s_acts.allocate_exact_size(
                                Vec2::splat(22.),
                                if busy { Sense::hover() } else { Sense::click() },
                            );
                            let add_resp = add_resp.on_hover_text(tr(s_acts.ctx(), "Add subtitle"));
                            let add_hov = !busy && add_resp.hovered();
                            if add_hov {
                                s_acts.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                squircle::paint_squircle_filled(
                                    s_acts.painter(),
                                    add_r,
                                    6.0,
                                    blend(p.text, p.bg, 0.08),
                                );
                            }
                            icons::plus(
                                s_acts.painter(),
                                add_r.center(),
                                if busy {
                                    p.muted.gamma_multiply(0.5)
                                } else if add_hov {
                                    p.text
                                } else {
                                    p.muted
                                },
                            );
                            if !busy && add_resp.clicked() {
                                add_ext_sub_for = Some(idx);
                            }

                            let item_ext = item
                                .path
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(|s| s.to_ascii_lowercase())
                                .unwrap_or_default();
                            if matches!(item_ext.as_str(), "mp4" | "mov" | "m4v" | "3gp")
                                && item
                                    .subtitles
                                    .iter()
                                    .any(|s| s.keep && media::tracks::is_bitmap_subtitle(&s.codec))
                            {
                                accent_note(
                                    ui,
                                    p.accent_ink,
                                    None,
                                    tr(
                                        ui.ctx(),
                                        "Picture subtitles cannot be saved in MP4 and will be skipped.",
                                    ),
                                    p,
                                );
                                ui.add_space(6.);
                            }
                            if item.subtitles.is_empty() && item.external_subs.is_empty() {
                                ui.label(
                                    RichText::new(tr(ui.ctx(), "No subtitles in this file."))
                                        .size(12.)
                                        .color(p.muted),
                                );
                                ui.add_space(2.);
                            } else {
                                ui.add_space(2.);
                                let len = item.subtitles.len();
                                let mut swap: Option<(usize, usize)> = None;
                                let mut make_default: Option<usize> = None;
                                for (ti, track) in item.subtitles.iter_mut().enumerate() {
                                    let lbl = media::tracks::track_label(track, ti);
                                    let ev = draw_track_row(
                                        ui,
                                        ("ts", idx, ti),
                                        &lbl,
                                        &mut track.keep,
                                        track.is_default,
                                        ti > 0 && len > 1,
                                        ti + 1 < len && len > 1,
                                        !busy,
                                        0.,
                                        p,
                                    );
                                    if !track.keep {
                                        track.is_default = false;
                                    }
                                    if ev.default_clicked {
                                        make_default = Some(ti);
                                    }
                                    if ev.move_up && ti > 0 {
                                        swap = Some((ti, ti - 1));
                                    }
                                    if ev.move_down && ti + 1 < len {
                                        swap = Some((ti, ti + 1));
                                    }
                                    ui.add_space(3.);
                                }
                                if let Some(d_idx) = make_default {
                                    let was_def = item.subtitles[d_idx].is_default;
                                    for (ti, t) in item.subtitles.iter_mut().enumerate() {
                                        t.is_default = ti == d_idx && !was_def;
                                    }
                                    if !was_def {
                                        item.subtitles[d_idx].keep = true;
                                        for s in &mut item.external_subs {
                                            s.is_default = false;
                                        }
                                    }
                                }
                                if let Some((a, b)) = swap {
                                    item.subtitles.swap(a, b);
                                }

                                let mut rm_ext: Option<usize> = None;
                                let mut ext_default: Option<usize> = None;
                                for (ei, es) in item.external_subs.iter().enumerate() {
                                    let name = es
                                        .path
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned();
                                    let (rr, _) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 28.),
                                        Sense::hover(),
                                    );
                                    let rm_r = Rect::from_center_size(
                                        Pos2::new(rr.right() - 13., rr.center().y),
                                        Vec2::splat(20.),
                                    );
                                    let rm = ui.interact(
                                        rm_r,
                                        Id::new(("tracks_ext_rm", idx, ei)),
                                        if busy { Sense::hover() } else { Sense::click() },
                                    );
                                    if !busy && rm.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    icons::close(
                                        ui.painter(),
                                        rm_r.center(),
                                        3.8,
                                        1.35,
                                        if !busy && rm.hovered() { p.text } else { p.muted },
                                    );
                                    if !busy && rm.clicked() {
                                        rm_ext = Some(ei);
                                    }
                                    let def_r = Rect::from_min_size(
                                        Pos2::new(rm_r.left() - 60., rr.center().y - 10.),
                                        Vec2::new(54., 20.),
                                    );
                                    if default_pill(
                                        ui,
                                        ("tracks_ext_def", idx, ei),
                                        def_r,
                                        es.is_default,
                                        !busy,
                                        p,
                                    ) {
                                        ext_default = Some(ei);
                                    }
                                    let text_max_w =
                                        (def_r.left() - 12. - (rr.left() + 6.)).max(40.);
                                    let ext_label = format!("+ {name}");
                                    let ext_trunc = paint_truncated_text(
                                        ui.painter(),
                                        Pos2::new(rr.left() + 6., rr.center().y),
                                        text_max_w,
                                        &ext_label,
                                        FontId::proportional(12.),
                                        p.accent_ink,
                                    );
                                    if ext_trunc {
                                        let lbl_r = Rect::from_min_max(
                                            rr.min,
                                            Pos2::new(
                                                (def_r.left() - 12.).max(rr.left() + 40.),
                                                rr.bottom(),
                                            ),
                                        );
                                        ui.interact(
                                            lbl_r,
                                            Id::new(("tracks_ext_tip", idx, ei)),
                                            Sense::hover(),
                                        )
                                        .on_hover_text(&name);
                                    }
                                    ui.add_space(3.);
                                }
                                if let Some(ed) = ext_default {
                                    let was = item.external_subs[ed].is_default;
                                    for (ei, s) in item.external_subs.iter_mut().enumerate() {
                                        s.is_default = ei == ed && !was;
                                    }
                                    if !was {
                                        for t in &mut item.subtitles {
                                            t.is_default = false;
                                        }
                                    }
                                }
                                if let Some(ri) = rm_ext {
                                    item.external_subs.remove(ri);
                                }
                            }
                            if let Some(ex_msg) = &item.extract_status {
                                ui.add_space(6.);
                                accent_note(ui, p.accent_ink, None, ex_msg, p);
                            }

                            ui.add_space(12.);
                            panel_divider(ui, p);
                            ui.add_space(12.);

                            subtitle_timing_row(
                                ui,
                                "tracks_single_shift",
                                &mut item.subtitle_shift_ms,
                                !busy,
                                p,
                            );
                            ui.add_space(10.);
                            ui.add_enabled_ui(!busy, |ui| {
                                toggle_with_caption(
                                    ui,
                                    "Plain text subtitles",
                                    "Strip custom subtitle fonts and styling.",
                                    &mut item.strip_subtitle_styling,
                                    p,
                                );
                            });
                            ui.add_space(14.);
                            section_caption(ui, tr(ui.ctx(), "Extra file info"), p);
                            ui.add_space(5.);
                            let meta_opts = [
                                (media::tracks::MetadataStrip::Keep, tr(ui.ctx(), "Keep as is")),
                                (
                                    media::tracks::MetadataStrip::CleanTags,
                                    tr(ui.ctx(), "Clear track titles"),
                                ),
                                (
                                    media::tracks::MetadataStrip::StripAll,
                                    tr(ui.ctx(), "Remove all tags & chapters"),
                                ),
                            ];
                            let cur_m = meta_opts
                                .iter()
                                .find(|(k, _)| *k == item.metadata_strip)
                                .map(|(_, l)| *l)
                                .unwrap_or("Keep as is");
                            if let Some(val) = tracks_dropdown(
                                ui,
                                "tracks_single_meta",
                                cur_m,
                                &meta_opts,
                                &item.metadata_strip,
                                !busy,
                                p,
                            ) {
                                item.metadata_strip = val;
                            }
                            field_hint(
                                ui,
                                tr(ui.ctx(), metadata_strip_hint(item.metadata_strip)),
                                p,
                            );
                        }
                    } else {
                        let rem_h = (insp_top.bottom() - ui.cursor().top() - 12.).max(140.);
                        inspector_empty_state(
                            ui,
                            rem_h,
                            icons::tracks_tool,
                            tr(ui.ctx(), "Pick a video to manage its audio and subtitles."),
                            p,
                        );
                    }
                    ui.add_space(12.);
                        },
                    );
                });
        });

        // --- Docked bottom action bar ---
        ui.scope_builder(egui::UiBuilder::new().max_rect(insp_bot_inner), |ui| {
            ui.painter().rect_filled(insp_bot, 0.0, p.bg);
            panel_divider(ui, p);
            if self.media.tracks_running {
                ui.add_space(8.);
                let total = self.media.tracks_batch_total.max(1);
                let cur = (self.media.tracks_batch_done + 1).min(total);
                let active = self
                    .media
                    .tracks_active_idx
                    .and_then(|i| self.media.tracks_items.get(i));
                let frac = active.and_then(|i| i.progress).unwrap_or(0.0);
                let spd = active.and_then(|i| i.speed.as_deref());
                let lbl = format!("{} {cur} / {total}", tr(ui.ctx(), "Saving"));
                media_progress_bar(ui, &lbl, frac, spd, p);
                let btn_h = if compact { 32. } else { 36. };
                let btn_rect = Rect::from_min_size(
                    Pos2::new(insp_bot_inner.left(), insp_bot_inner.bottom() - btn_h),
                    Vec2::new(insp_bot_inner.width(), btn_h),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect), |ui| {
                    if danger_button(
                        ui,
                        tr(ui.ctx(), "Cancel"),
                        Vec2::new(btn_rect.width(), btn_h),
                        true,
                    )
                    .clicked()
                    {
                        cancel_clicked = true;
                    }
                });
            } else {
                ui.add_space(10.);
                ui.add_enabled_ui(!busy, |ui| {
                    toggle_with_caption(
                        ui,
                        "Replace original",
                        "Moves original to Recycle Bin after verifying.",
                        &mut self.media.tracks_replace,
                        p,
                    );
                });
                let (btn_label, enabled) = if self.media.tracks_batch_tab {
                    let ready_count = self
                        .media
                        .tracks_items
                        .iter()
                        .filter(|i| i.probe.is_some())
                        .count();
                    let label = if ready_count == 1 {
                        tr(ui.ctx(), "Apply to 1 file").to_owned()
                    } else {
                        format!(
                            "{} {ready_count} {}",
                            tr(ui.ctx(), "Apply to"),
                            tr(ui.ctx(), "files")
                        )
                    };
                    (label, !busy && has_ff && ready_count > 0)
                } else {
                    let selected_ready = self
                        .media
                        .tracks_selected
                        .and_then(|i| self.media.tracks_items.get(i))
                        .is_some_and(|it| it.probe.is_some());
                    (
                        tr(ui.ctx(), "Apply to this file").to_owned(),
                        !busy && has_ff && selected_ready,
                    )
                };
                let btn_h = if compact { 32. } else { 36. };
                let btn_rect = Rect::from_min_size(
                    Pos2::new(insp_bot_inner.left(), insp_bot_inner.bottom() - btn_h),
                    Vec2::new(insp_bot_inner.width(), btn_h),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect), |ui| {
                    if primary_button(
                        ui,
                        &btn_label,
                        Vec2::new(btn_rect.width(), btn_h),
                        p,
                        enabled,
                    )
                    .clicked()
                        && enabled
                    {
                        start_apply = true;
                    }
                });
            }
        });

        self.media
            .request_thumbs_batch(thumb_reqs, allow_thumb, ui.ctx());
        if batch_changed {
            self.apply_tracks_batch_rules();
        }
        if cancel_clicked {
            self.cancel_media_job();
        }
        if let Some(i) = select_idx {
            self.media.tracks_selected = Some(i);
            self.media.tracks_batch_tab = false;
        }
        if let Some(i) = remove_idx
            && i < self.media.tracks_items.len()
        {
            self.media.tracks_items.remove(i);
            self.media.tracks_selected = if self.media.tracks_items.is_empty() {
                None
            } else {
                Some(i.min(self.media.tracks_items.len() - 1))
            };
        }
        if clear_all {
            self.media.tracks_items.clear();
            self.media.prune_dir_entries_cache();
            self.media.tracks_selected = None;
            self.media.tracks_batch_tab = false;
            self.media.tracks_status.clear();
            self.media.clear_thumb_queue();
        }
        if pick_files && let Some(files) = rfd::FileDialog::new().pick_files() {
            self.load_files_for_tracks(files, ui.ctx());
        }
        if pick_folder && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.load_files_for_tracks(vec![dir], ui.ctx());
        }
        if let Some(idx) = add_ext_sub_for
            && let Some(files) = rfd::FileDialog::new()
                .add_filter("Subtitles", &["srt", "ass", "ssa", "vtt"])
                .pick_files()
            && let Some(item) = self.media.tracks_items.get_mut(idx)
        {
            let mut seen: std::collections::HashSet<String> = item
                .external_subs
                .iter()
                .map(|s| engine::key(&s.path))
                .collect();
            for fp in files {
                let k = engine::key(&fp);
                if seen.insert(k) {
                    let lang = fp
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|st| st.rsplit('.').next())
                        .and_then(media::tracks::normalize_lang)
                        .map(str::to_owned);
                    item.external_subs.push(media::tracks::ExternalSub {
                        path: fp,
                        language: lang,
                        is_default: false,
                    });
                }
            }
        }
        if let Some(idx) = extract_for {
            self.start_extract_subs(idx, ui.ctx());
        }
        if start_apply {
            if self.media.tracks_batch_tab {
                self.start_tracks_jobs(None, ui.ctx());
            } else {
                self.start_tracks_jobs(self.media.tracks_selected, ui.ctx());
            }
        }
    }
}

struct TrackRowEvent {
    default_clicked: bool,
    move_up: bool,
    move_down: bool,
}

fn paint_scope_tabs(ui: &mut Ui, id_prefix: &str, batch_tab: &mut bool, compact: bool, p: Palette) {
    let tab_h = if compact { 26. } else { 30. };
    let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), tab_h), Sense::hover());
    let tab_font = FontId::new(
        13.,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    );
    let t1 = tr(ui.ctx(), "This file");
    let t2 = tr(ui.ctx(), "All files");
    let w1 = ui
        .painter()
        .layout_no_wrap(t1.into(), tab_font.clone(), p.text)
        .size()
        .x;
    let w2 = ui
        .painter()
        .layout_no_wrap(t2.into(), tab_font.clone(), p.text)
        .size()
        .x;
    let r1 = Rect::from_min_size(bar.min, Vec2::new(w1, tab_h));
    let r2 = Rect::from_min_size(Pos2::new(r1.right() + 18., bar.top()), Vec2::new(w2, tab_h));
    let draw_t = |ui: &mut Ui, r: Rect, id_suffix: &str, txt: &str, active: bool| -> bool {
        let resp = ui.interact(r, Id::new((id_prefix, id_suffix)), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        ui.painter().text(
            Pos2::new(r.left(), r.center().y),
            Align2::LEFT_CENTER,
            txt,
            tab_font.clone(),
            if active || resp.hovered() {
                p.text
            } else {
                p.muted
            },
        );
        if active {
            ui.painter().rect_filled(
                Rect::from_min_max(
                    Pos2::new(r.left(), r.bottom() - 2.),
                    Pos2::new(r.right(), r.bottom()),
                ),
                1.0,
                p.accent_control,
            );
        }
        resp.clicked()
    };
    if draw_t(ui, r1, "single", t1, !*batch_tab) {
        *batch_tab = false;
    }
    if draw_t(ui, r2, "batch", t2, *batch_tab) {
        *batch_tab = true;
    }
    ui.add_space(4.);
    panel_divider(ui, p);
    ui.add_space(12.);
}

fn section_caption(ui: &mut Ui, text: &str, p: Palette) {
    ui.label(
        RichText::new(text)
            .font(FontId::new(
                12.,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            ))
            .color(p.muted),
    );
}

fn draw_chevron_up(painter: &egui::Painter, c: Pos2, color: Color32) {
    let pts = vec![
        c + Vec2::new(-3.2, 1.4),
        c + Vec2::new(0.0, -1.8),
        c + Vec2::new(3.2, 1.4),
    ];
    painter.add(egui::Shape::line(pts, Stroke::new(1.4_f32, color)));
}

fn draw_chevron_down_small(painter: &egui::Painter, c: Pos2, color: Color32) {
    let pts = vec![
        c + Vec2::new(-3.2, -1.4),
        c + Vec2::new(0.0, 1.8),
        c + Vec2::new(3.2, -1.4),
    ];
    painter.add(egui::Shape::line(pts, Stroke::new(1.4_f32, color)));
}

fn default_pill(
    ui: &mut Ui,
    id: impl std::hash::Hash,
    rect: Rect,
    is_default: bool,
    enabled: bool,
    p: Palette,
) -> bool {
    let resp = ui.interact(
        rect,
        Id::new(id),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hov = enabled && resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if is_default {
        blend(p.accent_fill, p.button, 0.45)
    } else if hov {
        blend(p.text, p.button, 0.08)
    } else {
        p.button
    };
    let border = if is_default {
        p.accent_ink
    } else if hov {
        p.line
    } else {
        p.line.gamma_multiply(0.45)
    };
    squircle::paint_squircle(ui.painter(), rect, 6.0, fill, Stroke::new(1.0_f32, border));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        tr(ui.ctx(), "Default"),
        FontId::new(
            10.5,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        if is_default {
            p.accent_ink
        } else if enabled {
            p.muted
        } else {
            p.muted.gamma_multiply(0.5)
        },
    );
    enabled && resp.clicked()
}

fn metadata_strip_hint(mode: media::tracks::MetadataStrip) -> &'static str {
    match mode {
        media::tracks::MetadataStrip::Keep => "Keeps all titles, tags, and chapters.",
        media::tracks::MetadataStrip::CleanTags => "Clears track titles and uploader tags.",
        media::tracks::MetadataStrip::StripAll => "Removes all metadata tags and chapters.",
    }
}

fn draw_track_section_header(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash,
    title: &str,
    kept_count: usize,
    total_count: usize,
    enabled: bool,
    p: Palette,
) -> (Rect, bool) {
    let hdr_h = if is_compact_ui(ui.ctx()) { 24. } else { 26. };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), hdr_h), Sense::hover());
    let title_font = FontId::new(
        14.,
        egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
    );
    let mut toggled = false;
    let title_x = if total_count > 0 {
        let cb_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 8., rect.center().y),
            Vec2::splat(16.),
        );
        let all_kept = kept_count == total_count;
        let partial = kept_count > 0 && !all_kept;
        let tip = if all_kept {
            tr(ui.ctx(), "Remove all")
        } else {
            tr(ui.ctx(), "Keep all")
        };
        let cb_resp = ui
            .interact(
                cb_rect.expand(4.),
                Id::new(id_salt),
                if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            )
            .on_hover_text(tip);
        if enabled && cb_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if enabled && cb_resp.clicked() {
            toggled = true;
        }
        let filled = all_kept || partial;
        squircle::paint_squircle(
            ui.painter(),
            cb_rect,
            4.5,
            if filled { p.accent_control } else { p.input },
            Stroke::new(1.0_f32, if filled { p.accent_control } else { p.line }),
        );
        if all_kept {
            icons::checkbox_mark(ui.painter(), cb_rect, p.on_control);
        } else if partial {
            let cy = cb_rect.center().y;
            let cx = cb_rect.center().x;
            ui.painter().line_segment(
                [Pos2::new(cx - 3.5, cy), Pos2::new(cx + 3.5, cy)],
                Stroke::new(1.8_f32, p.on_control),
            );
        }
        rect.left() + 24.
    } else {
        rect.left()
    };
    ui.painter().text(
        Pos2::new(title_x, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        title_font,
        p.text,
    );
    (rect, toggled)
}

#[allow(clippy::too_many_arguments)]
fn draw_track_row(
    ui: &mut Ui,
    id: impl std::hash::Hash + Copy,
    label: &str,
    keep: &mut bool,
    is_default: bool,
    can_up: bool,
    can_down: bool,
    enabled: bool,
    indent: f32,
    p: Palette,
) -> TrackRowEvent {
    let row_h = 30.;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::hover());
    let row_rect = Rect::from_min_max(Pos2::new(rect.left() + indent, rect.top()), rect.max);
    squircle::paint_squircle_filled(ui.painter(), row_rect, 7.0, blend(p.input, p.bg, 0.35));

    let cb_rect = Rect::from_center_size(
        Pos2::new(row_rect.left() + 13., row_rect.center().y),
        Vec2::splat(13.),
    );
    let cb_resp = ui.interact(
        cb_rect.expand(4.),
        Id::new((id, "cb")),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && cb_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if enabled && cb_resp.clicked() {
        *keep = !*keep;
    }
    squircle::paint_squircle(
        ui.painter(),
        cb_rect,
        3.5,
        if *keep { p.accent_control } else { p.input },
        Stroke::new(1.0_f32, if *keep { p.accent_control } else { p.line }),
    );
    if *keep {
        icons::checkbox_mark(ui.painter(), cb_rect, p.on_control);
    }

    let mut right_x = row_rect.right() - 4.;
    let mut move_down = false;
    let mut move_up = false;
    if can_up || can_down {
        let down_r = Rect::from_center_size(
            Pos2::new(right_x - 9., row_rect.center().y),
            Vec2::new(18., 22.),
        );
        let dr = ui.interact(
            down_r,
            Id::new((id, "dn")),
            if enabled && can_down {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if enabled && can_down && dr.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        draw_chevron_down_small(
            ui.painter(),
            down_r.center(),
            if enabled && can_down {
                if dr.hovered() { p.text } else { p.muted }
            } else {
                p.muted.gamma_multiply(0.28)
            },
        );
        move_down = enabled && can_down && dr.clicked();
        right_x -= 20.;

        let up_r = Rect::from_center_size(
            Pos2::new(right_x - 9., row_rect.center().y),
            Vec2::new(18., 22.),
        );
        let ur = ui.interact(
            up_r,
            Id::new((id, "up")),
            if enabled && can_up {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if enabled && can_up && ur.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        draw_chevron_up(
            ui.painter(),
            up_r.center(),
            if enabled && can_up {
                if ur.hovered() { p.text } else { p.muted }
            } else {
                p.muted.gamma_multiply(0.28)
            },
        );
        move_up = enabled && can_up && ur.clicked();
        right_x -= 22.;
    }

    let def_r = Rect::from_min_size(
        Pos2::new(right_x - 54., row_rect.center().y - 10.),
        Vec2::new(54., 20.),
    );
    let default_clicked = default_pill(ui, (id, "def"), def_r, is_default, enabled, p);

    let text_left = row_rect.left() + 27.;
    let text_max_w = (def_r.left() - 12. - text_left).max(30.);
    let truncated = paint_truncated_text(
        ui.painter(),
        Pos2::new(text_left, row_rect.center().y),
        text_max_w,
        label,
        FontId::proportional(12.2),
        if *keep { p.text } else { p.muted },
    );
    if truncated {
        let lbl_rect = Rect::from_min_max(
            Pos2::new(text_left, row_rect.top()),
            Pos2::new((def_r.left() - 12.).max(text_left + 30.), row_rect.bottom()),
        );
        ui.interact(lbl_rect, Id::new((id, "tip")), Sense::hover())
            .on_hover_text(label);
    }

    TrackRowEvent {
        default_clicked,
        move_up,
        move_down,
    }
}

fn subtitle_timing_row(
    ui: &mut Ui,
    id_salt: &str,
    shift_ms: &mut i64,
    enabled: bool,
    p: Palette,
) -> bool {
    let w = ui.available_width();
    let btn_sz = 22.;
    let val_w = 42.;
    let ctrl_w = btn_sz + val_w + btn_sz;
    let ctrl_h = 22.;
    let max_w = (w - ctrl_w - 12.).max(110.);
    let title_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        "Subtitle timing",
        FontId::proportional(13.),
        p.text,
        max_w,
    );
    let title_h = title_galley.size().y;
    let cap_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        "Shift subtitles earlier or later.",
        FontId::proportional(11.5),
        p.muted,
        max_w,
    );
    let cap_h = cap_galley.size().y;
    let gap = 1.0_f32;
    let text_h = title_h + gap + cap_h;
    let total_h = (text_h + 8.0).max(38.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    let title_y = rect.top() + (rect.height() - text_h) * 0.5;
    ui.painter()
        .galley(Pos2::new(rect.left(), title_y), title_galley, p.text);
    ui.painter().galley(
        Pos2::new(rect.left(), title_y + title_h + gap),
        cap_galley,
        p.muted,
    );
    let mut changed = false;
    let group_left = rect.right() - ctrl_w;
    let cy = rect.center().y;
    let minus_r = Rect::from_min_size(
        Pos2::new(group_left, cy - ctrl_h * 0.5),
        Vec2::new(btn_sz, ctrl_h),
    );
    let val_r = Rect::from_min_size(
        Pos2::new(minus_r.right(), cy - ctrl_h * 0.5),
        Vec2::new(val_w, ctrl_h),
    );
    let plus_r = Rect::from_min_size(
        Pos2::new(val_r.right(), cy - ctrl_h * 0.5),
        Vec2::new(btn_sz, ctrl_h),
    );

    let minus_resp = ui
        .interact(
            minus_r,
            Id::new((id_salt, "m")),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        )
        .on_hover_text("-0.5s");
    let plus_resp = ui
        .interact(
            plus_r,
            Id::new((id_salt, "p")),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        )
        .on_hover_text("+0.5s");
    let can_reset = enabled && *shift_ms != 0;
    let val_resp = ui.interact(
        val_r,
        Id::new((id_salt, "v")),
        if can_reset {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let paint_icon_btn = |r: Rect, resp: &Response, is_plus: bool| {
        let hov = enabled && resp.hovered();
        if hov {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let alpha = if resp.is_pointer_button_down_on() {
                0.13
            } else {
                0.07
            };
            squircle::paint_squircle_filled(ui.painter(), r, 6.0, blend(p.text, p.bg, alpha));
        }
        let col = if !enabled {
            p.muted.gamma_multiply(0.45)
        } else if hov {
            p.text
        } else {
            p.muted
        };
        if is_plus {
            icons::plus(ui.painter(), r.center(), col);
        } else {
            icons::minus(ui.painter(), r.center(), col);
        }
    };
    paint_icon_btn(minus_r, &minus_resp, false);
    paint_icon_btn(plus_r, &plus_resp, true);

    if can_reset && val_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), val_r, 6.0, blend(p.text, p.bg, 0.06));
    }

    let val_text = if *shift_ms == 0 {
        "0.0s".to_owned()
    } else {
        format!("{:+.1}s", *shift_ms as f64 / 1000.0)
    };
    ui.painter().text(
        val_r.center(),
        Align2::CENTER_CENTER,
        val_text,
        FontId::new(
            12.5,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        if *shift_ms == 0 {
            p.muted
        } else {
            p.accent_ink
        },
    );

    if enabled && minus_resp.clicked() {
        *shift_ms = (*shift_ms - 500).clamp(-60_000, 60_000);
        changed = true;
    }
    if enabled && plus_resp.clicked() {
        *shift_ms = (*shift_ms + 500).clamp(-60_000, 60_000);
        changed = true;
    }
    if can_reset && val_resp.clicked() {
        *shift_ms = 0;
        changed = true;
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn inline_dropdown_row<T: Clone + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    caption: Option<&str>,
    current_label: &str,
    options: &[(T, &str)],
    current_val: &T,
    enabled: bool,
    p: Palette,
) -> Option<T> {
    let w = ui.available_width();
    let ctrl_w = (w * 0.48).clamp(136., 170.);
    let ctrl_h = if is_compact_ui(ui.ctx()) { 26. } else { 28. };
    let max_label_w = (w - ctrl_w - 12.).max(90.);
    let label_color = if enabled { p.text } else { p.muted };
    let label_g = ui.painter().layout(
        label.to_owned(),
        FontId::proportional(13.),
        label_color,
        max_label_w,
    );
    let cap_g = caption.map(|c| {
        ui.painter().layout(
            c.to_owned(),
            FontId::proportional(11.5),
            p.muted,
            max_label_w,
        )
    });
    let gap = if cap_g.is_some() { 1.0_f32 } else { 0.0_f32 };
    let text_h = label_g.size().y + gap + cap_g.as_ref().map_or(0.0, |g| g.size().y);
    let total_h = (text_h + 8.0).max(ctrl_h + 4.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    let title_y = rect.top() + (rect.height() - text_h) * 0.5;
    let label_h = label_g.size().y;
    ui.painter()
        .galley(Pos2::new(rect.left(), title_y), label_g, label_color);
    if let Some(cg) = cap_g {
        ui.painter()
            .galley(Pos2::new(rect.left(), title_y + label_h + gap), cg, p.muted);
    }

    let trigger_rect = Rect::from_min_size(
        Pos2::new(rect.right() - ctrl_w, rect.center().y - ctrl_h * 0.5),
        Vec2::new(ctrl_w, ctrl_h),
    );
    let popup_id = Id::new((id_salt, "popup"));
    let popup_open = enabled && egui::Popup::is_id_open(ui.ctx(), popup_id);
    let trigger = ui.interact(
        trigger_rect,
        Id::new((id_salt, "trigger")),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hov = enabled && trigger.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let dd_fill = if !enabled {
        blend(p.input, p.button, 0.35)
    } else if popup_open {
        blend(p.accent_fill, p.button, 0.55)
    } else if hov {
        blend(p.text, p.button, 0.08)
    } else {
        p.button
    };
    let dd_border = if !enabled {
        p.line.gamma_multiply(0.45)
    } else if popup_open {
        p.accent_ink
    } else if hov {
        blend(p.accent_ink, p.line, 0.35)
    } else {
        p.line
    };
    squircle::paint_squircle(
        ui.painter(),
        trigger_rect,
        8.0,
        dd_fill,
        Stroke::new(1.0_f32, dd_border),
    );
    paint_truncated_text(
        ui.painter(),
        Pos2::new(trigger_rect.left() + 10., trigger_rect.center().y),
        (ctrl_w - 30.).max(40.),
        current_label,
        FontId::proportional(12.5),
        if enabled { p.text } else { p.muted },
    );
    icons::chevron_down(
        ui.painter(),
        Pos2::new(trigger_rect.right() - 12., trigger_rect.center().y),
        if !enabled {
            p.muted.gamma_multiply(0.5)
        } else if popup_open || hov {
            p.accent_ink
        } else {
            p.muted
        },
    );
    let mut chosen = None;
    if enabled {
        egui::Popup::menu(&trigger)
            .id(popup_id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(10)
                    .inner_margin(6.),
            )
            .show(|ui| {
                ui.set_width((ctrl_w.max(180.) - 12.).max(140.));
                egui::ScrollArea::vertical()
                    .id_salt((id_salt, "scroll"))
                    .max_height(240.)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        let row_h = if is_compact_ui(ui.ctx()) { 26. } else { 28. };
                        for (val, opt_label) in options {
                            let sel = val == current_val;
                            let (row, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), row_h),
                                Sense::click(),
                            );
                            let rhov = resp.hovered();
                            if rhov {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if sel || rhov {
                                squircle::paint_squircle_filled(
                                    ui.painter(),
                                    row,
                                    7.0,
                                    if sel {
                                        p.selected
                                    } else {
                                        blend(p.text, p.surface, 0.06)
                                    },
                                );
                            }
                            ui.painter().text(
                                Pos2::new(row.left() + 10., row.center().y),
                                Align2::LEFT_CENTER,
                                *opt_label,
                                FontId::proportional(12.5),
                                if sel { p.accent_ink } else { p.text },
                            );
                            if resp.clicked() {
                                if !sel {
                                    chosen = Some(val.clone());
                                }
                                ui.close();
                            }
                        }
                    });
            });
    }
    chosen
}

fn tracks_dropdown<T: Clone + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    current_label: &str,
    options: &[(T, &str)],
    current_val: &T,
    enabled: bool,
    p: Palette,
) -> Option<T> {
    let trigger_w = ui.available_width();
    let trigger_h = if is_compact_ui(ui.ctx()) { 30. } else { 34. };
    let popup_id = Id::new((id_salt, "popup"));
    let popup_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    let (trigger_rect, trigger) = ui.allocate_exact_size(
        Vec2::new(trigger_w, trigger_h),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hov = enabled && trigger.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let dd_fill = if popup_open {
        blend(p.accent_fill, p.button, 0.55)
    } else if hov {
        blend(p.text, p.button, 0.08)
    } else {
        p.button
    };
    let dd_border = if popup_open {
        p.accent_ink
    } else if hov {
        blend(p.accent_ink, p.line, 0.35)
    } else {
        p.line
    };
    squircle::paint_squircle(
        ui.painter(),
        trigger_rect,
        9.0,
        dd_fill,
        Stroke::new(1.0_f32, dd_border),
    );
    ui.painter().text(
        Pos2::new(trigger_rect.left() + 12., trigger_rect.center().y),
        Align2::LEFT_CENTER,
        current_label,
        FontId::proportional(12.5),
        if enabled { p.text } else { p.muted },
    );
    icons::chevron_down(
        ui.painter(),
        Pos2::new(trigger_rect.right() - 14., trigger_rect.center().y),
        if popup_open || hov {
            p.accent_ink
        } else {
            p.muted
        },
    );
    let mut chosen = None;
    if enabled {
        egui::Popup::menu(&trigger)
            .id(popup_id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(10)
                    .inner_margin(6.),
            )
            .show(|ui| {
                ui.set_width((trigger_w - 12.).max(140.));
                egui::ScrollArea::vertical()
                    .id_salt((id_salt, "scroll"))
                    .max_height(240.)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        let row_h = if is_compact_ui(ui.ctx()) { 26. } else { 28. };
                        for (val, label) in options {
                            let sel = val == current_val;
                            let (row, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), row_h),
                                Sense::click(),
                            );
                            let rhov = resp.hovered();
                            if rhov {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if sel || rhov {
                                squircle::paint_squircle_filled(
                                    ui.painter(),
                                    row,
                                    7.0,
                                    if sel {
                                        p.selected
                                    } else {
                                        blend(p.text, p.surface, 0.06)
                                    },
                                );
                            }
                            ui.painter().text(
                                Pos2::new(row.left() + 10., row.center().y),
                                Align2::LEFT_CENTER,
                                *label,
                                FontId::proportional(12.5),
                                if sel { p.accent_ink } else { p.text },
                            );
                            if resp.clicked() {
                                if !sel {
                                    chosen = Some(val.clone());
                                }
                                ui.close();
                            }
                        }
                    });
            });
    }
    chosen
}

fn split_media_panes(
    ui: &mut Ui,
    id_salt: &str,
    avail: Vec2,
    origin: Pos2,
    compact: bool,
    inspector_width: &mut f32,
    p: Palette,
) -> (Rect, Rect) {
    if avail.x < 700. {
        let qh = (avail.y * 0.44).clamp(140., (avail.y - 200.).max(140.));
        let q = Rect::from_min_size(origin, Vec2::new(avail.x, qh));
        let y_div = (q.bottom() + 10.).round() + 0.5;
        ui.painter().line_segment(
            [
                Pos2::new(origin.x, y_div),
                Pos2::new(origin.x + avail.x, y_div),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
        );
        let i = Rect::from_min_max(
            Pos2::new(origin.x, q.bottom() + 20.),
            Pos2::new(origin.x + avail.x, origin.y + avail.y),
        );
        return (q, i);
    }

    let gap = if compact { 22. } else { 28. };
    let min_insp = 260.;
    let max_insp = (avail.x - 240. - gap).max(min_insp);
    let default_w = if compact { 312. } else { 352. };
    let insp_w = (if *inspector_width > 1.0 {
        *inspector_width
    } else {
        default_w
    })
    .clamp(min_insp, max_insp);
    let qw = (avail.x - insp_w - gap).max(240.);
    let q = Rect::from_min_size(origin, Vec2::new(qw, avail.y));
    let x_div = (q.right() + gap * 0.5).round() + 0.5;

    let hit = Rect::from_center_size(
        Pos2::new(x_div, origin.y + avail.y * 0.5),
        Vec2::new(12., avail.y),
    );
    let resp = ui.interact(hit, Id::new(id_salt), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if resp.double_clicked() {
        *inspector_width = 0.0;
    } else if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        *inspector_width = (origin.x + avail.x - pos.x - gap * 0.5).clamp(min_insp, max_insp);
    }
    let line_col = if active {
        p.accent_ink.gamma_multiply(0.85)
    } else {
        p.line.gamma_multiply(0.5)
    };
    ui.painter().line_segment(
        [
            Pos2::new(x_div, origin.y),
            Pos2::new(x_div, origin.y + avail.y),
        ],
        Stroke::new(1.0_f32, line_col),
    );
    if active {
        let grip = Rect::from_center_size(
            Pos2::new(x_div, origin.y + avail.y * 0.5),
            Vec2::new(3.0, 36.0),
        );
        ui.painter().rect_filled(grip, 1.5, p.accent_ink);
    }
    let i = Rect::from_min_max(
        Pos2::new(q.right() + gap, origin.y),
        Pos2::new(origin.x + avail.x, origin.y + avail.y),
    );
    (q, i)
}

fn paint_truncated_text(
    painter: &egui::Painter,
    left_center: Pos2,
    max_w: f32,
    text: &str,
    font: FontId,
    color: Color32,
) -> bool {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(12.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let truncated = galley.elided;
    let y = left_center.y - galley.size().y * 0.5;
    painter.galley(Pos2::new(left_center.x, y), galley, color);
    truncated
}

fn field_hint(ui: &mut Ui, text: &str, p: Palette) {
    ui.add_space(3.);
    ui.add(egui::Label::new(RichText::new(text).size(11.5).color(p.muted)).wrap());
}

fn paint_preview_player(
    ui: &mut Ui,
    id_salt: &str,
    path: &Path,
    duration_secs: Option<f64>,
    media: &mut MediaState,
    allow_spawn: bool,
    p: Palette,
) {
    let prev_w = ui.available_width().max(120.);
    let prev_h = (prev_w * 9.0 / 16.0).min(200.);
    let (prev_r, _) = ui.allocate_exact_size(Vec2::new(prev_w, prev_h), Sense::hover());

    media.request_preview_frames(path, duration_secs, allow_spawn, ui.ctx());

    let (tex_opt, count, active_idx) = match media.previews.get(path) {
        Some(PreviewFramesState::Ready { frames, active }) if !frames.is_empty() => {
            let i = (*active).min(frames.len() - 1);
            (Some(frames[i].clone()), frames.len(), i)
        }
        _ => {
            let fallback = match media.thumbs.get(path) {
                Some(ThumbState::Ready(h)) => Some(h.clone()),
                _ => None,
            };
            (fallback, 0, 0)
        }
    };
    paint_thumb(ui, prev_r, tex_opt.as_ref(), p, 8.0, true);

    // Top-right compact frame switcher pill: < 1/5 >
    let pill_w = 82.0;
    let pill_h = 24.0;
    let pill = Rect::from_min_size(
        Pos2::new(prev_r.right() - 8. - pill_w, prev_r.top() + 8.),
        Vec2::new(pill_w, pill_h),
    );
    ui.painter()
        .rect_filled(pill, 6.0, Color32::from_black_alpha(185));
    ui.painter().rect_stroke(
        pill,
        6.0,
        Stroke::new(1.0_f32, Color32::from_white_alpha(38)),
        egui::StrokeKind::Inside,
    );

    let can_nav = count > 1;
    let left_r = Rect::from_min_size(pill.min, Vec2::new(24.0, pill_h));
    let right_r = Rect::from_min_size(
        Pos2::new(pill.right() - 24.0, pill.top()),
        Vec2::new(24.0, pill_h),
    );
    let lr = ui.interact(
        left_r,
        Id::new((id_salt, "prev_l")),
        if can_nav {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let rr = ui.interact(
        right_r,
        Id::new((id_salt, "prev_r")),
        if can_nav {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if can_nav && (lr.hovered() || rr.hovered()) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let arrow_col = |hovered: bool| {
        if !can_nav {
            Color32::from_white_alpha(95)
        } else if hovered {
            p.accent_ink
        } else {
            Color32::from_white_alpha(230)
        }
    };
    let lc = left_r.center();
    ui.painter().add(egui::Shape::line(
        vec![
            lc + Vec2::new(2.0, -3.5),
            lc + Vec2::new(-1.8, 0.0),
            lc + Vec2::new(2.0, 3.5),
        ],
        Stroke::new(1.5_f32, arrow_col(lr.hovered())),
    ));
    let rc = right_r.center();
    ui.painter().add(egui::Shape::line(
        vec![
            rc + Vec2::new(-2.0, -3.5),
            rc + Vec2::new(1.8, 0.0),
            rc + Vec2::new(-2.0, 3.5),
        ],
        Stroke::new(1.5_f32, arrow_col(rr.hovered())),
    ));

    let label = if count > 0 {
        format!("{}/{count}", active_idx + 1)
    } else {
        "1/5".to_owned()
    };
    ui.painter().text(
        pill.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::new(
            11.0,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        if count > 0 {
            Color32::from_white_alpha(240)
        } else {
            Color32::from_white_alpha(130)
        },
    );

    if can_nav
        && let Some(PreviewFramesState::Ready { frames, active }) = media.previews.get_mut(path)
    {
        let len = frames.len();
        if lr.clicked() {
            *active = (*active + len - 1) % len;
        } else if rr.clicked() {
            *active = (*active + 1) % len;
        }
    }
}

fn open_containing_folder(path: &Path) {
    let target = if path.is_dir() {
        path
    } else if let Some(parent) = path.parent()
        && parent.is_dir()
    {
        parent
    } else {
        return;
    };
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

pub(super) fn paint_thumb(
    ui: &Ui,
    rect: Rect,
    tex: Option<&egui::TextureHandle>,
    p: Palette,
    radius: f32,
    cover: bool,
) {
    let bg = blend(p.bg, p.input, 0.55);
    squircle::paint_squircle_filled(ui.painter(), rect, radius, bg);
    if let Some(handle) = tex {
        let img_sz = handle.size_vec2();
        if img_sz.x > 0.0 && img_sz.y > 0.0 && rect.width() > 0.0 && rect.height() > 0.0 {
            let img_ar = img_sz.x / img_sz.y;
            let rect_ar = rect.width() / rect.height();
            let (draw_rect, uv) = if cover {
                let uv = if img_ar > rect_ar {
                    let frac = (rect_ar / img_ar).clamp(0.0, 1.0);
                    let m = (1.0 - frac) * 0.5;
                    Rect::from_min_max(Pos2::new(m, 0.0), Pos2::new(1.0 - m, 1.0))
                } else {
                    let frac = (img_ar / rect_ar).clamp(0.0, 1.0);
                    let m = (1.0 - frac) * 0.5;
                    Rect::from_min_max(Pos2::new(0.0, m), Pos2::new(1.0, 1.0 - m))
                };
                (rect, uv)
            } else {
                let size = if img_ar > rect_ar {
                    Vec2::new(rect.width(), rect.width() / img_ar)
                } else {
                    Vec2::new(rect.height() * img_ar, rect.height())
                };
                (
                    Rect::from_center_size(rect.center(), size),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                )
            };
            egui::Image::from_texture((handle.id(), img_sz))
                .uv(uv)
                .corner_radius(radius)
                .paint_at(ui, draw_rect);
        }
    } else {
        let c = rect.center();
        let s = (rect.height() * 0.22).clamp(3.5, 9.0);
        let tri = vec![
            c + Vec2::new(-s * 0.55, -s * 0.85),
            c + Vec2::new(s * 0.9, 0.0),
            c + Vec2::new(-s * 0.55, s * 0.85),
        ];
        ui.painter().add(egui::Shape::convex_polygon(
            tri,
            p.muted.gamma_multiply(0.55),
            Stroke::NONE,
        ));
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
}

fn inspector_empty_state(
    ui: &mut Ui,
    min_h: f32,
    draw_icon: impl FnOnce(&egui::Painter, Pos2, Color32),
    text: &str,
    p: Palette,
) {
    let width = ui.available_width().max(120.);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, min_h.max(120.)), Sense::hover());
    let c = rect.center();
    let max_w = (rect.width() - 32.).clamp(120., 230.);
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(12.5), p.muted, max_w);
    job.halign = egui::Align::Center;
    let galley = ui.painter().layout_job(job);
    let icon_sz = 18.0_f32;
    let gap = 10.0_f32;
    let total_h = icon_sz + gap + galley.size().y;
    let top_y = c.y - total_h * 0.5;
    draw_icon(
        ui.painter(),
        Pos2::new(c.x, top_y + icon_sz * 0.5),
        p.muted.gamma_multiply(0.75),
    );
    let pos = Pos2::new(
        c.x - galley.rect.center().x,
        top_y + icon_sz + gap - galley.rect.min.y,
    );
    ui.painter().galley(pos, galley, p.muted);
}

fn panel_divider(ui: &mut Ui, p: Palette) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.), Sense::hover());
    let y = r.center().y.round() + 0.5;
    ui.painter().line_segment(
        [Pos2::new(r.left(), y), Pos2::new(r.right(), y)],
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
    );
}

fn ghost_action(ui: &mut Ui, id: &str, label: &str, enabled: bool, p: Palette) -> Response {
    let font = FontId::new(
        12.5,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    );
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.muted);
    let h = if is_compact_ui(ui.ctx()) { 24. } else { 26. };
    let w = galley.size().x + 16.;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let resp = ui.interact(
        rect,
        Id::new(id),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hovered = enabled && resp.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), rect, 7.0, blend(p.text, p.bg, 0.06));
    }
    let color = if !enabled {
        p.muted.gamma_multiply(0.5)
    } else if hovered {
        p.text
    } else {
        p.muted
    };
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, color);
    resp
}

fn media_progress_bar(ui: &mut Ui, label: &str, frac: f32, speed: Option<&str>, p: Palette) {
    let w = ui.available_width();
    let (hdr, _) = ui.allocate_exact_size(Vec2::new(w, 16.), Sense::hover());
    ui.painter().text(
        Pos2::new(hdr.left(), hdr.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.5),
        p.muted,
    );
    if let Some(spd) = speed {
        ui.painter().text(
            Pos2::new(hdr.right(), hdr.center().y),
            Align2::RIGHT_CENTER,
            spd,
            FontId::new(
                11.5,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            ),
            p.text,
        );
    }
    ui.add_space(5.);
    let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(w, 6.), Sense::hover());
    ui.painter().rect_filled(bar_rect, 3.0, p.button);
    let fw = bar_rect.width() * frac.clamp(0.0, 1.0);
    if fw > 0.5 {
        ui.painter().rect_filled(
            Rect::from_min_size(bar_rect.min, Vec2::new(fw, bar_rect.height())),
            3.0,
            p.accent_control,
        );
    }
}

fn detail_row(ui: &mut Ui, label: &str, value: &str, p: Palette) {
    let w = ui.available_width();
    let label_w = 70.;
    let val_w = (w - label_w - 8.).max(60.);
    let lg = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(12.), p.muted);
    let vg = ui
        .painter()
        .layout(value.to_owned(), FontId::proportional(12.), p.text, val_w);
    let h = (lg.size().y.max(vg.size().y) + 12.).max(26.);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().galley(
        Pos2::new(rect.left(), rect.center().y - lg.size().y * 0.5),
        lg,
        p.muted,
    );
    let vx = (rect.right() - vg.size().x).max(rect.left() + label_w + 8.);
    ui.painter().galley(
        Pos2::new(vx, rect.center().y - vg.size().y * 0.5),
        vg,
        p.text,
    );
}

fn accent_note(ui: &mut Ui, bar_color: Color32, caption: Option<&str>, text: &str, p: Palette) {
    let w = ui.available_width();
    let pad_l = 10.;
    let pad_y = 3.;
    let text_w = (w - pad_l).max(60.);
    let cg = caption.map(|c| {
        ui.painter().layout_no_wrap(
            c.to_owned(),
            FontId::new(
                11.,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            ),
            bar_color,
        )
    });
    let mg = ui
        .painter()
        .layout(text.to_owned(), FontId::proportional(12.), p.text, text_w);
    let cap_h = cg.as_ref().map_or(0., |g| g.size().y + 4.);
    let total_h = pad_y * 2. + cap_h + mg.size().y;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    ui.painter().rect_filled(
        Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + 2.),
            Pos2::new(rect.left() + 2., rect.bottom() - 2.),
        ),
        1.0,
        bar_color,
    );
    let mut ty = rect.top() + pad_y;
    if let Some(g) = cg {
        ui.painter()
            .galley(Pos2::new(rect.left() + pad_l, ty), g, bar_color);
        ty += cap_h;
    }
    ui.painter()
        .galley(Pos2::new(rect.left() + pad_l, ty), mg, p.text);
}
